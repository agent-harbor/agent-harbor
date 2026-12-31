// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder-side native session-file ingestion (FM1: Recorder → EventFusionBuffer).
//!
//! The passthrough recorder (`ah agent record`) owns the agent's PTY child, so it
//! is the correct place to watch the agent's *native* session file (codex rollout
//! JSONL, claude JSONL, …) and feed the parsed [`SessionFileEvent`]s into the
//! recorder's [`EventFusionBuffer`](../../../ah_recorder/event_fusion) — exactly
//! the pipeline `specs/AHR-Event-Fusion.md` describes (source #4, the
//! session file watcher).
//!
//! The recorder discovers the session file from the **child agent's own
//! environment** — the `--env KEY=VALUE` overrides the recorder applies to the
//! PTY child. Explicit agent homes (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`, …) and an
//! explicit child `HOME`/`XDG_DATA_HOME` are honoured. Otherwise discovery is
//! restricted to the AH-managed agent home; the recorder never scans the
//! caller's ambient native-agent home as a fallback.
//!
//! [`SessionFileEvent`]: crate::session_watchers::SessionFileEvent

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, BufRead as _, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use ah_core::agent_paths::{
    GOOSE_PATH_ROOT_ENV_VAR, OPENCODE_DATA_HOME_ENV_VAR, goose_data_home_env_var,
    goose_sessions_dir, goose_sessions_dir_under_data_home, goose_sessions_dir_under_path_root,
    opencode_data_dir, opencode_data_dir_under_data_home, rooted_env_dir,
};
use ah_core::observed_events::AgentType;
use ah_core::path_forms;
use fs2::FileExt as _;
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::native_session_owner::{ClaudeRegistration, ClaudeRegistryReader};
use crate::recorded_native_sessions::RecordedNativeSessionsLedger;
use crate::session_watchers::discovery_report::DiscoveryWatchLog;
use crate::session_watchers::discovery_wake::{DiscoveryRoot, DiscoveryWake};
use crate::session_watchers::session_attribution::{
    AttributionLog, AttributionReason, AttributionRecord, NativeSessionProcessMap, OtherRecordings,
    SessionAttribution, SessionAttributor, descends_from, native_session_process_map,
};
use crate::session_watchers::{
    AntiGravitySessionWatcher, ClaudeCodeSessionWatcher, CodexSessionWatcher,
    CopilotSessionWatcher, GeminiSessionWatcher, GooseSessionWatcher, GrokSessionWatcher,
    OpenCodeSessionWatcher, QwenSessionWatcher, SessionFileEvent, SessionFileWatcher, TailNudger,
    TailWake, stop_and_drain,
};

/// The shortest time between two discovery passes: a burst of changes is
/// taken in one pass at most this often. It is also the shortest pause of a
/// discovery on its timer, because its roots cannot be watched for changes
/// ([`DiscoveryWake`]).
const DISCOVERY_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// The longest pause between two passes of a discovery on its timer
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups", "Fallback"). The
/// pause doubles from [`DISCOVERY_POLL_INTERVAL`] while nothing of this
/// recording's changes: it bounds how late a new session is found, and what
/// an idle recorder that cannot watch costs.
const DISCOVERY_TIMER_MAX_PAUSE: Duration = Duration::from_secs(5);

/// How long a discovery on its timer that must see a short run's session map
/// ([`NativeSessionWatchPlan::needs_the_session_map`]), and sees it only in a
/// pass, passes every [`DISCOVERY_POLL_INTERVAL`]; then its pause grows to
/// [`SHORT_RUN_MAX_PAUSE`]. Each pass walks the whole session store.
const SHORT_RUN_PROMPT: Duration = Duration::from_secs(60);
const SHORT_RUN_MAX_PAUSE: Duration = Duration::from_secs(1);

/// How long after an entry of the agent's session map was added or removed a
/// discovery on its timer goes on reading the map between two passes.
const SESSION_MAP_SETTLES: Duration = Duration::from_secs(1);

/// How often an idle discovery rescans its roots although no change was
/// reported: the backstop for a change the file system did not report
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups"). It also forgets
/// every settled rejection, so each file is proven again from scratch.
const DISCOVERY_SAFETY_RESCAN_INTERVAL: Duration = Duration::from_secs(120);

/// How long after its watch began to cover something new
/// ([`DiscoveryWake::coverage_epoch`]) discovery walks its roots once more
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups"). The pass that saw
/// the coverage change walked at once; this second walk takes what was
/// written while the new coverage took effect where that is not
/// synchronous (the daemon's hub learns a widened subscription from a frame
/// on its connection). Every other change is reported by the watch, so
/// discovery no longer runs passes on a timer after a change.
const DISCOVERY_CONFIRM_WALK_DELAY: Duration = Duration::from_secs(1);

/// When discovery first looks again at candidates whose verdict can change
/// without any file under a root changing (a session the agent's session map
/// does not name yet, an ambiguous set of sessions). Each further look
/// waits twice as long, up to the safety rescan, so a candidate that stays
/// unsettled (a session no map ever names) costs a few passes, not a timer;
/// a change that starts a pass starts the sequence again.
const DISCOVERY_UNSETTLED_FIRST_RECHECK: Duration = Duration::from_secs(1);

/// How long after a session is pinned discovery keeps looking up its
/// registration on [`REGISTRATION_LOOKUP_INTERVAL`] when the session map's
/// directory cannot be watched (it is a symlink, or the roots cannot be
/// watched at all). Claude Code writes its entry at startup.
const REGISTRATION_UNWATCHED_LOOKUP_WINDOW: Duration = Duration::from_secs(60);

/// The longest a followed file's watcher waits at the end of the file for
/// a nudge before it looks again anyway (`specs/AHR-Event-Fusion.md` §
/// "Tail wakeups"): the bound on a change the discovery's watch did not
/// report. A watcher whose file nothing can nudge (the roots cannot be
/// watched) polls every [`super::DEFAULT_POLL_INTERVAL`] instead.
const TAIL_NUDGE_FALLBACK: Duration = Duration::from_secs(2);

/// How often a forwarder looks at its watcher and its recording while the
/// clock is all that can tell it something changed: while it drains a
/// stopped recording, and until its main transcript is first read to its
/// end. Otherwise a forwarder wakes only for an event or when discovery
/// tells it the recording stopped or failed ([`ForwarderAttention`]).
const FORWARDER_TICK: Duration = Duration::from_millis(50);

/// How often a discovery waiting for changes checks whether it was asked to
/// stop, when the recording gives it no stop notice
/// ([`NativeSessionWatchPlan::with_stop_notice`]). This reads a flag; it
/// scans nothing.
const DISCOVERY_STOP_CHECK_INTERVAL: Duration = Duration::from_millis(150);

/// Maximum post-exit delay used to confirm that a newly discovered source has
/// a stable filesystem identity. Some native agents create a session file and
/// immediately replace that initial inode before appending the real transcript.
const SOURCE_STABILITY_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a new top-level transcript may wait, once a session is pinned, for
/// the agent's registration to name it as the session the agent goes on in
/// (`/clear`) before it is taken for another session. Claude Code writes the
/// new transcript and its registry entry at about the same moment.
const SUCCESSOR_PROOF_GRACE: Duration = Duration::from_secs(5);

/// The Claude Code config directory a transcript at
/// `<config dir>/projects/<project>/<id>.jsonl` belongs to.
fn claude_config_dir_of(session_file: &Path) -> Option<PathBuf> {
    session_file.ancestors().nth(3).map(Path::to_path_buf)
}

/// How often the watcher looks for the registration of the process that runs
/// the pinned session while it has none.
const REGISTRATION_LOOKUP_INTERVAL: Duration = Duration::from_secs(1);

/// The registration of the Claude Code process that runs `pinned`, read from
/// the store its main transcript is in, when that process is the recorded
/// agent (`agent_pid`) or one it started. `deferred` is set when the lookup
/// was not made because the last one was less than
/// [`REGISTRATION_LOOKUP_INTERVAL`] ago: discovery then owes it a pass at
/// `next_lookup`.
fn pinned_session_registration(
    agent: &AgentType,
    agent_pid: Option<u32>,
    watched_sources: &HashMap<PathBuf, NativeSessionSourceProof>,
    pinned: &str,
    next_lookup: &mut tokio::time::Instant,
    registry: &mut ClaudeRegistryReader,
    deferred: &mut bool,
) -> Option<ClaudeRegistration> {
    *deferred = false;
    if *agent != AgentType::ClaudeCode {
        return None;
    }
    let agent_pid = agent_pid?;
    let now = tokio::time::Instant::now();
    if now < *next_lookup {
        *deferred = true;
        return None;
    }
    *next_lookup = now + REGISTRATION_LOOKUP_INTERVAL;
    watched_sources
        .iter()
        .find(|(_, proof)| proof.session_id == pinned && proof.parent_session_id.is_none())
        .and_then(|(session_file, _)| claude_config_dir_of(session_file))
        .and_then(|config_dir| {
            registry.of_session(&config_dir, pinned, |pid| descends_from(pid, agent_pid))
        })
}

/// Maximum time to let a watcher consume source data flushed at child exit
/// before it is stopped. Stopping then still drains whatever it has read
/// ([`stop_and_drain`]).
const WATCHER_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Delay before accepting a read-to-end signal after child exit. This
/// guarantees that polling watchers complete at least one post-exit scan
/// instead of reusing a stale result from immediately before the final write.
const WATCHER_DRAIN_MINIMUM: Duration = Duration::from_millis(500);

/// Maximum accepted native/host clock skew. A future timestamp must not be an
/// unbounded ownership bypass, while modest clock correction and coarse native
/// timestamp formats remain usable.
const MAX_FUTURE_CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);

/// How much earlier than the launch a fork's transcript may be born and still
/// be the launch's ([`forked_native_session_source_proof`]): the same lower
/// tolerance the record-time proof allows a session's first record
/// ([`native_session_file_matching_metadata`]). A file system may stamp a
/// birth from a clock that is coarser than, and slightly behind, the one
/// `SystemTime::now` reads. The pre-spawn baseline still holds every file
/// that existed when the launch was prepared, so the tolerance admits no
/// pre-launch transcript.
const FORK_TRANSCRIPT_BIRTH_TOLERANCE: Duration = Duration::from_secs(2);

/// Maximum difference between AntiGravity's transcript entry timestamp and its
/// correlated prompt-history timestamp. They are written by separate parts of
/// the CLI and are normally less than a second apart.
const ANTIGRAVITY_HISTORY_MATCH_SKEW: Duration = Duration::from_secs(5);

/// Bounds for native-home discovery and ownership metadata parsing. Native
/// homes are agent-controlled input, so recursive or unbounded scans must not
/// be able to exhaust the recorder before its child starts.
const NATIVE_SESSION_SCAN_ENTRY_LIMIT: usize = 100_000;
const NATIVE_SESSION_SCAN_DEPTH_LIMIT: usize = 64;
const NATIVE_SESSION_METADATA_BYTE_LIMIT: u64 = 1024 * 1024;
const NATIVE_SESSION_SHARED_STORE_ROW_LIMIT: usize = 100_000;
const ANTIGRAVITY_LOG_FILE_LIMIT: usize = 64;

/// Maximum number of native tool-output characters retained in the REST/WebUI
/// event projection. The AHR fusion path keeps the complete native payload.
pub const NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS: usize = 16 * 1024;

/// Maximum number of characters of one agent message (or thinking block)
/// retained in the REST/WebUI event projection
/// (`specs/AHR-Event-Fusion.md`, the bounded REST representation). The
/// server reads an agent's reply from these events (the Manager's decision,
/// `specs/Manager-Agent.md` § The evaluation scheduler), so the bound must
/// hold a whole reply: the tool-output bound. It was 200, which cut every
/// Manager decision. The AHR fusion path keeps the complete message.
pub const NATIVE_SESSION_AGENT_MESSAGE_MAX_CHARS: usize = 16 * 1024;

/// Maximum unresolved native tool calls retained while projecting REST/WebUI
/// events. Native session files are agent-controlled input, so an endless run
/// of tool calls without results must not grow recorder memory without bound.
const NATIVE_SESSION_PENDING_TOOL_LIMIT: usize = 4096;

/// How often a running watcher refreshes the times of the ownership lease
/// files it holds ([`NativeSessionOwnershipLease::refresh`]).
///
/// The lease directory is under a temporary directory whose cleaner removes
/// files by age: `systemd-tmpfiles` ages `/tmp` at 10 days by default (and
/// before systemd 254 it ignores a lock held on a file), and macOS's
/// `dirhelper` removes `/tmp` and `/var/folders` entries older than 3 days
/// (`CLEAN_FILES_OLDER_THAN_DAYS` in `com.apple.bsd.dirhelper.plist`). A
/// removed lease file would let a second recorder lock a new file at the same
/// path. Both cleaners keep a file any of whose times is recent, so an hourly
/// refresh keeps a held lease well inside either limit.
/// <https://www.freedesktop.org/software/systemd/man/latest/tmpfiles.d.html>
const OWNERSHIP_LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Files present before the recorded child starts.
///
/// A recorder must not start one persistent watcher per historical session.
/// Large Codex homes can contain thousands of rollout files; opening all of
/// them exhausts the recorder's descriptor limit and takes down unrelated IPC
/// listeners. A changed or replaced baseline path remains ineligible because
/// mutation does not prove that the recorded child owns it.
#[derive(Clone, Debug, Default)]
struct NativeSessionWatchBaseline {
    files: HashSet<PathBuf>,
    /// Filesystem objects already present before launch, with their creation
    /// time where the platform reports one. Tracking identity in addition to
    /// path prevents a pre-spawn source from becoming eligible by being
    /// renamed within the watched root after the child starts. The creation
    /// time tells such a source apart from a new file that was handed the
    /// inode number of a baseline file deleted since: see
    /// [`Self::holds_object`].
    identities: HashMap<NativeSessionFileIdentity, Option<SystemTime>>,
    /// Identity and session IDs already present in a shared SQLite store.
    /// Missing identity or session IDs means the pre-spawn store could not be
    /// proved stable, so that path remains ineligible for the entire launch.
    shared_stores: HashMap<PathBuf, NativeSessionSharedStoreBaseline>,
    /// Each file's length before launch: where a session the launch continues
    /// ([`LaunchResume`]) is followed from when it grows.
    lengths: HashMap<PathBuf, u64>,
}

impl NativeSessionWatchBaseline {
    /// Whether the object with `identity`, created at `created`, is one of the
    /// files present before launch (possibly renamed since).
    ///
    /// `(st_dev, st_ino)` names one object only while it exists. Baseline
    /// files are not held open (a large native home has thousands of them),
    /// so once one is deleted the filesystem may give its inode number to the
    /// next file it creates, and ext4 does so at once: a new session file
    /// would then carry a baseline identity. A rename keeps an object's
    /// creation (birth) time, and a new object gets a new one, so an identity
    /// match whose creation times differ is a recycled number, not a baseline
    /// file. When either creation time is unknown the match is trusted, which
    /// keeps the candidate ineligible: a renamed pre-spawn file must never
    /// become a source.
    fn holds_object(
        &self,
        identity: NativeSessionFileIdentity,
        created: Option<SystemTime>,
    ) -> bool {
        match self.identities.get(&identity) {
            None => false,
            Some(&baseline_created) => match (baseline_created, created) {
                (Some(before), Some(now)) => before == now,
                _ => true,
            },
        }
    }
}

#[derive(Clone, Debug, Default)]
struct NativeSessionSharedStoreBaseline {
    identity: NativeSessionFileIdentity,
    session_ids: Option<HashSet<String>>,
}

/// Pre-spawn proof that native session-file discovery is scoped to one launch.
///
/// The held advisory locks say, for each `(root, agent, workspace)` tuple,
/// whether this recording is its first one or a companion of it
/// ([`TupleRole`]): every recording of an agent that declares a session map
/// follows its own child's sessions, and only a first recording that has been
/// alone follows a session no map names (`specs/AHR-Event-Fusion.md`
/// § "Native Session Ownership Invariant", rule 3). Distinct isolated agent
/// homes remain independent, including when they launch against the same
/// workspace.
#[derive(Debug)]
pub struct NativeSessionWatchPlan {
    /// The agent whose native homes the plan watches.
    agent: AgentType,
    roots: Vec<PathBuf>,
    /// This recording's role on each root's tuple, in `roots` order.
    tuples: Vec<TupleRole>,
    /// Each root's pinned identity; `None` for a root that did not exist when
    /// its lease was taken, which discovery pins when it first appears.
    root_identities: HashMap<PathBuf, Option<NativeSessionFileIdentity>>,
    baseline: NativeSessionWatchBaseline,
    expected_cwd: PathBuf,
    launch_started_at: SystemTime,
    ownership_locks: Arc<Vec<NativeSessionOwnershipLease>>,
    /// The one pre-spawn transcript the launcher named as the session the
    /// child resumes ([`prepare_recorder_session_watcher_resuming`]).
    resumed: Option<ResumedNativeSource>,
    /// Where each native session file this launch pins is listed, so that
    /// `ah session import --upload` does not upload it a second time
    /// ([`Self::listing_sessions_in`]).
    ledger: Option<RecordedNativeSessionsLedger>,
    /// The resumed transcript is a native session resumed in place, whose
    /// history before the resume this recording does not hold: it is not
    /// listed.
    resumed_in_place: bool,
    /// The id of the earlier session of the agent the launch continues, as
    /// the recorder named it before spawn ([`Self::continuing_launch`]).
    continued_session_id: Option<String>,
    /// The new session the launch forks into, under an id it names before
    /// spawn ([`Self::forking_launch`]).
    forked: Option<LaunchFork>,
    /// The recorded agent's process ([`Self::with_agent_pid`]).
    agent_pid: Option<u32>,
    /// Set once the watcher follows the agent's main transcript and has read
    /// it to its end ([`Self::main_transcript_followed`]).
    main_followed: Arc<AtomicBool>,
    /// When this recording first saw each held lease that names neither an
    /// agent nor a recorder ([`Self::other_recordings`]). An entry lasts
    /// only while the lease keeps reading so: it is removed as soon as the
    /// lease reads unheld, names a recorder or names an agent, so a later
    /// recording of the same lease path gets a grace of its own.
    agentless_leases: std::sync::Mutex<HashMap<PathBuf, FirstSeenUnnamed>>,
    /// How long a lease that names nothing counts as a recording still
    /// starting ([`DEFAULT_AGENTLESS_LEASE_GRACE`]).
    agentless_grace: Duration,
    /// What discovery has done so far ([`Self::discovery_stats`]).
    discovery_stats: Arc<DiscoveryStats>,
    /// Discovery runs on its timer from the start, for this reason, instead
    /// of watching its roots for changes (a test of the fallback taken when
    /// the roots cannot be watched).
    discovery_polling: Option<String>,
    /// The task-manager sockets at which the daemon may be reached, in the
    /// order they are tried; its native-watch hub watches for this discovery
    /// when it can (`specs/AHR-Event-Fusion.md` § "Discovery wakeups through
    /// the daemon"). None: the discovery watches for itself.
    native_watch_sockets: Vec<PathBuf>,
    /// The longest a followed file's watcher waits for a nudge
    /// ([`TAIL_NUDGE_FALLBACK`]; the tests set it long, so that only a
    /// nudge can wake a watcher within them).
    tail_fallback: Duration,
    /// Given when the recording sets its stop flag
    /// ([`Self::with_stop_notice`]).
    stop_notice: Option<Arc<tokio::sync::Notify>>,
    /// The attribution decisions discovery takes ([`Self::attribution_log`]).
    attribution: AttributionLog,
    /// Discovery's fallbacks to its timer and its returns
    /// ([`Self::discovery_watch_log`]).
    discovery_watch: DiscoveryWatchLog,
}

/// What a recorder's native-session discovery has done: how many passes it
/// ran and what they read (`specs/AHR-Event-Fusion.md` § "Discovery
/// wakeups"). An idle discovery's counters stay still.
#[derive(Debug, Default)]
pub struct DiscoveryStats {
    passes: AtomicU64,
    directories_read: AtomicU64,
    registry_entries_read: AtomicU64,
    polling: AtomicBool,
    watch_events: Arc<AtomicU64>,
    daemon_watch: AtomicBool,
    tail_wakeups: Arc<AtomicU64>,
    forwarder_wakeups: Arc<AtomicU64>,
    discovery_wakeups: Arc<AtomicU64>,
    store_writes_passed_over: AtomicU64,
}

impl DiscoveryStats {
    /// Discovery passes run.
    #[must_use]
    pub fn passes(&self) -> u64 {
        self.passes.load(Ordering::Relaxed)
    }

    /// Directories the passes listed under the native roots.
    #[must_use]
    pub fn directories_read(&self) -> u64 {
        self.directories_read.load(Ordering::Relaxed)
    }

    /// Session-map (Claude Code registry) entry files opened and parsed.
    #[must_use]
    pub fn registry_entries_read(&self) -> u64 {
        self.registry_entries_read.load(Ordering::Relaxed)
    }

    /// Whether discovery has fallen back to its timer.
    #[must_use]
    pub fn polling(&self) -> bool {
        self.polling.load(Ordering::Relaxed)
    }

    /// Whether the daemon's native-watch hub watches for this discovery now,
    /// in place of its own watcher.
    #[must_use]
    pub fn daemon_watch(&self) -> bool {
        self.daemon_watch.load(Ordering::Relaxed)
    }

    /// File-system events the discovery's watches received, whether or not
    /// they called for a pass: what watching costs the recorder and the
    /// host's notification service (an FSEvents or inotify delivery each).
    #[must_use]
    pub fn watch_events(&self) -> u64 {
        self.watch_events.load(Ordering::Relaxed)
    }

    /// Waits the followed files' nudged watchers ended, on a nudge or on
    /// their fallback ([`TAIL_NUDGE_FALLBACK`]): what following an idle
    /// session costs (`specs/AHR-Event-Fusion.md` § "Tail wakeups"). A
    /// watcher that polls is not counted.
    #[must_use]
    pub fn tail_wakeups(&self) -> u64 {
        self.tail_wakeups.load(Ordering::Relaxed)
    }

    /// Times the forwarders woke on their clock ([`FORWARDER_TICK`]) rather
    /// than for an event or a word from discovery.
    #[must_use]
    pub fn forwarder_wakeups(&self) -> u64 {
        self.forwarder_wakeups.load(Ordering::Relaxed)
    }

    /// Waits discovery began for a change, a deadline or a notice: an idle
    /// discovery given a stop notice begins none.
    #[must_use]
    pub fn discovery_wakeups(&self) -> u64 {
        self.discovery_wakeups.load(Ordering::Relaxed)
    }

    /// Writes to a followed shared store that woke discovery and were no
    /// pass: the store's session rows were as the last look saw them
    /// ([`SharedStoreCursors`]).
    #[must_use]
    pub fn store_writes_passed_over(&self) -> u64 {
        self.store_writes_passed_over.load(Ordering::Relaxed)
    }
}

/// The watchers of the files a recording follows, nudged on each change the
/// discovery's watch reports to their file (`specs/AHR-Event-Fusion.md` §
/// "Tail wakeups"). Discovery already watches every followed file's
/// directory, its own watch or the daemon's, so a watcher need not poll its
/// file to learn that it grew.
struct TailNudges {
    /// Each followed file's nudger, under its path as discovery found it and
    /// as the file system spells it (a change may be reported either way).
    by_path: HashMap<PathBuf, TailNudger>,
    fallback: Duration,
    wakeups: Arc<AtomicU64>,
}

impl TailNudges {
    fn new(fallback: Duration, wakeups: Arc<AtomicU64>) -> Self {
        Self {
            by_path: HashMap::new(),
            fallback,
            wakeups,
        }
    }

    /// The wake for the watcher that will follow `path`: nudged on each
    /// reported change to `path`, and by each pass of a discovery on its
    /// timer. It never polls for good, since the timer is temporary.
    fn wake_for(&mut self, path: &Path) -> TailWake {
        let (wake, nudger) = TailWake::nudged(self.fallback, Arc::clone(&self.wakeups));
        if let Ok(canonical) = std::fs::canonicalize(path) {
            if canonical != path {
                self.by_path.insert(canonical, nudger.clone());
            }
        }
        self.by_path.insert(path.to_path_buf(), nudger);
        wake
    }

    /// The nudger of the watcher following `path`, for its forwarder.
    fn nudger_of(&self, path: &Path) -> Option<TailNudger> {
        self.by_path.get(path).cloned()
    }

    /// Pass `changes` on to the watchers of the files they name; after lost
    /// events, to every watcher.
    fn route(&self, changes: &crate::session_watchers::discovery_wake::Changes) {
        if changes.rescan {
            self.nudge_all();
            return;
        }
        for path in changes.paths.keys() {
            self.nudge(path);
            // A SQLite store is written through its write-ahead log: a change
            // of `<store>-wal` (or `-shm`) is a change of the store its
            // watcher follows.
            if let Some(nudger) =
                sqlite_sidecar_database(path).and_then(|database| self.by_path.get(&database))
            {
                nudger.nudge();
            }
        }
    }

    /// Nudge the watcher of `path`.
    fn nudge(&self, path: &Path) {
        if let Some(nudger) = self.by_path.get(path) {
            nudger.nudge();
        }
    }

    /// Nudge every watcher: discovery runs on its timer, and each of its
    /// passes stands for the changes it cannot see.
    fn nudge_all(&self) {
        for nudger in self.by_path.values() {
            nudger.nudge();
        }
    }
}

/// Tells a recording's forwarders that the recording stopped or failed
/// closed, which they would otherwise learn only by polling the flags
/// (`specs/AHR-Event-Fusion.md` § "Tail wakeups"). Discovery raises it once;
/// a forwarder that sees it looks at the flags.
#[derive(Debug, Clone)]
struct ForwarderAttention(tokio::sync::watch::Sender<bool>);

impl ForwarderAttention {
    fn new() -> Self {
        Self(tokio::sync::watch::channel(false).0)
    }

    /// Raise it, once: later calls notify no one again.
    fn raise(&self) {
        self.0.send_if_modified(|raised| !std::mem::replace(raised, true));
    }

    fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.0.subscribe()
    }
}

/// When a lease that names nothing was first seen so, and whether the
/// passing of its grace has been logged.
#[derive(Debug)]
struct FirstSeenUnnamed {
    at: std::time::Instant,
    logged: bool,
}

/// How long a held lease that names neither an agent nor a recorder counts
/// as a recording that is still starting. A recorder of this build writes its
/// own pid into the lease the moment it takes it, so only a lease of an older
/// recorder (or the instant inside a rewrite) reads so. Counting it as
/// "starting" forever left every other recording of the workspace unable to
/// place any session as its own: no transcript, so no transcript usage,
/// `$0.00` and `0% ctx` on the status row (issues/2026-11-14-a-held-recorder-
/// lease-that-never-names-its-agent-...). Past the grace such a lease is
/// passed over. Injectable per plan ([`NativeSessionWatchPlan::
/// with_agentless_lease_grace`]).
const DEFAULT_AGENTLESS_LEASE_GRACE: Duration = Duration::from_secs(30);

impl NativeSessionWatchPlan {
    /// Whether the watcher this plan starts follows the agent's main
    /// transcript, the one the agent writes now: set once a main (not a
    /// sub-agent's) transcript has been taken, the resumed one handed over
    /// ([`prepare_recorder_session_watcher_resuming`],
    /// [`prepare_recorder_session_watcher_resuming_id`]) or a new one found,
    /// and its watcher has read it to its end and the recorder has received
    /// every event it forwarded. It stays unset while the watcher follows no
    /// transcript: none taken, or the resumed one left in the pre-spawn
    /// baseline. The recorder's session state reads the task ledger's
    /// classes as known only once it is set (Session-Activity-States.md T0).
    #[must_use]
    pub fn main_transcript_followed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.main_followed)
    }

    /// What the discovery this plan starts has done; it is updated while the
    /// watcher runs.
    #[must_use]
    pub fn discovery_stats(&self) -> Arc<DiscoveryStats> {
        Arc::clone(&self.discovery_stats)
    }

    /// Let the daemon watch for this discovery (`specs/AHR-Event-Fusion.md`
    /// § "Discovery wakeups through the daemon"), reached at the first of
    /// `sockets`, its task-manager sockets, that serves the subscription. All
    /// are tried each time, since a daemon's successor may serve another one.
    /// Discovery watches for itself whenever no daemon can.
    #[must_use]
    pub fn with_native_watch_sockets(mut self, sockets: impl IntoIterator<Item = PathBuf>) -> Self {
        self.native_watch_sockets = sockets.into_iter().collect();
        self
    }

    /// Learn that the recording stopped from `notice`, which the recording
    /// notifies (`Notify::notify_waiters`) whenever it sets the stop flag it
    /// passes to [`spawn_recorder_session_watcher`]
    /// (`specs/AHR-Event-Fusion.md` § "Tail wakeups"). Without one,
    /// discovery looks at the flag every [`DISCOVERY_STOP_CHECK_INTERVAL`]
    /// while it waits.
    #[must_use]
    pub fn with_stop_notice(mut self, notice: Option<Arc<tokio::sync::Notify>>) -> Self {
        self.stop_notice = notice;
        self
    }

    /// Let a followed file's watcher wait `fallback` for a nudge before it
    /// looks again anyway ([`TAIL_NUDGE_FALLBACK`]). Only tests use it.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    #[must_use]
    pub(crate) fn with_tail_fallback(mut self, fallback: Duration) -> Self {
        self.tail_fallback = fallback;
        self
    }

    /// Run discovery on its timer, as when its roots cannot be watched for
    /// changes, giving `reason`. Only the Linux and macOS discovery-wakeup
    /// tests use it.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    #[must_use]
    pub(crate) fn with_discovery_polling(mut self, reason: &str) -> Self {
        self.discovery_polling = Some(reason.to_owned());
        self
    }

    /// Override how long a held lease that names neither an agent nor a
    /// recorder counts as a recording still starting
    /// ([`DEFAULT_AGENTLESS_LEASE_GRACE`]).
    #[must_use]
    pub fn with_agentless_lease_grace(mut self, grace: Duration) -> Self {
        self.agentless_grace = grace;
        self
    }

    /// Where the watcher this plan starts logs each attribution decision it
    /// takes on a main session, for the recorder to write into its AHR
    /// (`specs/AHR-Event-Fusion.md` rule 3, "Each attribution decision is
    /// recorded in the AHR"): a session followed is logged when its watcher
    /// starts, one left out when it is first left out.
    #[must_use]
    pub fn attribution_log(&self) -> AttributionLog {
        self.attribution.clone()
    }

    /// Where the watcher this plan starts reports each time it can no longer
    /// watch its native roots and runs on its timer, and each time it watches
    /// again, for the recorder to write into its AHR
    /// (`specs/AHR-Event-Fusion.md` § "Discovery watch reports").
    #[must_use]
    pub fn discovery_watch_log(&self) -> DiscoveryWatchLog {
        self.discovery_watch.clone()
    }

    /// The process the recorder started the agent as (the PTY child). The
    /// watcher follows the session a Claude Code agent goes on in after
    /// `/clear` only for a registration of this process or one it started
    /// (#682); without it, a second session fails closed as for every agent.
    ///
    /// The pid is also written into each lease file this recording holds,
    /// so another recording of the same tuple can tell a session of a
    /// recording run inside this one's agent from this one's own
    /// ([`Self::other_recordings`]).
    #[must_use]
    pub fn with_agent_pid(mut self, agent_pid: Option<u32>) -> Self {
        self.agent_pid = agent_pid;
        if let Some(pid) = agent_pid {
            for lease in self.ownership_locks.iter() {
                if let Err(error) = lease.record_agent(pid) {
                    warn!(
                        lease = %lease.path.display(),
                        %error,
                        "recorder session watcher: could not record the agent in its lease; \
                         other recordings of the workspace defer to it"
                    );
                }
            }
        }
        self
    }

    /// The agents of the other live recordings of this recording's tuples:
    /// each lease file another recording holds (the tuple's lease, or a
    /// companion lease) names its agent once that recording has started it.
    /// A lease nobody holds belongs to a recording that has ended. Anything
    /// that cannot be read counts as a recording whose agent is unknown.
    fn other_recordings(&self) -> OtherRecordings {
        let own: HashSet<&Path> =
            self.ownership_locks.iter().map(|lease| lease.path.as_path()).collect();
        let mut others = OtherRecordings::default();
        for tuple in &self.tuples {
            let Some(lease_dir) = tuple.lease.parent() else {
                others.unknown = true;
                continue;
            };
            let mut paths = vec![tuple.lease.clone()];
            match companion_leases_in(lease_dir, &tuple.prefix) {
                Ok(companions) => paths.extend(companions),
                Err(_) => others.unknown = true,
            }
            for path in paths.iter().filter(|path| !own.contains(path.as_path())) {
                match held_lease(path) {
                    Ok(None) => self.forget_unnamed_lease(path),
                    Ok(Some(HeldLease {
                        agent: Some(pid), ..
                    })) => {
                        self.forget_unnamed_lease(path);
                        others.agents.insert(pid);
                    }
                    Ok(Some(HeldLease {
                        agent: None,
                        recorder: Some(recorder),
                    })) => {
                        self.forget_unnamed_lease(path);
                        // A recorder run inside this recording's agent will
                        // name an agent that descends from ours: no session
                        // of ours can be told from its, for as long as it
                        // lives. Any other recording (an outer one, a
                        // sibling) has an agent that is not ours or ours'
                        // descendant, so the registry places the sessions
                        // between us at once.
                        let nested =
                            self.agent_pid.is_none_or(|agent| descends_from(recorder, agent));
                        others.unknown |= nested;
                    }
                    Ok(Some(HeldLease {
                        agent: None,
                        recorder: None,
                    })) => others.unknown |= self.agentless_lease_still_starting(path),
                    Err(_) => others.unknown = true,
                }
            }
        }
        others
    }

    /// Whether the held lease at `path`, which names neither an agent nor a
    /// recorder, may still be a recording starting: it is until the grace
    /// after this recording first saw it so. A poisoned lock is read as
    /// "still starting", the rule this replaces.
    fn agentless_lease_still_starting(&self, path: &Path) -> bool {
        let Ok(mut seen) = self.agentless_leases.lock() else {
            return true;
        };
        let now = std::time::Instant::now();
        let first = seen.entry(path.to_path_buf()).or_insert(FirstSeenUnnamed {
            at: now,
            logged: false,
        });
        let starting = now.duration_since(first.at) < self.agentless_grace;
        if !starting && !first.logged {
            first.logged = true;
            info!(
                lease = %path.display(),
                "recorder session watcher: a recording of this workspace has held its lease \
                 without naming an agent or a recorder past the grace; placing this \
                 recording's sessions without it"
            );
        }
        starting
    }

    /// Forget when `path` was first seen unnamed: it reads unheld or named
    /// now, so a recording that holds it later is given a grace of its own.
    fn forget_unnamed_lease(&self, path: &Path) {
        if let Ok(mut seen) = self.agentless_leases.lock() {
            seen.remove(path);
        }
    }

    /// Whether this recording may follow `session_file`, a session no
    /// session map names: only as the first recording of its root's tuple,
    /// alone on it since launch (rule 3). The companion leases are read now,
    /// after the scan that found the session, so a recording that joined
    /// before the session appeared is seen.
    fn may_follow_unmapped(&mut self, session_file: &Path) -> bool {
        self.tuples
            .iter_mut()
            .find(|tuple| session_file.starts_with(&tuple.root))
            .and_then(|tuple| tuple.first.as_mut())
            .is_some_and(|companions| !companions.joined())
    }

    /// Whether an unmapped session under some root would not be followed
    /// ([`Self::may_follow_unmapped`]): seeing the session map while a short
    /// run lives is then what decides whether its session is recorded.
    fn needs_the_session_map(&mut self) -> bool {
        self.tuples
            .iter_mut()
            .any(|tuple| tuple.first.as_mut().is_none_or(|companions| companions.joined()))
    }

    /// The reason rule 3 gives for `attribution` on `session_file`, whose
    /// [`AttributionReason::followed`] says whether it is followed: the
    /// child's session is this recording's own as its tuple's first and
    /// joined as a companion; an unmapped one is followed only as
    /// [`Self::may_follow_unmapped`] allows.
    fn attribution_reason(
        &mut self,
        attribution: SessionAttribution,
        session_file: &Path,
    ) -> AttributionReason {
        match attribution {
            SessionAttribution::Child => {
                let companion = self
                    .tuples
                    .iter()
                    .find(|tuple| session_file.starts_with(&tuple.root))
                    .is_some_and(|tuple| tuple.first.is_none());
                if companion {
                    AttributionReason::Joined
                } else {
                    AttributionReason::Own
                }
            }
            SessionAttribution::Another => AttributionReason::Another,
            SessionAttribution::Unmapped if self.may_follow_unmapped(session_file) => {
                AttributionReason::UnmappedAlone
            }
            SessionAttribution::Unmapped => AttributionReason::Unknown,
        }
    }

    /// List every native session file the watcher pins in `ledger`
    /// (`specs/Fleet-Session-Archive.md` §3 "Exclusions"): each discovered
    /// file, and the resumed transcript unless `resumed_in_place`.
    ///
    /// A transcript the launcher installed from an archived recording is all
    /// on the server already, so it is listed; a native session resumed in
    /// place (`resumed_in_place`, FSA7b) holds history this recording never
    /// saw, which only the import uploads, so it is not.
    #[must_use]
    pub fn listing_sessions_in(
        mut self,
        ledger: RecordedNativeSessionsLedger,
        resumed_in_place: bool,
    ) -> Self {
        self.ledger = Some(ledger);
        self.resumed_in_place = resumed_in_place;
        self
    }

    /// Say that the launch continues an earlier session of the agent
    /// ([`launch_resume`], from the launch's arguments). The session's file,
    /// or its row in a shared store, existed before the launch, so the
    /// pre-spawn baseline holds it; discovery then also follows that session
    /// once the agent writes to it after the launch started, from its
    /// pre-launch state, and sends its header ([`resumed_session_of_launch`]).
    ///
    /// The recorder names the session here, before the child starts
    /// (`specs/AHR-Event-Fusion.md` § Native Session Ownership Invariant,
    /// rule 4): the one the arguments name, or, for a launch that continues
    /// the most recent session, the one the agent picks among the sessions
    /// the baseline holds ([`most_recent_baseline_session`]). When that
    /// cannot be told (a tie, or the agent's pick is a session the recorder
    /// does not follow), none is named and nothing pre-launch is followed.
    #[must_use]
    pub fn continuing_launch(mut self, resume: Option<LaunchResume>) -> Self {
        self.continued_session_id = match resume {
            Some(LaunchResume::Named(session_id)) => Some(session_id),
            Some(LaunchResume::MostRecent(sessions)) => most_recent_baseline_session(
                &self.agent,
                &self.baseline,
                &self.expected_cwd,
                sessions,
            ),
            None => None,
        };
        self
    }

    /// The id of the earlier session the launch continues, as
    /// [`Self::continuing_launch`] named it; `None` when it named none.
    #[must_use]
    pub fn continued_session_id(&self) -> Option<&str> {
        self.continued_session_id.as_deref()
    }

    /// Say that the launch forks a native session into a new one whose id
    /// it names ([`launch_fork`], from the launch's arguments: Claude Code's
    /// `--resume S --fork-session --session-id F`).
    ///
    /// The fork writes a new transcript, `F.jsonl`, that opens with S's
    /// copied history. Its first records are S's, stamped before the launch,
    /// so the ordinary proof, which bounds a session by its first record's
    /// time, rejects it. Named here, before the child starts, discovery
    /// accepts that one file in its place when it is a new (non-baseline)
    /// main transcript, a regular file with one link born at or after the
    /// launch (its file system birth time; none known means not accepted),
    /// declaring F (or S, whose records it copied) and the launch's
    /// workspace. Attribution (rule 3) and the lease apply as for any
    /// candidate, and only the fork's own records are forwarded, not the
    /// copied history (`specs/AHR-Event-Fusion.md` § "Native Session
    /// Ownership Invariant", rule 4, the fork exception; operator,
    /// 2026-11-18). Only Claude Code forks this way; for another agent the
    /// fork is ignored.
    #[must_use]
    pub fn forking_launch(mut self, fork: Option<LaunchFork>) -> Self {
        self.forked = fork.filter(|fork| {
            let claude = self.agent == AgentType::ClaudeCode;
            if !claude {
                debug!(
                    agent = ?self.agent,
                    fork_session_id = %fork.session_id,
                    "recorder session watcher: only a Claude Code fork names its transcript; \
                     not following the fork by its id"
                );
            }
            claude
        });
        if let Some(fork) = &self.forked {
            info!(
                fork_session_id = %fork.session_id,
                origin_session_id = ?fork.origin_session_id,
                "recorder session watcher: the launch forks a native session under a named id; \
                 its transcript is followed from its own records"
            );
        }
        self
    }

    /// The new session the launch forks into, as [`Self::forking_launch`]
    /// named it; `None` when it named none.
    #[must_use]
    pub fn forked_session(&self) -> Option<&LaunchFork> {
        self.forked.as_ref()
    }
}

/// List the native session file a launch pinned in its ledger, if it has one.
/// A failure is logged, never fatal: it costs a duplicate upload later.
fn list_pinned_session(
    ledger: Option<&RecordedNativeSessionsLedger>,
    agent: &AgentType,
    native_session_id: &str,
    session_file: &Path,
) {
    let Some(ledger) = ledger else {
        return;
    };
    if let Err(error) = ledger.record(agent, native_session_id, session_file) {
        warn!(
            ?agent,
            %error,
            ledger = %ledger.path().display(),
            "recorder session watcher: could not list the pinned native session; a later \
             import may upload it a second time"
        );
    }
}

/// Attribute a main session's transcript to this execution in the
/// execution-transcript record beside the ledger
/// (`crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME`), forks
/// included: a relaunch of the session recovers the lost execution's
/// conversation only from a transcript listed there. A failure is logged,
/// never fatal: it costs that recovery, never the recording.
fn attribute_execution_transcript(
    ledger: Option<&RecordedNativeSessionsLedger>,
    agent: &AgentType,
    native_session_id: &str,
    session_file: &Path,
) {
    let Some(ledger) = ledger else {
        return;
    };
    if let Err(error) = ledger.record_execution(agent, native_session_id, session_file) {
        warn!(
            ?agent,
            %error,
            record = %ledger.execution_path().display(),
            "recorder session watcher: could not attribute the native session to this \
             execution; a relaunch after it is lost cannot recover its conversation"
        );
    }
}

/// A native transcript that existed before the child started and that the
/// launcher named as the session the child resumes (`ah agent record
/// --follow-native-session`, which `ah session resume --agent` and
/// `ah session resume-ahr` pass after installing it).
///
/// It is the one exception to the pre-spawn baseline, and a narrow one: it is
/// followed from `start_offset`, its length when the launch was prepared, so
/// only what the resumed agent appends is forwarded and none of the history it
/// already held. Every other baseline file stays ineligible.
#[derive(Debug)]
struct ResumedNativeSource {
    /// Canonical path, inside one of the plan's roots.
    path: PathBuf,
    /// The native session ID its first record declares.
    session_id: String,
    identity: NativeSessionFileIdentity,
    created: Option<SystemTime>,
    /// The file's length when the launch was prepared: a record boundary.
    start_offset: u64,
    /// The file, open, so its inode number cannot be recycled.
    inode_pin: Option<Arc<File>>,
}

/// Filesystem-assigned identity of a session source or watched root. An
/// inequality means the path now names a different filesystem object (log
/// rotation / atomic replace) rather than an appended-to one. `len` and
/// `modified` are deliberately kept out of it — a rotation can reproduce both.
///
/// On Unix this is `(st_dev, st_ino)`, which names one object only while that
/// object exists: once the last link and the last open descriptor are gone, the
/// filesystem may hand the inode number to the next file it creates (ext4 does
/// so immediately). A comparison that must survive a delete-and-recreate
/// therefore needs the original kept alive, which is what
/// [`NativeSessionSourceProof`] does by holding the source open.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) struct NativeSessionFileIdentity {
    primary: u64,
    secondary: u64,
}

/// Immutable proof that one native source belonged to a launch when selected.
///
/// The filesystem identity is intentionally private. Callers can pin the
/// declared session ID and revalidate the complete proof before forwarding an
/// event, but cannot accidentally compare only path text or timestamps.
///
/// On Unix the proof also holds the selected file open. That keeps its inode
/// allocated for as long as the proof lives, so a file created after the
/// source is deleted cannot be given the same `(st_dev, st_ino)` and pass
/// [`Self::still_matches`] as the original. (Windows identities carry the NTFS
/// sequence number, which changes when a file record is reused, and holding a
/// handle there would get in the way of the agent replacing its own file.)
///
/// Shared SQLite stores (OpenCode's and Goose's databases) are not held open:
/// closing any descriptor of a file drops every POSIX record lock this process
/// holds on it, including the locks of the watchers' own SQLite connections
/// to that database, and proofs are dropped on every discovery scan.
#[derive(Clone, Debug)]
struct NativeSessionSourceProof {
    session_id: String,
    parent_session_id: Option<String>,
    identity: NativeSessionFileIdentity,
    /// When the selected file was created, where the platform reports it;
    /// read from the same `stat` as `identity`. It tells the file apart from
    /// a pre-spawn file whose inode number it was given
    /// ([`NativeSessionWatchBaseline::holds_object`]).
    created: Option<SystemTime>,
    /// The selected file, open, so its inode number cannot be recycled
    /// (`None` on Windows and for shared SQLite stores).
    _inode_pin: Option<Arc<File>>,
    /// `Some(offset)` for the transcript the launcher named as the resumed
    /// session ([`ResumedNativeSource`]): ownership is the launcher's naming,
    /// not the launch time boundary, and nothing before `offset` is ever
    /// forwarded.
    resumed_from: Option<u64>,
    /// An OpenCode session the launch continues ([`LaunchResume`]): its
    /// store (session file or shared database) predates the launch, so
    /// ownership is the launch's naming and the workspace, revalidated by
    /// [`resumed_store_still_matches`]; its history is kept out by the
    /// watcher (`OpenCodeSessionWatcher::with_history_before`).
    resumed_store: bool,
    /// `Some` for the transcript of the fork the launch named
    /// ([`NativeSessionWatchPlan::forking_launch`]): ownership is the
    /// launch's naming of the file, its birth time and its declared workspace
    /// ([`forked_native_session_source_proof`]), not its first record's
    /// time, and its copied history is not forwarded ([`ForkHistorySkip`]).
    forked: Option<ForkedTranscript>,
}

/// What the proof of a fork's transcript keeps of the fork the launch named.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ForkedTranscript {
    /// The session the fork copies, when the launch named it: the copied
    /// history's records may declare it rather than the fork.
    origin_session_id: Option<String>,
}

/// Two proofs are equal when they name the same session in the same file; the
/// descriptors that pin that file are not part of the comparison.
impl PartialEq for NativeSessionSourceProof {
    fn eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.parent_session_id == other.parent_session_id
            && self.identity == other.identity
            && self.created == other.created
            && self.resumed_from == other.resumed_from
            && self.resumed_store == other.resumed_store
            && self.forked == other.forked
    }
}

impl Eq for NativeSessionSourceProof {}

/// Require the same launch-owned source proof on consecutive discovery scans
/// before opening a watcher. This keeps a native agent's initial atomic file
/// replacement from being mistaken for a hostile replacement after pinning.
/// Once a watcher is pinned, [`NativeSessionSourceProof::still_matches`]
/// continues to reject every identity change.
fn native_session_candidate_is_stable(
    pending_sources: &mut HashMap<PathBuf, NativeSessionSourceProof>,
    path: &Path,
    source_proof: &NativeSessionSourceProof,
) -> bool {
    let stable = pending_sources.get(path) == Some(source_proof);
    pending_sources.insert(path.to_path_buf(), source_proof.clone());
    stable
}

impl NativeSessionSourceProof {
    /// Stable native session identifier selected for this source.
    fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Revalidate file identity plus launch ownership metadata.
    fn still_matches(
        &self,
        path: &Path,
        agent: &AgentType,
        expected_cwd: &Path,
        launch_started_at: SystemTime,
    ) -> bool {
        if self.resumed_store {
            return resumed_store_still_matches(
                path,
                agent,
                expected_cwd,
                &self.session_id,
                self.identity,
            );
        }
        if let Some(fork) = &self.forked {
            return forked_native_source_still_matches(
                path,
                agent,
                expected_cwd,
                &self.session_id,
                fork.origin_session_id.as_deref(),
                self.identity,
                self.created,
            );
        }
        if let Some(start_offset) = self.resumed_from {
            return resumed_native_source_still_matches(
                path,
                agent,
                expected_cwd,
                &self.session_id,
                self.identity,
                start_offset,
            );
        }
        native_session_source_still_matches(
            path,
            agent,
            expected_cwd,
            launch_started_at,
            &self.session_id,
            self.parent_session_id.as_deref(),
            self.identity,
        )
    }
}

impl NativeSessionFileIdentity {
    pub(super) fn is_available(self) -> bool {
        self != Self::default()
    }
}

#[cfg(unix)]
pub(super) fn native_session_file_identity(
    _path: &Path,
    metadata: &Metadata,
) -> NativeSessionFileIdentity {
    use std::os::unix::fs::MetadataExt as _;

    // `(st_dev, st_ino)` is already carried by the `stat` we performed, so no
    // extra syscall is needed here.
    NativeSessionFileIdentity {
        primary: metadata.dev(),
        secondary: metadata.ino(),
    }
}

/// Windows counterpart of `(st_dev, st_ino)`:
/// `(dwVolumeSerialNumber, nFileIndexHigh:nFileIndexLow)` from
/// [`GetFileInformationByHandle`].
///
/// # Why the raw Win32 call instead of `std::os::windows::fs::MetadataExt`
///
/// `MetadataExt::volume_serial_number()` and `MetadataExt::file_index()` expose
/// exactly these fields, but both are nightly-only behind the
/// `windows_by_handle` library feature (tracking issue
/// <https://github.com/rust-lang/rust/issues/63010>, open since 2019 — they
/// return `None` unless the `Metadata` came from an open handle, which
/// `std::fs::metadata` does not guarantee). Using them makes the whole crate
/// fail to compile on stable with `error[E0658]`. Do **not** "simplify" this
/// back to `MetadataExt`; go through the documented Win32 API instead.
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle>
///
/// The handle is opened with zero desired access (metadata query only, so no
/// read permission is required) and `FILE_FLAG_BACKUP_SEMANTICS`, which is what
/// permits opening directories as well as regular files. `std`'s default share
/// mode (read | write | delete) is kept so the observed agent can still rotate
/// or delete the file while we look at it.
///
/// On failure this returns a zeroed identity. Recorder discovery treats that
/// sentinel as unavailable and fails closed rather than forwarding from a path
/// whose replacement cannot be detected.
#[cfg(windows)]
pub(super) fn native_session_file_identity(
    path: &Path,
    _metadata: &Metadata,
) -> NativeSessionFileIdentity {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };

    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
    else {
        return NativeSessionFileIdentity::default();
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns the handle and outlives the call, and `info` is a
    // live, correctly sized, properly aligned out-parameter.
    let queried =
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle() as isize), &raw mut info) };
    if queried.is_err() {
        return NativeSessionFileIdentity::default();
    }

    NativeSessionFileIdentity {
        primary: u64::from(info.dwVolumeSerialNumber),
        secondary: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    }
}

#[cfg(not(any(unix, windows)))]
pub(super) fn native_session_file_identity(
    _path: &Path,
    metadata: &Metadata,
) -> NativeSessionFileIdentity {
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    NativeSessionFileIdentity {
        primary: created.map(|duration| duration.as_secs()).unwrap_or_default(),
        secondary: created.map(|duration| u64::from(duration.subsec_nanos())).unwrap_or_default(),
    }
}

/// Whether the recorder knows how to watch a native session file for this agent.
pub fn agent_has_recorder_session_watcher(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Goose
            | AgentType::OpenCode
            | AgentType::Grok
            | AgentType::Gemini
            | AgentType::Qwen
            | AgentType::Copilot
            | AgentType::AntiGravity
    )
}

/// Look up an environment value from the recorder's `--env KEY=VALUE` overrides,
/// falling back to the recorder process's own environment.
fn env_lookup(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(key).ok())
        .filter(|v| !v.trim().is_empty())
}

/// Read only an explicit child environment override. Unlike [`env_lookup`],
/// this never falls back to the recorder process's ambient environment.
fn child_env_lookup(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .rev()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value.clone())
        .filter(|value| !value.trim().is_empty())
}

fn explicit_child_home(env: &[(String, String)]) -> Option<PathBuf> {
    child_env_lookup(env, "HOME")
        .or_else(|| child_env_lookup(env, "USERPROFILE"))
        .map(PathBuf::from)
}

/// AH-managed native home (`$AH_HOME|$HOME/.agent-harbor/agents/<name>`).
fn ah_managed_native_home(agent: &AgentType, env: &[(String, String)]) -> Option<PathBuf> {
    let base = env_lookup(env, "AH_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("AH_HOME").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .map(|home| home.join(".agent-harbor"))
        })?;
    let name = match agent {
        AgentType::ClaudeCode => "claude",
        AgentType::Codex => "codex",
        AgentType::Goose => "goose",
        AgentType::OpenCode => "opencode",
        AgentType::Grok => "grok",
        AgentType::Gemini => "gemini",
        AgentType::Qwen => "qwen",
        AgentType::Copilot => "copilot",
        AgentType::AntiGravity => "agy",
        _ => return None,
    };
    Some(base.join("agents").join(name))
}

/// AH-managed native home selected by an explicit child `AH_HOME` override.
///
/// A recorder often launches an `ah <agent>` wrapper rather than the native
/// binary directly. In that shape the wrapper deliberately ignores the
/// recorder child's generic `HOME` for native state and provisions the agent
/// below `AH_HOME/agents/<name>`. Treat only an explicit override as an
/// additional root here; falling back to the recorder's ambient `AH_HOME`
/// alongside an explicit child `HOME` would escape the launch boundary.
fn explicit_ah_managed_native_home(agent: &AgentType, env: &[(String, String)]) -> Option<PathBuf> {
    let base = child_env_lookup(env, "AH_HOME").map(PathBuf::from)?;
    let name = match agent {
        AgentType::ClaudeCode => "claude",
        AgentType::Codex => "codex",
        AgentType::Goose => "goose",
        AgentType::OpenCode => "opencode",
        AgentType::Grok => "grok",
        AgentType::Gemini => "gemini",
        AgentType::Qwen => "qwen",
        AgentType::Copilot => "copilot",
        AgentType::AntiGravity => "agy",
        _ => return None,
    };
    Some(base.join("agents").join(name))
}

/// All candidate native session-file watch roots for `agent`, derived from the
/// child agent's environment. Ordered by preference; duplicates removed.
fn native_session_watch_roots(agent: &AgentType, env: &[(String, String)]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let push = |roots: &mut Vec<PathBuf>, p: Option<PathBuf>| {
        if let Some(p) = p {
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    };

    match agent {
        AgentType::Codex => {
            // Native: `$CODEX_HOME/sessions` (CODEX_HOME defaults to `$HOME/.codex`).
            if let Some(codex_home) = child_env_lookup(env, "CODEX_HOME").map(PathBuf::from) {
                push(&mut roots, Some(codex_home.join("sessions")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".codex").join("sessions")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env)
                    .map(|h| h.join(".codex").join("sessions")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| h.join(".codex").join("sessions")),
                );
            }
        }
        AgentType::ClaudeCode => {
            if let Some(claude_home) = child_env_lookup(env, "CLAUDE_CONFIG_DIR").map(PathBuf::from)
            {
                push(&mut roots, Some(claude_home.join("projects")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".claude").join("projects")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env)
                    .map(|h| h.join(".claude").join("projects")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| h.join(".claude").join("projects")),
                );
            }
        }
        AgentType::Goose => {
            // Goose 1.28 checks GOOSE_PATH_ROOT before its platform strategy.
            // Honour an explicit child override first; otherwise derive the
            // platform-specific etcetera root (XDG data on unix, roaming
            // APPDATA on Windows). Watching lower-precedence roots when an
            // explicit path root exists would miss the real store and could
            // ingest unrelated state.
            if let Some(path_root) =
                child_env_lookup(env, GOOSE_PATH_ROOT_ENV_VAR).map(PathBuf::from)
            {
                push(
                    &mut roots,
                    Some(goose_sessions_dir_under_path_root(&path_root)),
                );
            } else if let Some(data_home) =
                child_env_lookup(env, goose_data_home_env_var()).map(PathBuf::from)
            {
                push(
                    &mut roots,
                    Some(goose_sessions_dir_under_data_home(&data_home)),
                );
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(goose_sessions_dir(&home)));
            }
            // `ah goose` wrappers provision their native home below an explicit
            // AH_HOME and remove GOOSE_PATH_ROOT in GooseAgent::prepare_launch.
            // Retain that second explicit producer root when present.
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env).map(|h| goose_sessions_dir(&h)),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| goose_sessions_dir(&h)),
                );
            }
        }
        AgentType::OpenCode => {
            // OpenCode honours `XDG_DATA_HOME` on every platform, Windows
            // included, and otherwise uses `$HOME/.local/share/opencode`
            // (`ah_core::agent_paths`, which also decides that an empty or
            // relative value is no data home).
            let data_home = child_env_lookup(env, OPENCODE_DATA_HOME_ENV_VAR);
            if let Some(data_home) = rooted_env_dir(data_home.as_deref().map(OsStr::new)) {
                push(
                    &mut roots,
                    Some(opencode_data_dir_under_data_home(&data_home)),
                );
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(opencode_data_dir(&home, None)));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env).map(|h| opencode_data_dir(&h, None)),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| opencode_data_dir(&h, None)),
                );
            }
        }
        AgentType::Grok => {
            if let Some(grok_home) = child_env_lookup(env, "GROK_HOME").map(PathBuf::from) {
                push(&mut roots, Some(grok_home.join("sessions")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".grok").join("sessions")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env)
                    .map(|h| h.join(".grok").join("sessions")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| h.join(".grok").join("sessions")),
                );
            }
        }
        AgentType::Gemini => {
            // Gemini 0.40.1 treats GEMINI_CLI_HOME as a homedir override and
            // appends `.gemini` itself. Honor that explicit producer root ahead
            // of HOME, then retain an explicit AH wrapper root when present.
            // Never add the recorder's ambient home beside an explicit root.
            if let Some(home) = child_env_lookup(env, "GEMINI_CLI_HOME").map(PathBuf::from) {
                push(&mut roots, Some(home.join(".gemini/tmp")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".gemini/tmp")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env).map(|h| h.join(".gemini/tmp")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|h| h.join(".gemini/tmp")),
                );
            }
        }
        AgentType::Qwen => {
            // Qwen treats QWEN_RUNTIME_DIR as the runtime output base itself;
            // QWEN_HOME is the lower-precedence config/runtime base and likewise
            // does not append `.qwen`. Session transcripts live below
            // projects/<cwd-slug>/chats.
            if let Some(runtime_dir) = child_env_lookup(env, "QWEN_RUNTIME_DIR").map(PathBuf::from)
            {
                push(&mut roots, Some(runtime_dir.join("projects")));
            } else if let Some(qwen_home) = child_env_lookup(env, "QWEN_HOME").map(PathBuf::from) {
                push(&mut roots, Some(qwen_home.join("projects")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".qwen/projects")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env).map(|home| home.join(".qwen/projects")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env).map(|home| home.join(".qwen/projects")),
                );
            }
        }
        AgentType::Copilot => {
            // Copilot 1.0.40 resolves all session state below COPILOT_HOME,
            // falling back to `<os.homedir()>/.copilot`. XDG_STATE_HOME and
            // XDG_CONFIG_HOME are migration inputs, not live state roots.
            if let Some(copilot_home) = child_env_lookup(env, "COPILOT_HOME").map(PathBuf::from) {
                push(&mut roots, Some(copilot_home.join("session-state")));
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".copilot/session-state")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env)
                    .map(|home| home.join(".copilot/session-state")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env)
                        .map(|home| home.join(".copilot/session-state")),
                );
            }
        }
        AgentType::AntiGravity => {
            if let Some(gemini_dir) = child_env_lookup(env, "GEMINI_DIR").map(PathBuf::from) {
                push(
                    &mut roots,
                    Some(gemini_dir.join("antigravity-cli").join("brain")),
                );
            } else if let Some(home) = explicit_child_home(env) {
                push(&mut roots, Some(home.join(".gemini/antigravity-cli/brain")));
            }
            push(
                &mut roots,
                explicit_ah_managed_native_home(agent, env)
                    .map(|h| h.join(".gemini/antigravity-cli/brain")),
            );
            if roots.is_empty() {
                push(
                    &mut roots,
                    ah_managed_native_home(agent, env)
                        .map(|h| h.join(".gemini/antigravity-cli/brain")),
                );
            }
        }
        _ => {}
    }
    roots
}

/// Does `path` look like a native session file for `agent`?
fn is_native_session_file(path: &Path, agent: &AgentType) -> bool {
    let path_str = path.to_string_lossy().replace('\\', "/");
    match agent {
        // Every `.jsonl` of the projects store but the workflow tool's
        // journal, which sits beside the sub-agent transcripts it starts.
        AgentType::ClaudeCode => {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && crate::session_watchers::non_session_store_file(path).is_none()
        }
        AgentType::Goose => {
            path.extension().is_some_and(|ext| ext == "jsonl")
                || path
                    .file_name()
                    .is_some_and(|name| name == ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE)
        }
        AgentType::Codex => {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            (name.starts_with("rollout-") && name.ends_with(".jsonl"))
                || name.ends_with(".rollout.jsonl")
        }
        AgentType::OpenCode => {
            path.extension().is_some_and(|ext| ext == "db")
                || (path.extension().is_some_and(|ext| ext == "json")
                    && path_str.contains("/storage/session/"))
        }
        AgentType::Grok => path.file_name().is_some_and(|name| name == "chat_history.jsonl"),
        AgentType::Gemini => {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            name.starts_with("session-")
                && name.ends_with(".jsonl")
                && path.parent().and_then(Path::file_name).is_some_and(|name| name == "chats")
        }
        AgentType::Qwen => {
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                return false;
            };
            path.extension().is_some_and(|extension| extension == "jsonl")
                && path.parent().and_then(Path::file_name).is_some_and(|name| name == "chats")
                && uuid::Uuid::parse_str(stem)
                    .is_ok_and(|session_id| session_id.to_string() == stem)
        }
        AgentType::Copilot => {
            path.file_name().is_some_and(|name| name == "events.jsonl")
                && crate::session_watchers::copilot::copilot_session_id_from_path(path).is_some()
        }
        // Both transcripts of a conversation qualify; discovery then keeps one
        // per conversation (`collapse_antigravity_transcripts`).
        AgentType::AntiGravity => crate::agy_session::source::is_agy_transcript_path(path),
        _ => false,
    }
}

/// Keep one AntiGravity transcript per conversation from a discovery scan.
///
/// `agy` writes `transcript_full.jsonl` and the lossy `transcript.jsonl` (long
/// fields elided) with the same steps into the same logs directory, so a scan
/// can find two files that declare one session ID. Treating both as
/// candidates would make ownership ambiguous before pinning and fail the
/// recording closed after it. Per logs directory this keeps:
///
/// 1. the transcript already being tailed. A pinned source is never switched:
///    the other file's watcher would start from its first line and re-emit
///    every step already forwarded, and a cut-over by step index could not
///    tell whether the old watcher had forwarded all events of the last step.
///    A `transcript_full.jsonl` that appears after the recorder pinned
///    `transcript.jsonl` is reported once and the lossy file is tailed to the
///    end, so the recording neither duplicates nor loses steps;
/// 2. otherwise `transcript_full.jsonl` when the scan found it, else
///    `transcript.jsonl` (the precedence of
///    [`crate::agy_session::source::preferred_transcript_in_logs_dir`]).
///    A lossy candidate still waiting for its stability proof is replaced as
///    soon as the full file appears; nothing was forwarded from it yet.
///
/// A conversation with either transcript in the pre-spawn baseline predates
/// the launch and is dropped, so a resumed old conversation cannot become
/// eligible through its newer sibling file.
fn collapse_antigravity_transcripts(
    found: Vec<PathBuf>,
    watched_sources: &HashMap<PathBuf, NativeSessionSourceProof>,
    baseline_files: &HashSet<PathBuf>,
    reported_late_full: &mut HashSet<PathBuf>,
) -> Vec<PathBuf> {
    use crate::agy_session::source::{
        is_lossy_transcript_path, preferred_transcript_in_logs_dir, transcript_paths_in_logs_dir,
    };

    let found_set = found.iter().cloned().collect::<HashSet<_>>();
    let mut logs_dirs = std::collections::BTreeSet::new();
    let mut collapsed = Vec::with_capacity(found.len());
    for path in found {
        match path.parent() {
            Some(logs_dir) => {
                logs_dirs.insert(logs_dir.to_path_buf());
            }
            None => collapsed.push(path),
        }
    }
    for logs_dir in logs_dirs {
        let siblings = transcript_paths_in_logs_dir(&logs_dir);
        if siblings.iter().any(|sibling| baseline_files.contains(sibling)) {
            continue;
        }
        if let Some(watched) =
            siblings.iter().find(|sibling| watched_sources.contains_key(*sibling))
        {
            if is_lossy_transcript_path(watched)
                && found_set.contains(&siblings[0])
                && reported_late_full.insert(watched.clone())
            {
                warn!(
                    session_file = %watched.display(),
                    full_transcript = %siblings[0].display(),
                    "recorder session watcher: transcript_full.jsonl appeared after recording \
                     started on the lossy transcript.jsonl; continuing on the lossy file so no \
                     step is duplicated or lost (long fields stay elided in this recording)"
                );
            }
            collapsed.push(watched.clone());
            continue;
        }
        if let Some(preferred) =
            preferred_transcript_in_logs_dir(&logs_dir, |candidate| found_set.contains(candidate))
        {
            collapsed.push(preferred);
        }
    }
    collapsed.sort();
    collapsed
}

/// Every native session file of `agent` under `root`, appended to `out`;
/// returns how many directories were listed.
fn collect_native_session_files(
    root: &Path,
    agent: &AgentType,
    out: &mut Vec<PathBuf>,
) -> io::Result<u64> {
    let mut directories = vec![(root.to_path_buf(), 0_usize)];
    let mut scanned_entries = 0_usize;
    let mut directories_read = 0_u64;
    while let Some((directory, depth)) = directories.pop() {
        directories_read = directories_read.saturating_add(1);
        if depth > NATIVE_SESSION_SCAN_DEPTH_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "native session root {} exceeds the maximum scan depth of {}",
                    root.display(),
                    NATIVE_SESSION_SCAN_DEPTH_LIMIT
                ),
            ));
        }
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            scanned_entries = scanned_entries.saturating_add(1);
            if scanned_entries > NATIVE_SESSION_SCAN_ENTRY_LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "native session root {} exceeds the maximum scan size of {} entries",
                        root.display(),
                        NATIVE_SESSION_SCAN_ENTRY_LIMIT
                    ),
                ));
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            // A native root can contain user-controlled history. Never follow a
            // symlink out of the leased root and mistake the target for a session
            // owned by this launch.
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                directories.push((path, depth.saturating_add(1)));
            } else if file_type.is_file() && is_native_session_file(&path, agent) {
                out.push(path);
            }
        }
    }
    Ok(directories_read)
}

/// The native session files under discovery's roots, as its last full walk
/// found them and the changes its watch reported since amended them
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups", "the index of native
/// files"). A pass woken by a change reads the changed paths, not the whole
/// roots. The walk runs again after lost events, whenever the watch begins
/// to cover something new ([`DiscoveryWake::coverage_epoch`]), on every pass
/// of a discovery on its timer, and with the safety rescan.
#[derive(Debug, Default)]
struct NativeFileIndex {
    files: std::collections::BTreeSet<PathBuf>,
    /// The coverage epoch of the last full walk; `None` before one.
    walked_epoch: Option<u64>,
    /// The paths changed since the index was last brought up to date.
    changed: HashSet<PathBuf>,
    /// Events were lost since then: the next refresh walks.
    rescan: bool,
}

impl NativeFileIndex {
    /// Note what the watch reported, for the next [`Self::refresh`].
    fn note(&mut self, changes: &crate::session_watchers::discovery_wake::Changes) {
        self.rescan |= changes.rescan;
        self.changed.extend(changes.paths.keys().cloned());
    }

    /// Bring the index up to date for `roots` (those that exist): a full
    /// walk when `walk` or the index cannot be amended, else a read of each
    /// changed path under a root. Returns the directories listed, or the
    /// root whose walk failed and why.
    fn refresh(
        &mut self,
        roots: &[&Path],
        agent: &AgentType,
        epoch: u64,
        walk: bool,
    ) -> Result<u64, (PathBuf, io::Error)> {
        let changed = std::mem::take(&mut self.changed);
        if walk || self.rescan || self.walked_epoch != Some(epoch) {
            return self.walk(roots, agent, epoch);
        }
        let mut directories_read = 0_u64;
        for path in changed {
            if !roots.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    // A directory created, moved in or changed: what it
                    // holds now replaces what the index had under it.
                    self.forget_under(&path);
                    let mut found = Vec::new();
                    match collect_native_session_files(&path, agent, &mut found) {
                        Ok(read) => directories_read = directories_read.saturating_add(read),
                        // Removed again while read, or too big to amend:
                        // the walk decides.
                        Err(_) => return self.walk(roots, agent, epoch),
                    }
                    self.files.extend(found);
                }
                Ok(metadata) if metadata.is_file() && is_native_session_file(&path, agent) => {
                    self.files.insert(path);
                }
                // A symlink, or another file: no session file.
                Ok(_) => {
                    self.forget_under(&path);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.forget_under(&path);
                }
                Err(_) => return self.walk(roots, agent, epoch),
            }
        }
        if self.files.len() > NATIVE_SESSION_SCAN_ENTRY_LIMIT {
            // The walk enforces the limits on the roots.
            return self.walk(roots, agent, epoch);
        }
        Ok(directories_read)
    }

    /// Walk every root whole.
    fn walk(
        &mut self,
        roots: &[&Path],
        agent: &AgentType,
        epoch: u64,
    ) -> Result<u64, (PathBuf, io::Error)> {
        self.files.clear();
        self.walked_epoch = None;
        self.rescan = false;
        self.changed.clear();
        let mut found = Vec::new();
        let mut directories_read = 0_u64;
        for root in roots {
            let read = collect_native_session_files(root, agent, &mut found)
                .map_err(|error| (root.to_path_buf(), error))?;
            directories_read = directories_read.saturating_add(read);
        }
        self.files.extend(found);
        self.walked_epoch = Some(epoch);
        Ok(directories_read)
    }

    /// Drop `path` and everything the index holds under it.
    fn forget_under(&mut self, path: &Path) {
        let under = self
            .files
            .range(path.to_path_buf()..)
            .take_while(|file| file.starts_with(path))
            .cloned()
            .collect::<Vec<_>>();
        for file in under {
            self.files.remove(&file);
        }
    }

    /// The indexed files under `root`.
    fn files_under<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a PathBuf> + 'a {
        self.files
            .range(root.to_path_buf()..)
            .take_while(move |file| file.starts_with(root))
    }
}

fn capture_native_session_watch_baseline(
    agent: &AgentType,
    roots: &[PathBuf],
) -> io::Result<NativeSessionWatchBaseline> {
    let mut found = Vec::new();
    for root in roots {
        collect_native_session_files(root, agent, &mut found)?;
    }
    let shared_stores = found
        .iter()
        .filter(|path| is_shared_sqlite_store(path, agent))
        .map(|path| (path.clone(), capture_shared_store_baseline(path, agent)))
        .collect();
    let identities = found
        .iter()
        .filter_map(|path| {
            let metadata = std::fs::symlink_metadata(path).ok()?;
            let identity = native_session_file_identity(path, &metadata);
            identity.is_available().then(|| (identity, metadata.created().ok()))
        })
        .collect();
    let lengths = found
        .iter()
        .filter_map(|path| Some((path.clone(), std::fs::symlink_metadata(path).ok()?.len())))
        .collect();
    let files = found.into_iter().collect();
    Ok(NativeSessionWatchBaseline {
        files,
        identities,
        shared_stores,
        lengths,
    })
}

fn capture_shared_store_baseline(
    path: &Path,
    agent: &AgentType,
) -> NativeSessionSharedStoreBaseline {
    let Some((before, before_metadata)) = std::fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.file_type().is_file())
        .map(|metadata| (native_session_file_identity(path, &metadata), metadata))
    else {
        return NativeSessionSharedStoreBaseline::default();
    };
    if !before.is_available() {
        return NativeSessionSharedStoreBaseline::default();
    }

    let session_ids = declared_shared_sqlite_sessions(path, agent)
        .map(|sessions| sessions.into_iter().filter_map(|metadata| metadata.session_id).collect());
    let Some(after_metadata) = std::fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.file_type().is_file())
    else {
        return NativeSessionSharedStoreBaseline::default();
    };
    let after = native_session_file_identity(path, &after_metadata);
    if before != after
        || before_metadata.len() != after_metadata.len()
        || before_metadata.modified().ok() != after_metadata.modified().ok()
    {
        return NativeSessionSharedStoreBaseline::default();
    }

    NativeSessionSharedStoreBaseline {
        identity: before,
        session_ids,
    }
}

fn canonical_workspace(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "canonicalize native-session workspace {}: {error}",
                path.display()
            ),
        )
    })
}

/// The directory every native-session ownership lease of this user lives in.
///
/// The lease belongs to Agent Harbor, so it is never written into the
/// agent's own native home: with `--home-isolation host` that home is the
/// caller's real `~/.claude`, `~/.codex`, …, into which Agent Harbor writes
/// nothing (`specs/Credentials-Management.md` § "Stored accounts with the
/// host HOME").
///
/// It must still be one place for every recorder of this user, whatever its
/// build channel, `AH_HOME`, dev-mode workspace state directory, `TMPDIR` or
/// `XDG_RUNTIME_DIR`: two recorders that resolved different Agent Harbor
/// state roots can watch the same native home for the same workspace, and the
/// lease exists to refuse exactly that (`specs/Public/AHR-Event-Fusion.md`,
/// "Native Session Ownership Invariant", rule 3). So the location is derived
/// from nothing in the environment:
///
/// * macOS: `ah-native-session-leases` in the per-user temporary directory
///   `confstr(_CS_DARWIN_USER_TEMP_DIR)` names (`/var/folders/…/T/`). The
///   system creates that directory for this user only, so no other account
///   can occupy the path first, and `confstr` does not read `TMPDIR`.
/// * Other Unix: `/tmp/ah-native-session-leases-<euid>`, per user because
///   `/tmp` is shared, as the session socket fallback directory is
///   (`ah_cli::session_cmd::local_session_socket_dir`). Another account can
///   create it first; [`ensure_native_session_lease_dir`] then refuses it.
///   No fallback is taken: every location this user could compute instead,
///   that account could create first too, and a location only one recorder
///   knows would not exclude the others.
/// * Windows: `<FOLDERID_LocalAppData>\ah-native-session-leases`, which
///   `dirs` resolves through the known-folder API rather than an environment
///   variable.
///
/// The name carries no channel: the native home a lease guards is shared by
/// every build channel, so a release and a dev build must contend on it
/// (`specs/Local-State-Channels.md` § "State roots").
fn native_session_lease_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Ok(ah_core::launch_temp_dir::darwin_user_temp_dir()?.join("ah-native-session-leases"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        Ok(PathBuf::from(format!(
            "/tmp/ah-native-session-leases-{uid}"
        )))
    }
    #[cfg(not(unix))]
    {
        dirs::data_local_dir()
            .map(|dir| dir.join("ah-native-session-leases"))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no local application data directory for native session leases",
                )
            })
    }
}

/// Create the lease directory `dir` if needed, and refuse one this user does
/// not control.
///
/// Under the shared `/tmp` another account could create the directory first;
/// a lease file in a directory someone else controls could be removed and
/// re-created by them, which would let a second recorder take the "same"
/// lease. The directory is therefore required to be a real directory (not a
/// symlink) owned by this user, and is made private.
fn ensure_native_session_lease_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let metadata = std::fs::symlink_metadata(dir)?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if !metadata.is_dir() || metadata.uid() != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "native session lease directory {} is not a directory owned by this user \
                     (uid {uid}); another account may have created it first, and recording \
                     stays refused until it is removed",
                    dir.display()
                ),
            ));
        }
        if metadata.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// The lease file of the `(native session root, agent, canonical workspace)`
/// tuple, in `lease_dir`.
///
/// `root` is the root's canonical path ([`prospective_canonical_root`]), so
/// every spelling of one directory that canonicalization resolves (a symlinked
/// home, say) contends on one lease. The path, not the directory's filesystem
/// identity, is the key because a root may not exist yet when its lease is
/// taken: a launch before the agent first creates it and a launch after must
/// still exclude each other.
fn ownership_lease_path(
    lease_dir: &Path,
    root: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(format!("{agent:?}\0").as_bytes());
    digest.update(root.as_os_str().as_encoded_bytes());
    digest.update(b"\0");
    digest.update(expected_cwd.as_os_str().as_encoded_bytes());
    let digest = format!("{:x}", digest.finalize());
    lease_dir.join(format!("recorder-workspace-{}.lock", &digest[..32]))
}

/// The canonical path `requested` has, or will have once it is created.
///
/// An existing root is canonicalized. A missing one is its deepest existing
/// ancestor, canonicalized, joined with the components below it, which must be
/// plain names: a `..` after a missing component could name anything once the
/// components exist. Nothing is created.
fn prospective_canonical_root(requested: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut existing = requested;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    return Err(error);
                };
                if !matches!(
                    existing.components().next_back(),
                    Some(std::path::Component::Normal(_))
                ) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "{} has a component that is not a plain name below its missing part",
                            requested.display()
                        ),
                    ));
                }
                missing.push(name.to_owned());
                existing = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
            }
            Err(error) => return Err(error),
        }
    }
    let mut root = existing.canonicalize()?;
    for name in missing.into_iter().rev() {
        root.push(name);
    }
    Ok(root)
}

/// The filesystem identity of the native session root at canonical path
/// `root`, or `None` while it does not exist.
///
/// A root that exists must be a real directory (never a symlink) still
/// reached at `root` itself: an ancestor replaced by a symlink since `root`
/// was canonicalized would make the same path name another directory.
fn pinned_native_session_root_identity(
    root: &Path,
) -> io::Result<Option<NativeSessionFileIdentity>> {
    match std::fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let identity = native_session_root_identity(root)?;
    if root.canonicalize()? != root {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "native session root {} is no longer at its canonical path",
                root.display()
            ),
        ));
    }
    Ok(Some(identity))
}

/// Does `error` mean "another process already holds this lock" rather than a
/// hard failure?
///
/// On unix a failed `try_lock_exclusive` surfaces `EWOULDBLOCK`/`EAGAIN`, which
/// `std` maps to [`io::ErrorKind::WouldBlock`]. Windows instead reports
/// `ERROR_LOCK_VIOLATION` (33) or `ERROR_SHARING_VIOLATION` (32), and `std` has
/// no `ErrorKind` for either — they arrive as `Uncategorized`. Without this
/// normalization every caller that distinguishes "someone else is recording
/// this home" (retry / report contention) from "the lease is broken" (fail
/// closed) takes the wrong branch on Windows.
///
/// See <https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499->.
fn is_lock_contention(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::WouldBlock {
        return true;
    }
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        if matches!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION)
        ) {
            return true;
        }
    }
    false
}

/// A held native-session ownership lease: the locked lease file and the path
/// it was locked at.
#[derive(Debug)]
struct NativeSessionOwnershipLease {
    path: PathBuf,
    file: File,
}

impl NativeSessionOwnershipLease {
    /// Lock the lease file at `path`. Contention is the lock's own error,
    /// which [`is_lock_contention`] recognizes.
    ///
    /// A temporary-directory cleaner can remove an unheld lease file between
    /// its open and its lock. The lock is then held on a file no other
    /// recorder can reach, while the next one creates and locks a new file at
    /// the path. So a lock is kept only while the path still names the locked
    /// file, and otherwise taken again on the file now there.
    fn acquire(path: &Path) -> io::Result<Self> {
        const ATTEMPTS: usize = 3;
        for _ in 0..ATTEMPTS {
            let file = open_ownership_lock(path)?;
            file.try_lock_exclusive()?;
            let lease = Self {
                path: path.to_path_buf(),
                file,
            };
            // Name this recorder at once, replacing what a recording that
            // held the file before left, so another recording can tell a
            // lease of a recorder inside its agent from any other
            // ([`HeldLease`]).
            lease.write_text(&lease_text(Some(std::process::id()), None))?;
            match lease.refresh() {
                Ok(()) => return Ok(lease),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "native session ownership lease {} was removed while it was being locked, \
                 {ATTEMPTS} times",
                path.display()
            ),
        ))
    }

    /// Write `pid`, the recording's agent, into the lease file, replacing
    /// what it held ([`NativeSessionWatchPlan::other_recordings`]).
    fn record_agent(&self, pid: u32) -> io::Result<()> {
        self.write_text(&lease_text(Some(std::process::id()), Some(pid)))
    }

    /// Replace the lease file's content with `text`. The text is written
    /// over the old content before the file is cut to its length, so a
    /// reader never sees the empty file that truncating first would leave.
    fn write_text(&self, text: &str) -> io::Result<()> {
        use std::io::Write as _;
        let mut file = &self.file;
        // Blank out what a longer earlier text left past the new one in the
        // same write, so a reader between the write and the cut never reads
        // the earlier holder's `agent=` line as this recording's.
        let old_len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX).min(4096);
        let mut bytes = text.as_bytes().to_vec();
        if bytes.len() < old_len {
            bytes.resize(old_len, b' ');
        }
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&bytes)?;
        file.set_len(text.len() as u64)
    }

    /// Set the lease file's access and modification times to now, so no
    /// temporary-directory cleaner ages it out while it is held
    /// ([`OWNERSHIP_LEASE_REFRESH_INTERVAL`]), then check that its path still
    /// names it. An error of kind [`io::ErrorKind::NotFound`] means the lease
    /// file was removed or replaced: the lock no longer excludes anyone.
    fn refresh(&self) -> io::Result<()> {
        let now = SystemTime::now();
        self.file
            .set_times(std::fs::FileTimes::new().set_accessed(now).set_modified(now))?;
        if self.still_at_path()? {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "native session ownership lease {} was removed or replaced",
                    self.path.display()
                ),
            ))
        }
    }

    #[cfg(unix)]
    fn still_at_path(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt as _;
        let held = self.file.metadata()?;
        match std::fs::symlink_metadata(&self.path) {
            Ok(at_path) => Ok(held.dev() == at_path.dev() && held.ino() == at_path.ino()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Windows cannot remove a file another handle has open without delete
    /// sharing having been granted by every holder, and no cleaner ages
    /// `LocalAppData`, so the path keeps naming the locked file.
    #[cfg(not(unix))]
    fn still_at_path(&self) -> io::Result<bool> {
        Ok(true)
    }
}

/// Refresh every lease in `leases` ([`NativeSessionOwnershipLease::refresh`]).
fn refresh_ownership_leases(leases: &[NativeSessionOwnershipLease]) -> io::Result<()> {
    leases.iter().try_for_each(NativeSessionOwnershipLease::refresh)
}

/// This recording's role on one `(native session root, agent, canonical
/// workspace)` tuple (`specs/AHR-Event-Fusion.md` § "Native Session Ownership
/// Invariant", rule 3).
#[derive(Debug)]
struct TupleRole {
    root: PathBuf,
    /// The tuple's lease file, whoever holds it.
    lease: PathBuf,
    /// The file-name prefix of the tuple's companion leases.
    prefix: String,
    /// The tuple's first recording: it holds the tuple's exclusive lease and
    /// reads the companion leases beside it. `None` for a companion, which
    /// holds a companion lease of its own and follows only its child's
    /// sessions.
    first: Option<CompanionLeases>,
}

/// Where a tuple's first recording looks for the companion leases that tell
/// it another recording has joined the tuple.
#[derive(Debug)]
struct CompanionLeases {
    lease_dir: PathBuf,
    /// The file-name prefix every companion lease of the tuple has.
    prefix: String,
    /// A companion lease has existed since this recording's launch. Kept:
    /// the companion's child may have written sessions before it ended.
    joined: bool,
    /// The agent declares a session map, so a companion can join at all.
    /// Without one no listing is needed: a second recording is refused.
    joinable: bool,
}

impl CompanionLeases {
    fn of(lease: &Path, joinable: bool) -> Option<Self> {
        Some(Self {
            lease_dir: lease.parent()?.to_path_buf(),
            prefix: companion_lease_prefix(lease)?,
            joined: false,
            joinable,
        })
    }

    /// Whether another recording has joined the tuple since this one took
    /// its lease. A listing that fails or exceeds its bound counts as joined:
    /// a session no map names is then never followed.
    fn joined(&mut self) -> bool {
        if !self.joined && self.joinable {
            self.joined = match companion_leases_in(&self.lease_dir, &self.prefix) {
                Ok(companions) => !companions.is_empty(),
                Err(error) => {
                    warn!(
                        lease_dir = %self.lease_dir.display(),
                        %error,
                        "recorder session watcher: cannot read the companion leases; following \
                         no session that no session map names"
                    );
                    true
                }
            };
        }
        self.joined
    }
}

/// The file-name prefix of the companion leases of the tuple whose lease file
/// is `lease` (`<lease stem>.companion-`).
fn companion_lease_prefix(lease: &Path) -> Option<String> {
    Some(format!("{}.companion-", lease.file_stem()?.to_str()?))
}

/// A new companion lease path for the tuple whose lease file is `lease`.
fn new_companion_lease_path(lease: &Path) -> io::Result<PathBuf> {
    let prefix = companion_lease_prefix(lease).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("native session lease {} has no UTF-8 name", lease.display()),
        )
    })?;
    Ok(lease.with_file_name(format!("{prefix}{}.lock", uuid::Uuid::new_v4().simple())))
}

/// The companion lease files in `lease_dir` whose names start with `prefix`,
/// held or not. The directory holds every tuple's leases, so the listing is
/// bounded like a native-home scan.
fn companion_leases_in(lease_dir: &Path, prefix: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for (index, entry) in std::fs::read_dir(lease_dir)?.enumerate() {
        if index >= NATIVE_SESSION_SCAN_ENTRY_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!(
                    "native session lease directory {} holds more than \
                     {NATIVE_SESSION_SCAN_ENTRY_LIMIT} entries",
                    lease_dir.display()
                ),
            ));
        }
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| name.starts_with(prefix)) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Remove the companion leases of a tuple whose lease this recording has just
/// taken that no one holds: their recordings ended before this one started,
/// so they say nothing about who joins it. Each is removed while its lock is
/// held, so a companion that has just created it, and locks it after, finds
/// it gone and makes another ([`NativeSessionOwnershipLease::acquire`]).
fn remove_unheld_companion_leases(companions: &CompanionLeases) {
    let Ok(paths) = companion_leases_in(&companions.lease_dir, &companions.prefix) else {
        return;
    };
    for path in paths {
        // A young file may be a companion's that it has created and not
        // locked yet; only files quiet for COMPANION_LEASE_QUIET_AGE are
        // taken for an ended recording's.
        let quiet = std::fs::symlink_metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age >= COMPANION_LEASE_QUIET_AGE);
        if !quiet {
            continue;
        }
        let Ok(file) = open_ownership_lock(&path) else {
            continue;
        };
        if file.try_lock_exclusive().is_ok() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// How long an unheld companion lease must have been unchanged before a first
/// recording removes it ([`remove_unheld_companion_leases`]). A companion
/// creates its file and locks it at once, so a minute is far longer than
/// that gap, while a held lease is never removed whatever its age.
const COMPANION_LEASE_QUIET_AGE: Duration = Duration::from_secs(60);

/// What a held lease file says about the recording that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldLease {
    /// The recorder process that took the lease: `None` for a lease of an
    /// older recorder, or one read between the lock and the write.
    recorder: Option<u32>,
    /// The recording's agent, once it has started it.
    agent: Option<u32>,
}

/// The text of a lease file: `recorder=<pid>` and `agent=<pid>` lines, each
/// only once known. An older recorder wrote the agent's pid alone, which
/// [`parse_lease_text`] still reads.
fn lease_text(recorder: Option<u32>, agent: Option<u32>) -> String {
    let mut text = String::new();
    if let Some(pid) = recorder {
        text.push_str(&format!("recorder={pid}\n"));
    }
    if let Some(pid) = agent {
        text.push_str(&format!("agent={pid}\n"));
    }
    text
}

/// Read what [`lease_text`] (or an older recorder's bare agent pid) wrote.
fn parse_lease_text(text: &str) -> HeldLease {
    let mut held = HeldLease {
        recorder: None,
        agent: None,
    };
    for token in text.split_whitespace() {
        if let Some(pid) = token.strip_prefix("recorder=") {
            held.recorder = pid.parse().ok();
        } else if let Some(pid) = token.strip_prefix("agent=") {
            held.agent = pid.parse().ok();
        } else if let Ok(pid) = token.parse() {
            held.agent = Some(pid);
        }
    }
    held
}

/// Whether another recording holds the lease file at `path`, and what it
/// says: `Ok(None)` when no one holds it (or it is gone). The file is only
/// opened for reading, never created.
fn held_lease(path: &Path) -> io::Result<Option<HeldLease>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            return Ok(None);
        }
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(error)) if is_lock_contention(&error) => {}
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let mut text = String::new();
    (&file).take(128).read_to_string(&mut text)?;
    Ok(Some(parse_lease_text(&text)))
}

fn open_ownership_lock(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        options.mode(0o600);
    }
    options.open(path)
}

fn native_session_metadata_is_single_link_regular(metadata: &Metadata) -> bool {
    if !metadata.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.nlink() != 1 {
            return false;
        }
    }
    true
}

/// Open one native metadata/source file without following a final-component
/// symlink and pin the filesystem identity observed through the descriptor.
fn open_native_regular_file(path: &Path) -> Option<(File, NativeSessionFileIdentity)> {
    let before = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&before) {
        return None;
    }
    let expected_identity = native_session_file_identity(path, &before);
    if !expected_identity.is_available() {
        return None;
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !native_session_metadata_is_single_link_regular(&opened)
        || native_session_file_identity(path, &opened) != expected_identity
    {
        return None;
    }
    let after = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&after)
        || native_session_file_identity(path, &after) != expected_identity
    {
        return None;
    }
    Some((file, expected_identity))
}

fn native_session_root_identity(path: &Path) -> io::Result<NativeSessionFileIdentity> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("native session root {} is not a directory", path.display()),
        ));
    }
    let identity = native_session_file_identity(path, &metadata);
    if !identity.is_available() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "native session root identity is unavailable for {}",
                path.display()
            ),
        ));
    }
    Ok(identity)
}

/// Prepare fail-closed native session discovery before spawning a local child.
///
/// A successful plan proves four things used by discovery: the canonical
/// workspace, a pre-spawn time boundary, the exact native roots derived from
/// the child's environment, and exclusive ownership of each `(root,
/// workspace)` pair. If another recorder already owns a shared native home for
/// the same workspace this returns [`io::ErrorKind::WouldBlock`]; callers must
/// not launch with native ingestion enabled in that ambiguous state.
pub fn prepare_recorder_session_watcher(
    agent: &AgentType,
    env: &[(String, String)],
    expected_cwd: &Path,
) -> io::Result<NativeSessionWatchPlan> {
    prepare_recorder_session_watcher_resuming(agent, env, expected_cwd, None)
}

/// [`prepare_recorder_session_watcher`] for a launch that resumes the native
/// session in `resumed`, a transcript the launcher itself installed (or
/// otherwise owns) and names to the recorder (`ah agent record
/// --follow-native-session`).
///
/// `resumed` exists before the child starts, so the pre-spawn baseline holds
/// it and ordinary discovery would never forward it. Named here, it is
/// followed from its current length: the child's appended records are
/// forwarded, the history it already held is not
/// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant").
/// Naming it reaches no other file. It is refused, and the launch with it,
/// unless it is:
///
/// * a regular file with one link (not a symlink, not a hard link) that the
///   baseline scan found as a session file of `agent` under one of the
///   launch's native roots;
/// * one agent's own append-only JSONL transcript (Claude Code, Codex), whose
///   watcher starts at an exact byte offset;
/// * a main transcript (not a sub-agent's) whose first record declares a
///   native session ID and the launch's workspace;
/// * empty, or ending at a record boundary (`\n`), so the offset is the start
///   of the next record.
pub fn prepare_recorder_session_watcher_resuming(
    agent: &AgentType,
    env: &[(String, String)],
    expected_cwd: &Path,
    resumed: Option<&Path>,
) -> io::Result<NativeSessionWatchPlan> {
    let expected_cwd = canonical_workspace(expected_cwd)?;
    let requested_roots = native_session_watch_roots(agent, env);
    if requested_roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no native session roots are available for {agent:?}"),
        ));
    }

    // A root is never created here: with `--home-isolation host` it is under
    // the caller's own HOME, where Agent Harbor writes nothing
    // (`specs/Credentials-Management.md` § "Stored accounts with the host
    // HOME"). The agent creates it when it writes its first session; until
    // then it is watched at its prospective canonical path.
    let mut roots = Vec::with_capacity(requested_roots.len());
    for requested_root in requested_roots {
        let root = prospective_canonical_root(&requested_root).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "canonicalize native session root {}: {error}",
                    requested_root.display()
                ),
            )
        })?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    let lease_dir = native_session_lease_dir()?;
    ensure_native_session_lease_dir(&lease_dir).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "prepare native session lease directory {}: {error}",
                lease_dir.display()
            ),
        )
    })?;
    let mut ownership_locks = Vec::with_capacity(roots.len());
    let mut tuples = Vec::with_capacity(roots.len());
    let mut root_identities = HashMap::with_capacity(roots.len());
    for root in &roots {
        let identity_before_lock = pinned_native_session_root_identity(root)?;
        let lock_path = ownership_lease_path(&lease_dir, root, agent, &expected_cwd);
        let failed = |path: &Path, error: io::Error| {
            io::Error::new(
                error.kind(),
                format!(
                    "take native session ownership lease {}: {error}",
                    path.display()
                ),
            )
        };
        // The first recording of the tuple takes its lease; a later one of an
        // agent whose store declares a session map joins it with a companion
        // lease and follows only its child's sessions. Without a map it
        // could tell its child's sessions from the first one's by nothing,
        // so it runs without native ingestion (rule 3).
        let (lock, first) = match NativeSessionOwnershipLease::acquire(&lock_path) {
            Ok(lock) => {
                let companions =
                    CompanionLeases::of(&lock_path, native_session_process_map(agent).is_some());
                if let Some(companions) = companions.as_ref().filter(|leases| leases.joinable) {
                    remove_unheld_companion_leases(companions);
                }
                (lock, companions)
            }
            Err(error) if is_lock_contention(&error) => {
                if native_session_process_map(agent).is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!(
                            "native session home {} is already being recorded for workspace \
                             {}, and {agent:?} declares no session map to tell the recordings' \
                             sessions apart: {error}",
                            root.display(),
                            expected_cwd.display()
                        ),
                    ));
                }
                info!(
                    ?agent,
                    root = %root.display(),
                    workspace = %expected_cwd.display(),
                    "another recording holds this native home's lease for the workspace; \
                     joining it, following only the sessions the agent's session map names \
                     for this recording's agent"
                );
                let companion = new_companion_lease_path(&lock_path)?;
                let lock = NativeSessionOwnershipLease::acquire(&companion)
                    .map_err(|error| failed(&companion, error))?;
                (lock, None)
            }
            Err(error) => return Err(failed(&lock_path, error)),
        };
        let identity_after_lock = pinned_native_session_root_identity(root)?;
        // A root absent before the lease and present after it was created
        // by someone else meanwhile; it is pinned when discovery first sees
        // it, like any root created after launch. Every other change is a
        // replacement.
        if identity_before_lock.is_some() && identity_before_lock != identity_after_lock {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "native session root {} changed while acquiring its ownership lease",
                    root.display()
                ),
            ));
        }
        root_identities.insert(root.clone(), identity_before_lock);
        ownership_locks.push(lock);
        tuples.push(TupleRole {
            root: root.clone(),
            prefix: companion_lease_prefix(&lock_path).unwrap_or_default(),
            lease: lock_path,
            first,
        });
    }

    // Only roots that existed when the lease was taken have a baseline: a
    // root created since holds nothing from before the launch that an
    // ownership proof (workspace, creation time, session ID) would accept.
    let present_roots: Vec<PathBuf> = roots
        .iter()
        .filter(|root| root_identities.get(*root).is_some_and(Option::is_some))
        .cloned()
        .collect();
    let baseline = capture_native_session_watch_baseline(agent, &present_roots)?;
    let resumed = resumed
        .map(|path| resumed_native_source(path, agent, &baseline, &expected_cwd))
        .transpose()?;
    Ok(NativeSessionWatchPlan {
        agent: agent.clone(),
        roots,
        root_identities,
        baseline,
        expected_cwd,
        launch_started_at: SystemTime::now(),
        ownership_locks: Arc::new(ownership_locks),
        tuples,
        resumed,
        ledger: None,
        resumed_in_place: false,
        continued_session_id: None,
        forked: None,
        agent_pid: None,
        main_followed: Arc::new(AtomicBool::new(false)),
        agentless_leases: std::sync::Mutex::new(HashMap::new()),
        agentless_grace: DEFAULT_AGENTLESS_LEASE_GRACE,
        discovery_stats: Arc::new(DiscoveryStats::default()),
        discovery_polling: None,
        native_watch_sockets: Vec::new(),
        tail_fallback: TAIL_NUDGE_FALLBACK,
        stop_notice: None,
        attribution: AttributionLog::default(),
        discovery_watch: DiscoveryWatchLog::default(),
    })
}

/// [`prepare_recorder_session_watcher`] for a launch whose agent resumes the
/// native session `session_id` in place by its id (Claude Code's
/// `--resume <id>` among the agent's own arguments), when the launcher does
/// not name the transcript itself.
///
/// The transcript is the one main transcript of that session the baseline of
/// this launch's own native roots holds (`<id>.jsonl`), so an account's or an
/// isolated home's store is searched as the recorder watches it. It is
/// followed from its length, as a transcript named with
/// [`prepare_recorder_session_watcher_resuming`] is, when it passes the same
/// checks, declares `session_id`, and no live process owns it (a Claude Code
/// session registry entry or an open descriptor;
/// [`crate::native_session_owner::live_owner`]): the launch is the operator's
/// own resume, and another live agent's transcript is never recorded as this
/// session's. Otherwise the launch records as one that resumes nothing (the
/// transcript stays ignored) and says why: never refused, since the agent's
/// own resume is not this recorder's to stop.
pub fn prepare_recorder_session_watcher_resuming_id(
    agent: &AgentType,
    env: &[(String, String)],
    expected_cwd: &Path,
    session_id: &str,
) -> io::Result<NativeSessionWatchPlan> {
    let mut plan = prepare_recorder_session_watcher_resuming(agent, env, expected_cwd, None)?;
    match resumed_native_source_by_id(agent, &plan.baseline, &plan.expected_cwd, session_id) {
        Ok(source) => {
            info!(
                session_id,
                transcript = %source.path.display(),
                offset = source.start_offset,
                "following the native session the launch resumes in place"
            );
            plan.resumed = Some(source);
        }
        Err(why) => warn!(
            session_id,
            "not following the native session the launch resumes: {why}"
        ),
    }
    Ok(plan)
}

/// The transcript [`prepare_recorder_session_watcher_resuming_id`] follows,
/// or why there is none.
fn resumed_native_source_by_id(
    agent: &AgentType,
    baseline: &NativeSessionWatchBaseline,
    expected_cwd: &Path,
    session_id: &str,
) -> Result<ResumedNativeSource, String> {
    if *agent != AgentType::ClaudeCode {
        return Err(format!(
            "a launch resumes by id only a Claude Code session, not {agent:?}"
        ));
    }
    let name = format!("{session_id}.jsonl");
    let mut candidates = baseline
        .files
        .iter()
        .filter(|path| path.file_name().is_some_and(|file| file == name.as_str()))
        .collect::<Vec<_>>();
    candidates.sort();
    let path = match candidates.as_slice() {
        [path] => *path,
        [] => {
            return Err(format!(
                "no transcript {name} exists in the native homes this launch records"
            ));
        }
        several => {
            return Err(format!(
                "{} transcripts are named {name}, so which one resumes is ambiguous",
                several.len()
            ));
        }
    };
    // `<config dir>/projects/<project>/<id>.jsonl`: the registry the owner
    // check reads is `<config dir>/sessions/`. Checked before the transcript
    // is taken, which opens it: this process's own descriptor would
    // otherwise read as a live owner.
    let store_root = path
        .ancestors()
        .nth(3)
        .ok_or_else(|| format!("{} is not inside a Claude Code store", path.display()))?;
    if let Some(owner) =
        crate::native_session_owner::live_owner(&crate::native_session_owner::NativeSessionProbe {
            store: crate::native_session_owner::NativeSessionStore::ClaudeCode,
            store_root,
            session_id,
            transcript: path,
            // A recent write is no owner here: the launch itself resumes the
            // session, typically right after its previous run ended.
            quiet_period: Duration::ZERO,
            now: SystemTime::now(),
        })
    {
        return Err(format!("a live process owns it: {owner}"));
    }
    let source = resumed_native_source(path, agent, baseline, expected_cwd)
        .map_err(|error| error.to_string())?;
    if source.session_id != session_id {
        return Err(format!(
            "{} declares the session {}, not {session_id}",
            source.path.display(),
            source.session_id
        ));
    }
    Ok(source)
}

/// Whether the recorder can follow a resumed transcript of `agent` from a byte
/// offset ([`crate::session_watchers::WatchStart::Offset`]).
fn agent_follows_resumed_transcripts(agent: &AgentType) -> bool {
    matches!(agent, AgentType::ClaudeCode | AgentType::Codex)
}

/// Check the transcript a launcher named as the resumed session and take its
/// proof ([`prepare_recorder_session_watcher_resuming`] lists the rules).
/// Runs after the ownership leases are held and the baseline is taken, before
/// the child is spawned.
fn resumed_native_source(
    path: &Path,
    agent: &AgentType,
    baseline: &NativeSessionWatchBaseline,
    expected_cwd: &Path,
) -> io::Result<ResumedNativeSource> {
    let refuse = |kind: io::ErrorKind, why: String| {
        io::Error::new(
            kind,
            format!(
                "cannot follow the resumed native session {}: {why}",
                path.display()
            ),
        )
    };
    if !agent_follows_resumed_transcripts(agent) {
        return Err(refuse(
            io::ErrorKind::Unsupported,
            format!(
                "the recorder follows a resumed transcript of Claude Code or Codex, not {agent:?}"
            ),
        ));
    }
    let link_metadata =
        std::fs::symlink_metadata(path).map_err(|error| refuse(error.kind(), error.to_string()))?;
    if !link_metadata.file_type().is_file() {
        return Err(refuse(
            io::ErrorKind::InvalidInput,
            "it is not a regular file (a symlink is never followed)".to_string(),
        ));
    }
    let canonical = path.canonicalize().map_err(|error| refuse(error.kind(), error.to_string()))?;
    // The baseline holds exactly the regular session files of this agent the
    // bounded scan of the launch's own roots found, reached without a symlink.
    if !baseline.files.contains(&canonical) {
        return Err(refuse(
            io::ErrorKind::PermissionDenied,
            "it is not a session file of this agent in the native homes this launch records"
                .to_string(),
        ));
    }
    let metadata = std::fs::symlink_metadata(&canonical)
        .map_err(|error| refuse(error.kind(), error.to_string()))?;
    let identity = native_session_file_identity(&canonical, &metadata);
    if !identity.is_available() || !baseline.holds_object(identity, metadata.created().ok()) {
        return Err(refuse(
            io::ErrorKind::InvalidData,
            "its filesystem identity is not the one the baseline recorded".to_string(),
        ));
    }
    // One name only: an agent writes its transcript as a file of its own, and
    // a hard link would make the same object reachable from somewhere this
    // launch does not record (another workspace's or another home's path).
    if has_other_hard_links(&metadata) {
        return Err(refuse(
            io::ErrorKind::InvalidInput,
            "it has more than one hard link, so it is not a transcript this launch alone names"
                .to_string(),
        ));
    }
    let declared = native_session_file_declared_metadata(&canonical, agent);
    let session_id = declared.session_id.filter(|id| !id.trim().is_empty()).ok_or_else(|| {
        refuse(
            io::ErrorKind::InvalidData,
            "it declares no session ID".to_string(),
        )
    })?;
    if declared.is_subagent || declared.parent_session_id.is_some() {
        return Err(refuse(
            io::ErrorKind::InvalidInput,
            "it is a sub-agent's transcript, not a session the agent resumes".to_string(),
        ));
    }
    if !declared
        .cwd
        .as_deref()
        .is_some_and(|cwd| native_session_cwd_matches(cwd, expected_cwd))
    {
        return Err(refuse(
            io::ErrorKind::InvalidInput,
            format!(
                "it does not declare the launch's workspace {}",
                expected_cwd.display()
            ),
        ));
    }
    let inode_pin = if cfg!(unix) {
        Some(Arc::new(
            open_native_session_inode(&canonical, identity).ok_or_else(|| {
                refuse(
                    io::ErrorKind::InvalidData,
                    "it changed while it was being opened".to_string(),
                )
            })?,
        ))
    } else {
        None
    };
    let start_offset = metadata.len();
    if start_offset > 0 && !ends_at_record_boundary(&canonical, start_offset)? {
        return Err(refuse(
            io::ErrorKind::InvalidData,
            "it does not end at a record boundary, so the next record's offset is unknown"
                .to_string(),
        ));
    }
    Ok(ResumedNativeSource {
        path: canonical,
        session_id,
        identity,
        created: metadata.created().ok(),
        start_offset,
        inode_pin,
    })
}

/// Whether the file has a hard link besides the path it was reached by (Unix;
/// elsewhere the link count is not read, and the identity checks stand).
fn has_other_hard_links(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        metadata.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Whether the byte before `len` in `path` is a newline: a JSONL transcript of
/// that length ends with a complete record, and `len` starts the next one.
fn ends_at_record_boundary(path: &Path, len: u64) -> io::Result<bool> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] == b'\n')
}

/// Revalidate the resumed transcript before forwarding one of its events: the
/// same file (identity), never shorter than where the follow started (an
/// append-only transcript only grows), still declaring the pinned session and
/// the launch's workspace. The launch time boundary does not apply: the
/// session predates the launch by construction.
fn resumed_native_source_still_matches(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    expected_session_id: &str,
    expected_identity: NativeSessionFileIdentity,
    start_offset: u64,
) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file()
        || !expected_identity.is_available()
        || native_session_file_identity(path, &metadata) != expected_identity
        || has_other_hard_links(&metadata)
        || metadata.len() < start_offset
    {
        return false;
    }
    let declared = native_session_file_declared_metadata(path, agent);
    declared.session_id.as_deref() == Some(expected_session_id)
        && declared.parent_session_id.is_none()
        && declared
            .cwd
            .as_deref()
            .is_some_and(|cwd| native_session_cwd_matches(cwd, expected_cwd))
}

/// A launch that continues one of the agent's earlier sessions, as its
/// arguments say ([`launch_resume`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchResume {
    /// The session the arguments name by its id (`codex resume <uuid>`,
    /// `opencode --session <id>`).
    Named(String),
    /// The most recently updated session of the launch's workspace among
    /// those the agent considers (`codex resume --last`, `opencode
    /// --continue`), which the recorder names before spawn
    /// ([`NativeSessionWatchPlan::continuing_launch`]).
    MostRecent(MostRecentSessions),
}

/// Which sessions a launch that continues "the most recent session" picks
/// from, as the agent itself picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MostRecentSessions {
    /// `codex resume --last`: the interactive sources `cli` and `vscode`
    /// only (`resume_source_kinds(false)` in
    /// `third-party/codex/codex-rs/tui/src/lib.rs`, which the app server's
    /// `compute_source_filters` turns into exactly those two sources).
    CodexInteractive,
    /// `codex resume --last --include-non-interactive`: also `exec` and
    /// `mcp` (`resume_source_kinds(true)`).
    CodexInteractiveAndNonInteractive,
    /// `codex exec resume --last`: every source, sub-agent threads included
    /// (`all_thread_source_kinds` in `third-party/codex/codex-rs/exec/src/
    /// lib.rs`).
    CodexAnySource,
    /// `opencode --continue`: the most recently updated session that has no
    /// parent (OpenCode 1.14.31's TUI sorts its sessions by `time.updated`
    /// and takes the first without a `parentID`; `opencode run --continue`
    /// takes the first without one of its session list).
    OpenCodeTopLevel,
}

/// The session a launch of `agent` continues, read from its arguments
/// (`args`, after the agent program):
///
/// - Codex: `resume <SESSION_ID>` and `exec resume <SESSION_ID>`, and
///   `--last` for the most recent session (`ResumeCommand` in
///   `third-party/codex/codex-rs/cli/src/main.rs`, `ResumeArgs` in
///   `.../exec/src/cli.rs`: "Session id (UUID) or session name. UUIDs take
///   precedence"). Only a UUID is taken as the id: a session name is not
///   what the rollout records. Without an id or `--last` the TUI opens its
///   picker, and with `--all` `--last` is not limited to the working
///   directory: neither names a session the recorder can tell. A resume
///   appends to the session's existing rollout
///   (`RolloutRecorderParams::Resume` opens it with
///   `open_rollout_for_append`, `third-party/codex/codex-rs/rollout/src/
///   recorder.rs`), writing no new `session_meta`.
/// - OpenCode: `--session` / `-s <id>` / `--session=<id>` ("session id to
///   continue") and `--continue` / `-c` ("continue the last session"),
///   OpenCode 1.14.31's CLI. With `--fork` the launch continues into a new
///   session, which ordinary discovery finds; with both `--continue` and
///   `--session` the TUI and `opencode run` disagree on which wins. Neither
///   is a continuation here.
///
/// `None` for any other launch or agent. Both the recorder's watcher and
/// the lineage's launch report (`ah_tui::lineage::launch_named_session`)
/// read a launch through this one function, so they agree on the session.
pub fn launch_resume(agent: &AgentType, args: &[String]) -> Option<LaunchResume> {
    match agent {
        AgentType::Codex => {
            let (at, exec) = match (
                args.first().map(String::as_str),
                args.get(1).map(String::as_str),
            ) {
                (Some("resume"), _) => (1, false),
                (Some("exec"), Some("resume")) => (2, true),
                _ => return None,
            };
            let rest = &args[at..];
            let flag = |name: &str| rest.iter().any(|arg| arg == name);
            if flag("--last") {
                if flag("--all") {
                    return None;
                }
                return Some(LaunchResume::MostRecent(if exec {
                    MostRecentSessions::CodexAnySource
                } else if flag("--include-non-interactive") {
                    MostRecentSessions::CodexInteractiveAndNonInteractive
                } else {
                    MostRecentSessions::CodexInteractive
                }));
            }
            let named = rest.iter().find(|arg| !arg.starts_with('-'))?;
            uuid::Uuid::parse_str(named).ok()?;
            Some(LaunchResume::Named(named.clone()))
        }
        AgentType::OpenCode => {
            if args.iter().any(|arg| arg == "--fork") {
                return None;
            }
            // `Some(None)`: a `--session` without a usable id.
            let mut session: Option<Option<String>> = None;
            let mut continues = false;
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                if let Some(id) = arg.strip_prefix("--session=") {
                    session = Some(Some(id.to_owned()));
                } else if arg == "--session" || arg == "-s" {
                    session = Some(args.next().filter(|id| !id.starts_with('-')).cloned());
                } else if arg == "--continue" || arg == "-c" {
                    continues = true;
                }
            }
            match (session, continues) {
                (Some(_), true) => None,
                (Some(id), false) => id.filter(|id| !id.trim().is_empty()).map(LaunchResume::Named),
                (None, true) => Some(LaunchResume::MostRecent(
                    MostRecentSessions::OpenCodeTopLevel,
                )),
                (None, false) => None,
            }
        }
        _ => None,
    }
}

/// A launch that forks a native session into a new one whose id its own
/// arguments name ([`launch_fork`]), so the recorder knows the new session's
/// transcript before the child starts
/// ([`NativeSessionWatchPlan::forking_launch`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchFork {
    /// The id the fork runs under (F), in its canonical lowercase hyphenated
    /// spelling. Claude Code writes the fork's transcript as `F.jsonl`.
    pub session_id: String,
    /// The session the fork copies (S), when the arguments name it by id.
    /// The fork's transcript opens with S's history, whose records may
    /// declare S rather than F.
    pub origin_session_id: Option<String>,
}

/// The fork a launch of `agent` makes under an id it names, read from its own
/// arguments (`args`, Claude Code's: the words after `ah claude … --`): a
/// resume or continue with `--fork-session` and `--session-id F`
/// ([`crate::passthrough_args::claude_fork_session_id`]), the session it
/// forks being the one its `--resume` names
/// ([`crate::passthrough_args::claude_continued_session_id`]). `None` for any
/// other launch, and for every agent but Claude Code, the one agent whose
/// fork is started under an id the launch picks.
pub fn launch_fork(agent: &AgentType, args: &[String]) -> Option<LaunchFork> {
    if *agent != AgentType::ClaudeCode {
        return None;
    }
    Some(LaunchFork {
        session_id: crate::passthrough_args::claude_fork_session_id(args)?,
        origin_session_id: crate::passthrough_args::claude_continued_session_id(args),
    })
}

/// The session a launch that continues "the most recent session" continues,
/// as the agent picks it before it starts, among the sessions the pre-spawn
/// baseline holds: the most recently updated one of the launch's workspace
/// whose kind `sessions` admits (Codex: by its rollout's modification time,
/// the thread's `updated_at`; OpenCode: by its `time.updated`, top-level
/// sessions only).
///
/// `None` when there is none, when two tie (which one the agent takes is
/// then unknown), or when the agent's pick is not a top-level session (a
/// Codex sub-agent or forked thread, which `codex exec resume --last` may
/// pick): the recorder follows only a session's own conversation, and
/// naming another one in its place would follow the wrong session.
fn most_recent_baseline_session(
    agent: &AgentType,
    baseline: &NativeSessionWatchBaseline,
    expected_cwd: &Path,
    sessions: MostRecentSessions,
) -> Option<String> {
    // (updated, session id, whether the recorder follows it)
    let mut candidates: Vec<(SystemTime, String, bool)> = Vec::new();
    for path in &baseline.files {
        match agent {
            AgentType::OpenCode if is_opencode_sqlite_store(path, agent) => {
                candidates.extend(
                    opencode_rows_by_update(path, expected_cwd)
                        .into_iter()
                        .map(|(updated, id)| (updated, id, true)),
                );
            }
            AgentType::OpenCode => {
                let Some(session) = opencode_json_session(path) else {
                    continue;
                };
                let Some(updated) = session.updated else {
                    continue;
                };
                if session.parent_id.is_none()
                    && native_session_cwd_matches(&session.cwd, expected_cwd)
                {
                    candidates.push((updated, session.id, true));
                }
            }
            AgentType::Codex => {
                let declared = native_session_file_declared_metadata(path, agent);
                let Some(session_id) = declared.session_id.filter(|id| !id.trim().is_empty())
                else {
                    continue;
                };
                let Ok(modified) = std::fs::metadata(path).and_then(|metadata| metadata.modified())
                else {
                    continue;
                };
                if !declared
                    .cwd
                    .as_deref()
                    .is_some_and(|cwd| native_session_cwd_matches(cwd, expected_cwd))
                    || !codex_rollout_source(path).is_some_and(|source| source.admitted(sessions))
                {
                    continue;
                }
                let top_level = !declared.is_subagent && declared.parent_session_id.is_none();
                candidates.push((modified, session_id, top_level));
            }
            _ => {}
        }
    }
    candidates.sort();
    let (latest, session_id, top_level) = candidates.pop()?;
    match candidates.last() {
        Some((runner_up, _, _)) if *runner_up == latest => None,
        _ => top_level.then_some(session_id),
    }
}

/// The `source` a Codex rollout's `session_meta` declares
/// (`SessionSource`, `third-party/codex/codex-rs/protocol/src/protocol.rs`,
/// serialized lowercase; a rollout without one is `vscode`, its default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexSessionSource {
    Cli,
    VsCode,
    Exec,
    Mcp,
    /// `custom`, `internal`, `subagent` or one Codex does not know.
    Other,
}

impl CodexSessionSource {
    /// Whether `codex resume --last` in the form `sessions` lists it.
    fn admitted(self, sessions: MostRecentSessions) -> bool {
        match sessions {
            MostRecentSessions::CodexInteractive => matches!(self, Self::Cli | Self::VsCode),
            MostRecentSessions::CodexInteractiveAndNonInteractive => {
                matches!(self, Self::Cli | Self::VsCode | Self::Exec | Self::Mcp)
            }
            MostRecentSessions::CodexAnySource => true,
            MostRecentSessions::OpenCodeTopLevel => false,
        }
    }
}

/// The source a Codex rollout's first record (its `session_meta`) declares;
/// `None` when that record cannot be read.
fn codex_rollout_source(path: &Path) -> Option<CodexSessionSource> {
    let record = read_first_stable_native_jsonl_record(path)?;
    let payload = &record["payload"];
    // Older rollouts nest the meta (`payload.meta`), as the Codex watcher's
    // fixtures do.
    let source = payload
        .get("source")
        .or_else(|| payload.get("meta").and_then(|meta| meta.get("source")));
    Some(match source {
        None | Some(serde_json::Value::Null) => CodexSessionSource::VsCode,
        Some(source) => match source.as_str() {
            Some("cli") => CodexSessionSource::Cli,
            Some("vscode") => CodexSessionSource::VsCode,
            Some("exec") => CodexSessionSource::Exec,
            Some("mcp") => CodexSessionSource::Mcp,
            _ => CodexSessionSource::Other,
        },
    })
}

/// The top-level sessions of the OpenCode store `path` that declare
/// `expected_cwd`, with their `time_updated`.
fn opencode_rows_by_update(path: &Path, expected_cwd: &Path) -> Vec<(SystemTime, String)> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    let Ok(conn) = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().polling(),
    ) else {
        return Vec::new();
    };
    let has_column = |column: &str| {
        conn.prepare("SELECT 1 FROM pragma_table_info('session') WHERE name = ?1")
            .and_then(|mut statement| statement.exists([column]))
            .unwrap_or(false)
    };
    if !has_column("directory") {
        return Vec::new();
    }
    let parent = if has_column("parent_id") {
        "parent_id"
    } else {
        "NULL"
    };
    let Ok(mut statement) = conn.prepare(&format!(
        "SELECT id, directory, time_updated FROM session WHERE {parent} IS NULL"
    )) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .take(NATIVE_SESSION_SHARED_STORE_ROW_LIMIT)
        .filter(|(_, cwd, _)| {
            cwd.as_deref()
                .is_some_and(|cwd| native_session_cwd_matches(Path::new(cwd), expected_cwd))
        })
        .filter_map(|(id, _, updated)| {
            let updated = SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_millis(u64::try_from(updated?).ok()?))?;
            Some((updated, id))
        })
        .collect()
}

/// The session a continuing launch follows, once the agent has written to
/// it after the launch started ([`resumed_session_of_launch`]).
#[derive(Debug)]
enum ResumedSession {
    /// A Codex rollout, followed from its pre-launch length.
    Rollout {
        path: PathBuf,
        session_id: String,
        identity: NativeSessionFileIdentity,
        created: Option<SystemTime>,
        start_offset: u64,
        inode_pin: Option<Arc<File>>,
    },
    /// An OpenCode session (its JSON session file, or the shared database
    /// that holds its row), followed from the launch's start
    /// (`OpenCodeSessionWatcher::with_history_before`).
    OpenCode {
        path: PathBuf,
        session_id: String,
        identity: NativeSessionFileIdentity,
    },
}

impl ResumedSession {
    /// The session's file (or shared store) and its id.
    fn path_and_id(&self) -> (&Path, &str) {
        match self {
            Self::Rollout {
                path, session_id, ..
            }
            | Self::OpenCode {
                path, session_id, ..
            } => (path, session_id),
        }
    }
}

/// What [`resumed_session_of_launch`] found.
#[derive(Debug)]
enum ResumedFind {
    /// No pre-launch session was written to since the launch started.
    None,
    /// More than one was: which one the launch continues is unknown.
    Ambiguous(Vec<String>),
    One(ResumedSession),
}

/// The pre-launch session a continuing launch ([`LaunchResume`]) writes to:
/// among the files the pre-spawn baseline holds (and the rows a shared store
/// held before launch), the top-level session `continued_session_id` (the
/// one the recorder named before spawn,
/// [`NativeSessionWatchPlan::continuing_launch`]) that declares the
/// launch's workspace and that the agent has written to since the launch
/// started. The naming says which session is continued; the store
/// corroborates it, by the session's own id and workspace and by the
/// agent's write after launch. Any other pre-launch session, however
/// recently written, stays ineligible. Whether this recording may follow it
/// at all is rule 3's (the session map, or a first recording alone on its
/// tuple), decided by the caller.
fn resumed_session_of_launch(
    agent: &AgentType,
    baseline: &NativeSessionWatchBaseline,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
    continued_session_id: &str,
    found: &[PathBuf],
) -> ResumedFind {
    let wanted = |id: &str| id == continued_session_id;
    let mut sessions = Vec::new();
    for path in found {
        if !baseline.files.contains(path) {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if !metadata.file_type().is_file() {
            continue;
        }
        let identity = native_session_file_identity(path, &metadata);
        if !identity.is_available() {
            continue;
        }
        match agent {
            AgentType::Codex => {
                let Some(&before) = baseline.lengths.get(path) else {
                    continue;
                };
                if metadata.len() <= before
                    || !baseline.holds_object(identity, metadata.created().ok())
                    || has_other_hard_links(&metadata)
                {
                    continue;
                }
                let declared = native_session_file_declared_metadata(path, agent);
                let Some(session_id) = declared.session_id.filter(|id| !id.trim().is_empty())
                else {
                    continue;
                };
                if declared.is_subagent
                    || declared.parent_session_id.is_some()
                    || !wanted(&session_id)
                    || !declared
                        .cwd
                        .as_deref()
                        .is_some_and(|cwd| native_session_cwd_matches(cwd, expected_cwd))
                {
                    continue;
                }
                let inode_pin = if cfg!(unix) {
                    match open_native_session_inode(path, identity) {
                        Some(file) => Some(Arc::new(file)),
                        None => continue,
                    }
                } else {
                    None
                };
                sessions.push(ResumedSession::Rollout {
                    path: path.clone(),
                    session_id,
                    identity,
                    created: metadata.created().ok(),
                    start_offset: before,
                    inode_pin,
                });
            }
            AgentType::OpenCode if is_opencode_sqlite_store(path, agent) => {
                let Some(store) = baseline.shared_stores.get(path) else {
                    continue;
                };
                let Some(before_ids) = store.session_ids.as_ref() else {
                    continue;
                };
                if store.identity != identity {
                    continue;
                }
                for session_id in opencode_rows_written_since(path, expected_cwd, launch_started_at)
                {
                    if before_ids.contains(&session_id) && wanted(&session_id) {
                        sessions.push(ResumedSession::OpenCode {
                            path: path.clone(),
                            session_id,
                            identity,
                        });
                    }
                }
            }
            AgentType::OpenCode => {
                if !baseline.holds_object(identity, metadata.created().ok()) {
                    continue;
                }
                let Some(session) = opencode_json_session(path) else {
                    continue;
                };
                if session.parent_id.is_some()
                    || !wanted(&session.id)
                    || !native_session_cwd_matches(&session.cwd, expected_cwd)
                    || !opencode_json_session_written_since(path, &session.id, launch_started_at)
                {
                    continue;
                }
                sessions.push(ResumedSession::OpenCode {
                    path: path.clone(),
                    session_id: session.id,
                    identity,
                });
            }
            _ => {}
        }
    }
    match sessions.len() {
        0 => ResumedFind::None,
        1 => ResumedFind::One(sessions.remove(0)),
        _ => ResumedFind::Ambiguous(
            sessions
                .iter()
                .map(|session| match session {
                    ResumedSession::Rollout { session_id, .. }
                    | ResumedSession::OpenCode { session_id, .. } => session_id.clone(),
                })
                .collect(),
        ),
    }
}

/// An OpenCode 1.1.x session file's identity: `id`, `directory`,
/// `parentID` (a sub-agent's session), and `time.updated` (Unix ms), by
/// which `opencode --continue` picks the most recent session.
struct OpenCodeJsonSession {
    id: String,
    cwd: PathBuf,
    parent_id: Option<String>,
    updated: Option<SystemTime>,
}

fn opencode_json_session(path: &Path) -> Option<OpenCodeJsonSession> {
    let bytes = read_stable_bounded_native_file(path)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let id = value.get("id")?.as_str()?.trim().to_owned();
    let cwd = value.get("directory")?.as_str()?.trim().to_owned();
    (!id.is_empty() && !cwd.is_empty()).then(|| OpenCodeJsonSession {
        id,
        cwd: PathBuf::from(cwd),
        parent_id: value.get("parentID").and_then(serde_json::Value::as_str).map(str::to_owned),
        updated: value["time"]["updated"]
            .as_u64()
            .and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))),
    })
}

/// Whether OpenCode wrote to the JSON-stored session `session_id` (session
/// file `path`, `storage/session/<projectID>/<id>.json`) since `since`: the
/// session file rewritten (OpenCode updates its `time.updated`), or a message
/// file of it (`storage/message/<id>/msg_*.json`) written.
fn opencode_json_session_written_since(path: &Path, session_id: &str, since: SystemTime) -> bool {
    let written_since = |path: &Path| {
        std::fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified >= since)
    };
    if written_since(path) {
        return true;
    }
    let Some(storage) = path.parent().and_then(Path::parent).and_then(Path::parent) else {
        return false;
    };
    std::fs::read_dir(storage.join("message").join(session_id)).is_ok_and(|entries| {
        entries
            .flatten()
            .take(NATIVE_SESSION_SCAN_ENTRY_LIMIT)
            .any(|entry| written_since(&entry.path()))
    })
}

/// The top-level sessions of the OpenCode store `path` that declare
/// `expected_cwd` and that OpenCode wrote to since `since`: the row's
/// `time_updated`, or a `message` row created since (OpenCode 1.14.31's
/// `session` and `message` tables).
fn opencode_rows_written_since(path: &Path, expected_cwd: &Path, since: SystemTime) -> Vec<String> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    let Some(since_ms) = since
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
    else {
        return Vec::new();
    };
    let Ok(conn) = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().polling(),
    ) else {
        return Vec::new();
    };
    let has_column = |column: &str| {
        conn.prepare("SELECT 1 FROM pragma_table_info('session') WHERE name = ?1")
            .and_then(|mut statement| statement.exists([column]))
            .unwrap_or(false)
    };
    if !has_column("directory") {
        return Vec::new();
    }
    let parent = if has_column("parent_id") {
        "parent_id"
    } else {
        "NULL"
    };
    let query = format!(
        "SELECT id, directory FROM session \
         WHERE {parent} IS NULL AND (time_updated >= ?1 OR EXISTS \
         (SELECT 1 FROM message WHERE message.session_id = session.id \
          AND message.time_created >= ?1))"
    );
    let Ok(mut statement) = conn.prepare(&query) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([since_ms], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .take(NATIVE_SESSION_SHARED_STORE_ROW_LIMIT)
        .filter(|(_, cwd)| {
            cwd.as_deref()
                .is_some_and(|cwd| native_session_cwd_matches(Path::new(cwd), expected_cwd))
        })
        .map(|(id, _)| id)
        .collect()
}

/// Revalidate an OpenCode session a launch continues before forwarding one
/// of its events: the same store (identity), still holding the session as a
/// top-level session of the launch's workspace.
fn resumed_store_still_matches(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    expected_session_id: &str,
    expected_identity: NativeSessionFileIdentity,
) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file()
        || !expected_identity.is_available()
        || native_session_file_identity(path, &metadata) != expected_identity
    {
        return false;
    }
    if is_opencode_sqlite_store(path, agent) {
        return opencode_rows_written_since(path, expected_cwd, SystemTime::UNIX_EPOCH)
            .iter()
            .any(|id| id == expected_session_id);
    }
    opencode_json_session(path).is_some_and(|session| {
        session.id == expected_session_id
            && session.parent_id.is_none()
            && native_session_cwd_matches(&session.cwd, expected_cwd)
    })
}

/// The `SessionHeader` of a Codex rollout's first record (its
/// `session_meta`), as the Codex watcher parses it: a rollout followed from
/// its pre-launch length never reaches it, and it is what names the
/// session (`payload.id`).
fn codex_rollout_header(path: &Path) -> Option<SessionFileEvent> {
    let (file, _) = open_native_regular_file(path)?;
    let mut limited =
        std::io::BufReader::new(file).take(NATIVE_SESSION_METADATA_BYTE_LIMIT.saturating_add(1));
    let mut line = Vec::new();
    limited.read_until(b'\n', &mut line).ok()?;
    if line.last() != Some(&b'\n') {
        return None;
    }
    let mut parser = crate::session_watchers::codex::CodexSessionEventParser::new(0);
    parser
        .parse_new_content(&line)
        .into_iter()
        .flat_map(|events| events.unwrap_or_default())
        .chain(parser.release_held_header())
        .find(|event| {
            matches!(
                event.entry_type,
                crate::session_watchers::SessionEntryType::SessionHeader { .. }
            )
        })
}

/// Workspace and start metadata declared by a native agent session file.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct NativeSessionFileMetadata {
    /// Stable native session identifier declared by the session header.
    pub session_id: Option<String>,
    /// Workspace declared by the native session.
    pub cwd: Option<PathBuf>,
    /// Native session creation time.
    pub session_started_at: Option<SystemTime>,
    /// Parent native session for a delegated sub-agent transcript.
    pub parent_session_id: Option<String>,
    /// Whether the native record declares this transcript as a sub-agent.
    pub is_subagent: bool,
}

fn timestamp_from_unix_number(value: &serde_json::Value) -> Option<SystemTime> {
    let number = value.as_f64()?;
    if !number.is_finite() || number.is_sign_negative() {
        return None;
    }
    // Contemporary Unix milliseconds are greater than 10^11; values below
    // that are seconds (Goose uses fractional Unix seconds).
    let seconds = if number >= 100_000_000_000.0 {
        number / 1_000.0
    } else {
        number
    };
    let duration = Duration::try_from_secs_f64(seconds).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(duration)
}

fn timestamp_from_json_value(value: &serde_json::Value) -> Option<SystemTime> {
    if let Some(text) = value.as_str() {
        let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
        let millis = parsed.timestamp_millis();
        let millis = u64::try_from(millis).ok()?;
        return SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis));
    }
    timestamp_from_unix_number(value)
}

fn json_path<'a>(value: &'a serde_json::Value, path: &[&str]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(value, |current, key| current.get(*key))
}

fn declared_json_cwd(value: &serde_json::Value) -> Option<PathBuf> {
    [
        &["payload", "meta", "cwd"][..],
        &["payload", "cwd"][..],
        &["cwd"][..],
        &["working_dir"][..],
        &["directory"][..],
        &["metadata", "cwd"][..],
    ]
    .into_iter()
    .find_map(|path| json_path(value, path).and_then(serde_json::Value::as_str))
    .filter(|cwd| !cwd.trim().is_empty())
    .map(PathBuf::from)
}

fn declared_json_timestamp(value: &serde_json::Value) -> Option<SystemTime> {
    [
        &["payload", "meta", "timestamp"][..],
        &["payload", "timestamp"][..],
        &["timestamp"][..],
        &["created"][..],
        &["created_at"][..],
        &["time", "created"][..],
    ]
    .into_iter()
    .find_map(|path| json_path(value, path).and_then(timestamp_from_json_value))
}

fn declared_json_session_id(value: &serde_json::Value, agent: &AgentType) -> Option<String> {
    let paths: &[&[&str]] = match agent {
        AgentType::Codex => {
            if value.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
                return None;
            }
            &[&["payload", "meta", "id"], &["payload", "id"]]
        }
        AgentType::ClaudeCode => &[&["sessionId"], &["session_id"]],
        AgentType::Goose => &[&["session_id"], &["sessionId"]],
        _ => return None,
    };
    paths
        .iter()
        .find_map(|path| json_path(value, path).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
        .map(str::to_owned)
}

fn declared_json_lineage(value: &serde_json::Value, agent: &AgentType) -> (bool, Option<String>) {
    match agent {
        AgentType::ClaudeCode => (
            value.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(true),
            None,
        ),
        AgentType::Codex => {
            let source = json_path(value, &["payload", "meta", "source"])
                .or_else(|| json_path(value, &["payload", "source"]));
            let is_subagent = source.and_then(|source| source.get("subagent")).is_some();
            let parent_session_id = source
                .and_then(|source| {
                    json_path(source, &["subagent", "thread_spawn", "parent_thread_id"])
                })
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|session_id| !session_id.is_empty())
                .map(str::to_owned);
            (is_subagent, parent_session_id)
        }
        _ => (false, None),
    }
}

fn declared_jsonl_metadata(path: &Path, agent: &AgentType) -> NativeSessionFileMetadata {
    const METADATA_SCAN_LINE_LIMIT: usize = 32;

    let Ok(file) = File::open(path) else {
        return NativeSessionFileMetadata::default();
    };
    for line in std::io::BufReader::new(file)
        .take(NATIVE_SESSION_METADATA_BYTE_LIMIT)
        .lines()
        .take(METADATA_SCAN_LINE_LIMIT)
        .map_while(Result::ok)
    {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        // Ownership fields must come from one complete native record. Combining
        // a cwd from a partial old line with a fresh timestamp or session ID
        // appended later would turn a malformed pre-existing file into proof.
        let (is_subagent, parent_session_id) = declared_json_lineage(&value, agent);
        let metadata = NativeSessionFileMetadata {
            session_id: declared_json_session_id(&value, agent),
            cwd: declared_json_cwd(&value),
            session_started_at: declared_json_timestamp(&value),
            parent_session_id,
            is_subagent,
        };
        if metadata.session_id.is_some()
            && metadata.cwd.is_some()
            && metadata.session_started_at.is_some()
        {
            return metadata;
        }
    }
    NativeSessionFileMetadata::default()
}

fn read_first_stable_native_jsonl_record(path: &Path) -> Option<serde_json::Value> {
    let (file, identity) = open_native_regular_file(path)?;
    let mut limited =
        std::io::BufReader::new(file).take(NATIVE_SESSION_METADATA_BYTE_LIMIT.saturating_add(1));
    let mut line = Vec::new();
    limited.read_until(b'\n', &mut line).ok()?;
    if line.is_empty()
        || line.len() as u64 > NATIVE_SESSION_METADATA_BYTE_LIMIT
        || line.last() != Some(&b'\n')
    {
        return None;
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }

    let after = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&after)
        || native_session_file_identity(path, &after) != identity
    {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

fn single_line_utf8(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n')).unwrap_or(text);
    (!text.is_empty() && !text.contains(['\r', '\n', '\0'])).then_some(text)
}

/// Match a path against its canonical spelling without rejecting Windows'
/// extended-length prefix. Node writes ordinary drive/UNC paths to Gemini's
/// marker, while `std::fs::canonicalize` returns the equivalent `\\?\` form.
fn native_path_is_canonical(path: &Path) -> bool {
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    if canonical == path {
        return true;
    }

    #[cfg(windows)]
    {
        let Some(canonical) = canonical.to_str() else {
            return false;
        };
        let ordinary = canonical
            .strip_prefix(r"\\?\UNC\")
            .map(|path| PathBuf::from(format!(r"\\{path}")))
            .or_else(|| canonical.strip_prefix(r"\\?\").map(PathBuf::from));
        // Tail expression, not `return`: on Windows the `cfg(not(windows))`
        // arm below is compiled out, so this block IS the function's tail.
        ordinary.as_deref() == Some(path)
    }

    #[cfg(not(windows))]
    false
}

/// Derive the per-workspace directory name used by Qwen Code 0.19.9.
///
/// Qwen replaces every non-ASCII-alphanumeric character in the absolute cwd
/// with `-`; JavaScript's full Unicode lower-casing runs first on Windows.
fn qwen_project_slug_text(cwd: &str, windows: bool) -> String {
    let cwd = if windows {
        cwd.to_lowercase()
    } else {
        cwd.to_owned()
    };
    cwd.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn qwen_project_slug(cwd: &Path) -> Option<String> {
    cwd.to_str().map(|cwd| qwen_project_slug_text(cwd, cfg!(windows)))
}

/// Read Qwen's first user record as an immutable ownership declaration.
///
/// The launch-created transcript path and first complete JSONL record repeat
/// the session UUID, while the record's cwd independently determines the
/// project directory. Requiring all of those fields prevents a fresh but
/// unrelated JSONL under a shared Qwen home from being attributed to this
/// recorder launch.
fn declared_qwen_metadata(path: &Path) -> NativeSessionFileMetadata {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return NativeSessionFileMetadata::default();
    };
    let Some(session_id) = file_name.strip_suffix(".jsonl") else {
        return NativeSessionFileMetadata::default();
    };
    let Ok(parsed_session_id) = uuid::Uuid::parse_str(session_id) else {
        return NativeSessionFileMetadata::default();
    };
    if parsed_session_id.to_string() != session_id {
        return NativeSessionFileMetadata::default();
    }

    let Some(chats_dir) = path.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(project_dir) = chats_dir.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(projects_dir) = project_dir.parent() else {
        return NativeSessionFileMetadata::default();
    };
    if chats_dir.file_name().and_then(|name| name.to_str()) != Some("chats")
        || projects_dir.file_name().and_then(|name| name.to_str()) != Some("projects")
        || !native_path_is_canonical(chats_dir)
        || !native_path_is_canonical(project_dir)
        || !native_path_is_canonical(projects_dir)
    {
        return NativeSessionFileMetadata::default();
    }

    let Some(record) = read_first_stable_native_jsonl_record(path) else {
        return NativeSessionFileMetadata::default();
    };
    let Some(cwd) = record
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .filter(|cwd| !cwd.trim().is_empty())
        .map(PathBuf::from)
    else {
        return NativeSessionFileMetadata::default();
    };
    let valid_record = record.get("type").and_then(serde_json::Value::as_str) == Some("user")
        && record.get("parentUuid").is_some_and(serde_json::Value::is_null)
        && record.get("sessionId").and_then(serde_json::Value::as_str) == Some(session_id)
        && record
            .get("uuid")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .is_some()
        && record
            .get("version")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|version| !version.trim().is_empty())
        && json_path(&record, &["message", "role"]).and_then(serde_json::Value::as_str)
            == Some("user")
        && json_path(&record, &["message", "parts"])
            .and_then(serde_json::Value::as_array)
            .is_some_and(|parts| !parts.is_empty())
        && project_dir.file_name().and_then(|name| name.to_str())
            == qwen_project_slug(&cwd).as_deref();
    if !valid_record {
        return NativeSessionFileMetadata::default();
    }

    NativeSessionFileMetadata {
        session_id: Some(session_id.to_owned()),
        cwd: Some(cwd),
        session_started_at: declared_json_timestamp(&record),
        parent_session_id: None,
        is_subagent: false,
    }
}

/// Read Gemini's immutable ownership chain for one current auto-session.
///
/// The transcript header intentionally has no cwd. Gemini binds it to a
/// workspace through both the project registry and the per-project marker;
/// requiring those independent vendor-owned records plus `projectHash` avoids
/// attributing an arbitrary new JSONL below a shared HOME to this launch.
fn declared_gemini_metadata(path: &Path) -> NativeSessionFileMetadata {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return NativeSessionFileMetadata::default();
    };
    let Some(stem) =
        file_name.strip_prefix("session-").and_then(|name| name.strip_suffix(".jsonl"))
    else {
        return NativeSessionFileMetadata::default();
    };
    let Some((filename_timestamp, id_prefix)) = stem.rsplit_once('-') else {
        return NativeSessionFileMetadata::default();
    };
    if id_prefix.len() != 8
        || !id_prefix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || chrono::NaiveDateTime::parse_from_str(filename_timestamp, "%Y-%m-%dT%H-%M").is_err()
    {
        return NativeSessionFileMetadata::default();
    }

    let Some(chats_dir) = path.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(project_dir) = chats_dir.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(tmp_dir) = project_dir.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(gemini_dir) = tmp_dir.parent() else {
        return NativeSessionFileMetadata::default();
    };
    let Some(project_slug) = project_dir.file_name().and_then(|name| name.to_str()) else {
        return NativeSessionFileMetadata::default();
    };
    if project_slug.is_empty()
        || chats_dir.file_name().and_then(|name| name.to_str()) != Some("chats")
        || tmp_dir.file_name().and_then(|name| name.to_str()) != Some("tmp")
        || !native_path_is_canonical(chats_dir)
        || !native_path_is_canonical(project_dir)
        || !native_path_is_canonical(tmp_dir)
    {
        return NativeSessionFileMetadata::default();
    }

    let Some(marker_bytes) = read_stable_bounded_native_file(&project_dir.join(".project_root"))
    else {
        return NativeSessionFileMetadata::default();
    };
    let Some(project_root) = single_line_utf8(&marker_bytes) else {
        return NativeSessionFileMetadata::default();
    };
    let marker_project_root = PathBuf::from(project_root);
    if !marker_project_root.is_absolute() {
        return NativeSessionFileMetadata::default();
    }
    let Some(project_root_text) = marker_project_root.to_str() else {
        return NativeSessionFileMetadata::default();
    };
    // The marker is written by `ProjectRegistry.normalizePath()`, which
    // CASE-FOLDS on Windows (see `crate::gemini::gemini_project_key`). Requiring
    // the raw marker to be byte-identical to the canonical path therefore
    // rejects every Windows transcript: `\\?\`-stripped canonicalization returns
    // the real, mixed-case spelling. Prove ownership the way Gemini itself
    // establishes it instead — resolve the marker and require it to normalize
    // back to exactly this marker text. Off Windows `normalizePath` is the
    // identity so this stays the previous "fully-resolved absolute path"
    // requirement.
    let Ok(project_root) = dunce::canonicalize(&marker_project_root) else {
        return NativeSessionFileMetadata::default();
    };
    if crate::gemini::gemini_project_key(&project_root) != project_root_text {
        return NativeSessionFileMetadata::default();
    }
    // Gemini hashes the UN-normalized project root (`Storage.getFilePathHash`
    // over `Storage.getProjectRoot()`), so the transcript's `projectHash` is
    // taken over the REAL-cased path even where the registry key is folded.
    let Some(real_project_root_text) = project_root.to_str() else {
        return NativeSessionFileMetadata::default();
    };

    let Some(registry_bytes) = read_stable_bounded_native_file(&gemini_dir.join("projects.json"))
    else {
        return NativeSessionFileMetadata::default();
    };
    let Ok(registry) = serde_json::from_slice::<serde_json::Value>(&registry_bytes) else {
        return NativeSessionFileMetadata::default();
    };
    let Some(projects) = registry.get("projects").and_then(serde_json::Value::as_object) else {
        return NativeSessionFileMetadata::default();
    };
    if projects.get(project_root_text).and_then(serde_json::Value::as_str) != Some(project_slug)
        || projects.values().filter(|value| value.as_str() == Some(project_slug)).count() != 1
    {
        return NativeSessionFileMetadata::default();
    }

    let Some(header) = read_first_stable_native_jsonl_record(path) else {
        return NativeSessionFileMetadata::default();
    };
    if header.get("type").is_some()
        || header.get("kind").and_then(serde_json::Value::as_str) != Some("main")
    {
        return NativeSessionFileMetadata::default();
    }
    let Some(session_id) = header.get("sessionId").and_then(serde_json::Value::as_str) else {
        return NativeSessionFileMetadata::default();
    };
    let Ok(session_uuid) = uuid::Uuid::parse_str(session_id) else {
        return NativeSessionFileMetadata::default();
    };
    if session_uuid.get_version() != Some(uuid::Version::Random)
        || !session_uuid.to_string().starts_with(id_prefix)
    {
        return NativeSessionFileMetadata::default();
    }

    let expected_hash = format!("{:x}", Sha256::digest(real_project_root_text.as_bytes()));
    if header.get("projectHash").and_then(serde_json::Value::as_str) != Some(expected_hash.as_str())
    {
        return NativeSessionFileMetadata::default();
    }
    let Some(session_started_at) = header.get("startTime").and_then(timestamp_from_json_value)
    else {
        return NativeSessionFileMetadata::default();
    };
    let started_at = chrono::DateTime::<chrono::Utc>::from(session_started_at);
    if started_at.format("%Y-%m-%dT%H-%M").to_string() != filename_timestamp {
        return NativeSessionFileMetadata::default();
    }

    NativeSessionFileMetadata {
        session_id: Some(session_uuid.to_string()),
        cwd: Some(project_root),
        session_started_at: Some(session_started_at),
        parent_session_id: None,
        is_subagent: false,
    }
}

/// Read the immutable ownership fields from Copilot's first `session.start`
/// record. Copilot 1.0.40 makes `context` optional in the general schema, but
/// recorder discovery deliberately requires its `cwd`: without it, a newly
/// created file in a shared native home cannot be attributed to this launch.
fn declared_copilot_metadata(path: &Path) -> NativeSessionFileMetadata {
    let Some(path_session_id) =
        crate::session_watchers::copilot::copilot_session_id_from_path(path)
    else {
        return NativeSessionFileMetadata::default();
    };
    // Production ingestion accepts only the current 1.0.40 layout. The legacy
    // flat JSONL path remains readable through the general session-file UX,
    // but Copilot migrates it before writing and it is not a new launch source.
    if path.file_name().and_then(|name| name.to_str()) != Some("events.jsonl") {
        return NativeSessionFileMetadata::default();
    }

    let Ok(file) = File::open(path) else {
        return NativeSessionFileMetadata::default();
    };
    let mut first_record = None;
    for line in std::io::BufReader::new(file).take(NATIVE_SESSION_METADATA_BYTE_LIMIT).lines() {
        let Ok(line) = line else {
            return NativeSessionFileMetadata::default();
        };
        if !line.trim().is_empty() {
            first_record = Some(line);
            break;
        }
    }
    let Some(line) = first_record else {
        return NativeSessionFileMetadata::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
        return NativeSessionFileMetadata::default();
    };
    if value.get("type").and_then(serde_json::Value::as_str) != Some("session.start") {
        return NativeSessionFileMetadata::default();
    }
    let valid_event_id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .and_then(|event_id| uuid::Uuid::parse_str(event_id).ok())
        .is_some_and(|event_id| event_id.get_version() == Some(uuid::Version::Random));
    let valid_event_timestamp =
        value.get("timestamp").and_then(timestamp_from_json_value).is_some();
    if !valid_event_id
        || !valid_event_timestamp
        || !value.get("parentId").is_some_and(serde_json::Value::is_null)
    {
        return NativeSessionFileMetadata::default();
    }
    let Some(data) = value.get("data") else {
        return NativeSessionFileMetadata::default();
    };
    let Some(declared_session_id) = data
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|session_id| *session_id == path_session_id)
    else {
        return NativeSessionFileMetadata::default();
    };
    if data.get("producer").and_then(serde_json::Value::as_str) != Some("copilot-agent") {
        return NativeSessionFileMetadata::default();
    }
    if !data.get("version").is_some_and(serde_json::Value::is_number) {
        return NativeSessionFileMetadata::default();
    }
    let Some(_copilot_version) = data
        .get("copilotVersion")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())
    else {
        return NativeSessionFileMetadata::default();
    };
    let cwd = data
        .get("context")
        .and_then(|context| context.get("cwd"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty());
    let session_started_at = data.get("startTime").and_then(timestamp_from_json_value);

    NativeSessionFileMetadata {
        session_id: Some(declared_session_id.to_owned()),
        cwd: cwd.map(PathBuf::from),
        session_started_at,
        parent_session_id: None,
        is_subagent: false,
    }
}

fn antigravity_user_request(content: &str) -> Option<&str> {
    let (_, body) = content.split_once("<USER_REQUEST>")?;
    let (request, _) = body.split_once("</USER_REQUEST>")?;
    let request = request.trim();
    (!request.is_empty()).then_some(request)
}

/// The conversation ID and data root of either AntiGravity transcript
/// (`transcript_full.jsonl` or the lossy `transcript.jsonl`). Both declare the
/// same conversation, so ownership is proved the same way for either file.
fn antigravity_session_identity(path: &Path) -> Option<(String, PathBuf)> {
    if !crate::agy_session::source::is_transcript_file_name(path.file_name()?.to_str()?) {
        return None;
    }
    let logs = path.parent()?;
    if logs.file_name()?.to_str()? != "logs" {
        return None;
    }
    let generated = logs.parent()?;
    if generated.file_name()?.to_str()? != ".system_generated" {
        return None;
    }
    let conversation = generated.parent()?;
    let session_id = conversation.file_name()?.to_str()?.trim();
    let parsed = uuid::Uuid::parse_str(session_id).ok()?;
    if parsed.get_version() != Some(uuid::Version::Random) {
        return None;
    }
    let brain = conversation.parent()?;
    if brain.file_name()?.to_str()? != "brain" {
        return None;
    }
    let state_dir = brain.parent()?;
    Some((session_id.to_owned(), state_dir.to_path_buf()))
}

fn antigravity_transcript_prompt(path: &Path) -> Option<(String, SystemTime)> {
    const TRANSCRIPT_METADATA_LINE_LIMIT: usize = 128;

    let file = File::open(path).ok()?;
    for line in std::io::BufReader::new(file)
        .take(NATIVE_SESSION_METADATA_BYTE_LIMIT)
        .lines()
        .take(TRANSCRIPT_METADATA_LINE_LIMIT)
    {
        let value = serde_json::from_str::<serde_json::Value>(&line.ok()?).ok()?;
        if value.get("type").and_then(serde_json::Value::as_str) != Some("USER_INPUT") {
            continue;
        }
        let request = value
            .get("content")
            .and_then(serde_json::Value::as_str)
            .and_then(antigravity_user_request)?;
        let started_at = value.get("created_at").and_then(timestamp_from_json_value)?;
        return Some((request.to_owned(), started_at));
    }
    None
}

fn system_times_within(left: SystemTime, right: SystemTime, tolerance: Duration) -> bool {
    left.duration_since(right)
        .or_else(|_| right.duration_since(left))
        .is_ok_and(|difference| difference <= tolerance)
}

fn antigravity_history_sessions(
    state_dir: &Path,
    session_id: &str,
    request: &str,
    transcript_started_at: SystemTime,
) -> Option<Vec<NativeSessionFileMetadata>> {
    let history_path = state_dir.join(crate::agy_session::history::HISTORY_FILE_NAME);
    let before = std::fs::symlink_metadata(&history_path).ok()?;
    if !before.file_type().is_file() {
        return None;
    }
    let before_identity = native_session_file_identity(&history_path, &before);
    if !before_identity.is_available() {
        return None;
    }

    let mut history = File::open(&history_path).ok()?;
    let opened = history.metadata().ok()?;
    if native_session_file_identity(&history_path, &opened) != before_identity {
        return None;
    }

    // History is append-only. Inspect only its bounded tail, discarding the
    // first partial line when the file is larger than the byte budget.
    let start = before.len().saturating_sub(NATIVE_SESSION_METADATA_BYTE_LIMIT);
    history.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = std::io::BufReader::new(history.take(NATIVE_SESSION_METADATA_BYTE_LIMIT));
    if start > 0 {
        let mut partial = String::new();
        reader.read_line(&mut partial).ok()?;
    }

    let mut candidates = Vec::new();
    let mut rows = 0_usize;
    for line in reader.lines() {
        rows = rows.saturating_add(1);
        if rows > NATIVE_SESSION_SHARED_STORE_ROW_LIMIT {
            return None;
        }
        // The one parser of a history line, shared with the import's source
        // identity (`agy_session::history`).
        let entry = crate::agy_session::history::AgyHistoryEntry::parse(&line.ok()?)?;
        if entry.display.as_deref() != Some(request) {
            continue;
        }
        let history_started_at = entry.timestamp.as_ref().and_then(timestamp_from_json_value)?;
        if !system_times_within(
            transcript_started_at,
            history_started_at,
            ANTIGRAVITY_HISTORY_MATCH_SKEW,
        ) {
            continue;
        }
        let cwd = entry.workspace?;
        candidates.push(NativeSessionFileMetadata {
            session_id: Some(session_id.to_owned()),
            cwd: Some(PathBuf::from(cwd)),
            session_started_at: Some(transcript_started_at),
            parent_session_id: None,
            is_subagent: false,
        });
    }

    let after = std::fs::symlink_metadata(&history_path).ok()?;
    if !after.file_type().is_file()
        || native_session_file_identity(&history_path, &after) != before_identity
        || after.len() < before.len()
    {
        return None;
    }
    Some(candidates)
}

/// Read a regular file twice and accept it only when its identity, length, and
/// bytes remain stable. AntiGravity updates shared metadata while running; a
/// mixed or replaced read must never become an ownership proof.
fn read_stable_bounded_native_file(path: &Path) -> Option<Vec<u8>> {
    fn read_once(path: &Path, expected_identity: NativeSessionFileIdentity) -> Option<Vec<u8>> {
        let (file, opened_identity) = open_native_regular_file(path)?;
        if opened_identity != expected_identity {
            return None;
        }
        let mut contents = Vec::new();
        let mut limited = file.take(NATIVE_SESSION_METADATA_BYTE_LIMIT.saturating_add(1));
        limited.read_to_end(&mut contents).ok()?;
        ((contents.len() as u64) <= NATIVE_SESSION_METADATA_BYTE_LIMIT).then_some(contents)
    }

    let before = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&before)
        || before.len() > NATIVE_SESSION_METADATA_BYTE_LIMIT
    {
        return None;
    }
    let identity = native_session_file_identity(path, &before);
    if !identity.is_available() {
        return None;
    }
    let first = read_once(path, identity)?;
    let between = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&between)
        || between.len() != before.len()
        || native_session_file_identity(path, &between) != identity
    {
        return None;
    }
    let second = read_once(path, identity)?;
    let after = std::fs::symlink_metadata(path).ok()?;
    if !native_session_metadata_is_single_link_regular(&after)
        || after.len() != before.len()
        || native_session_file_identity(path, &after) != identity
        || first != second
    {
        return None;
    }
    Some(first)
}

/// Resolve the conversation's workspace from AntiGravity's own metadata cache.
///
/// Headless `agy` releases do not consistently append `history.jsonl`, but they
/// do publish the conversation UUID and its workspace URIs in
/// `cache/conversation_metadata.json`. The transcript path supplies the same
/// UUID, making this a direct vendor-owned ownership correlation rather than a
/// recent-file heuristic.
fn antigravity_conversation_metadata_sessions(
    state_dir: &Path,
    session_id: &str,
    transcript_started_at: SystemTime,
) -> Option<Vec<NativeSessionFileMetadata>> {
    const MAX_WORKSPACE_URIS: usize = 64;

    let metadata_path = state_dir.join("cache/conversation_metadata.json");
    let contents = read_stable_bounded_native_file(&metadata_path)?;
    let value = serde_json::from_slice::<serde_json::Value>(&contents).ok()?;
    let summary = value.get("conversations")?.get(session_id)?.get("summary")?;
    if summary.get("ID").and_then(serde_json::Value::as_str) != Some(session_id) {
        return None;
    }
    let workspace_uris = summary.get("WorkspaceURIs")?.as_array()?;
    if workspace_uris.is_empty() || workspace_uris.len() > MAX_WORKSPACE_URIS {
        return None;
    }

    let mut workspaces = HashSet::new();
    for workspace_uri in workspace_uris {
        let uri = workspace_uri.as_str()?.trim();
        let uri = url::Url::parse(uri).ok()?;
        if uri.scheme() != "file" || uri.query().is_some() || uri.fragment().is_some() {
            return None;
        }
        let workspace = uri.to_file_path().ok()?;
        if !workspace.is_absolute() {
            return None;
        }
        workspaces.insert(workspace);
    }

    Some(
        workspaces
            .into_iter()
            .map(|cwd| NativeSessionFileMetadata {
                session_id: Some(session_id.to_owned()),
                cwd: Some(cwd),
                session_started_at: Some(transcript_started_at),
                parent_session_id: None,
                is_subagent: false,
            })
            .collect(),
    )
}

/// Read stable head and tail windows from an append-only AntiGravity log.
///
/// The project/conversation binding is emitted near startup for a new log and
/// near EOF when a legacy shared log is appended. Reading both bounded windows
/// keeps discovery usable for long sessions without allowing an unbounded log
/// to consume recorder memory. A double read rejects in-place mutation while
/// permitting bytes to be appended beyond the captured length.
fn read_stable_antigravity_log_windows(path: &Path) -> Option<Vec<Vec<u8>>> {
    fn read_once(
        path: &Path,
        identity: NativeSessionFileIdentity,
        captured_len: u64,
    ) -> Option<Vec<Vec<u8>>> {
        let mut file = File::open(path).ok()?;
        let opened = file.metadata().ok()?;
        if native_session_file_identity(path, &opened) != identity || opened.len() < captured_len {
            return None;
        }

        let window_len = NATIVE_SESSION_METADATA_BYTE_LIMIT.min(captured_len);
        let mut head = Vec::new();
        file.by_ref().take(window_len).read_to_end(&mut head).ok()?;
        let mut windows = vec![head];

        if captured_len > NATIVE_SESSION_METADATA_BYTE_LIMIT {
            let tail_start = captured_len.saturating_sub(NATIVE_SESSION_METADATA_BYTE_LIMIT);
            file.seek(SeekFrom::Start(tail_start)).ok()?;
            let mut tail = Vec::new();
            file.take(NATIVE_SESSION_METADATA_BYTE_LIMIT).read_to_end(&mut tail).ok()?;
            // The tail starts at an arbitrary byte. Drop that partial line so
            // crafted prefix bytes cannot be joined to a valid-looking record.
            let first_complete_line = tail.iter().position(|byte| *byte == b'\n')? + 1;
            tail.drain(..first_complete_line);
            windows.push(tail);
        }
        Some(windows)
    }

    let before = std::fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() {
        return None;
    }
    let identity = native_session_file_identity(path, &before);
    if !identity.is_available() {
        return None;
    }
    let captured_len = before.len();
    let first = read_once(path, identity, captured_len)?;
    let between = std::fs::symlink_metadata(path).ok()?;
    if !between.file_type().is_file()
        || between.len() < captured_len
        || native_session_file_identity(path, &between) != identity
    {
        return None;
    }
    let second = read_once(path, identity, captured_len)?;
    let after = std::fs::symlink_metadata(path).ok()?;
    if !after.file_type().is_file()
        || after.len() < captured_len
        || native_session_file_identity(path, &after) != identity
        || first != second
    {
        return None;
    }
    Some(first)
}

fn antigravity_log_project_ids(contents: &[u8], session_id: &str) -> Option<HashSet<String>> {
    const PROJECT_MARKER: &str = "Conversation using project ID: ";
    const CONVERSATION_MARKER: &str = "Created conversation ";

    let contents = std::str::from_utf8(contents).ok()?;
    let mut pending_project_id = None;
    let mut project_ids = HashSet::new();
    for line in contents.lines() {
        if let Some((_, project_id)) = line.split_once(PROJECT_MARKER) {
            let project_id = project_id.trim();
            pending_project_id = uuid::Uuid::parse_str(project_id)
                .ok()
                .filter(|id| id.get_version() == Some(uuid::Version::Random))
                .map(|_| project_id.to_owned());
            continue;
        }
        let Some((_, conversation_id)) = line.split_once(CONVERSATION_MARKER) else {
            continue;
        };
        let conversation_id = conversation_id.trim();
        if uuid::Uuid::parse_str(conversation_id)
            .ok()
            .is_none_or(|id| id.get_version() != Some(uuid::Version::Random))
        {
            pending_project_id = None;
            continue;
        }
        let project_id = pending_project_id.take();
        if conversation_id == session_id {
            project_ids.insert(project_id?);
        }
    }
    Some(project_ids)
}

fn antigravity_project_sessions(
    state_dir: &Path,
    project_id: &str,
    session_id: &str,
    transcript_started_at: SystemTime,
) -> Option<Vec<NativeSessionFileMetadata>> {
    const MAX_PROJECT_RESOURCES: usize = 64;

    let gemini_dir = state_dir.parent()?;
    let project_path = gemini_dir.join("config/projects").join(format!("{project_id}.json"));
    let contents = read_stable_bounded_native_file(&project_path)?;
    let value = serde_json::from_slice::<serde_json::Value>(&contents).ok()?;
    if value.get("id").and_then(serde_json::Value::as_str) != Some(project_id) {
        return None;
    }
    let resources = value.get("projectResources")?.get("resources")?.as_array()?;
    if resources.is_empty() || resources.len() > MAX_PROJECT_RESOURCES {
        return None;
    }

    let mut workspaces = HashSet::new();
    for resource in resources {
        let uri = resource.get("folderUri")?.as_str()?.trim();
        let uri = url::Url::parse(uri).ok()?;
        if uri.scheme() != "file" || uri.query().is_some() || uri.fragment().is_some() {
            return None;
        }
        let workspace = uri.to_file_path().ok()?;
        if !workspace.is_absolute() {
            return None;
        }
        workspaces.insert(workspace);
    }

    Some(
        workspaces
            .into_iter()
            .map(|cwd| NativeSessionFileMetadata {
                session_id: Some(session_id.to_owned()),
                cwd: Some(cwd),
                session_started_at: Some(transcript_started_at),
                parent_session_id: None,
                is_subagent: false,
            })
            .collect(),
    )
}

/// Resolve one transcript through agy's native log and project registry.
///
/// Headless releases that omit both prompt history and conversation metadata
/// still log an exact conversation-to-project transition. The corresponding
/// project file contains the vendor-owned workspace URI. Multiple matching log
/// mappings are rejected, including mappings that point at different projects.
fn antigravity_log_project_sessions(
    state_dir: &Path,
    session_id: &str,
    transcript_started_at: SystemTime,
) -> Option<Vec<NativeSessionFileMetadata>> {
    let entries = std::fs::read_dir(state_dir).ok()?;
    let mut matching_project_ids = HashSet::new();
    let mut log_count = 0_usize;
    for entry in entries {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let file_name = file_name.to_str()?;
        if !(file_name == "agy.log"
            || file_name.strip_prefix("agy-").is_some_and(|suffix| suffix.ends_with(".log")))
        {
            continue;
        }
        log_count = log_count.saturating_add(1);
        if log_count > ANTIGRAVITY_LOG_FILE_LIMIT || !entry.file_type().ok()?.is_file() {
            return None;
        }
        for window in read_stable_antigravity_log_windows(&entry.path())? {
            matching_project_ids.extend(antigravity_log_project_ids(&window, session_id)?);
        }
    }

    // More than one project binding for one conversation is contradictory even
    // if only one project happens to name the expected recorder workspace.
    if matching_project_ids.len() != 1 {
        return None;
    }
    let project_id = matching_project_ids.into_iter().next()?;
    antigravity_project_sessions(state_dir, &project_id, session_id, transcript_started_at)
}

fn antigravity_session_workspaces_agree(
    authoritative: &[NativeSessionFileMetadata],
    corroborating: &[NativeSessionFileMetadata],
) -> bool {
    corroborating.iter().all(|candidate| {
        candidate.cwd.as_deref().is_some_and(|candidate_cwd| {
            authoritative.iter().any(|entry| {
                entry
                    .cwd
                    .as_deref()
                    .is_some_and(|cwd| native_session_cwd_matches(candidate_cwd, cwd))
            })
        })
    })
}

/// Build AntiGravity ownership candidates by correlating its transcript mirror
/// with vendor-owned workspace metadata. The conversation metadata cache is
/// authoritative for headless sessions; when prompt history also has a matching
/// row, both sources must agree on that workspace.
fn declared_antigravity_sessions(path: &Path) -> Option<Vec<NativeSessionFileMetadata>> {
    let (session_id, state_dir) = antigravity_session_identity(path)?;
    let (request, transcript_started_at) = antigravity_transcript_prompt(path)?;
    let metadata_candidates =
        antigravity_conversation_metadata_sessions(&state_dir, &session_id, transcript_started_at);
    let log_project_candidates =
        antigravity_log_project_sessions(&state_dir, &session_id, transcript_started_at);
    let history_candidates =
        antigravity_history_sessions(&state_dir, &session_id, &request, transcript_started_at);

    let authoritative = match (metadata_candidates, log_project_candidates) {
        (Some(metadata), Some(project)) => {
            if !antigravity_session_workspaces_agree(&metadata, &project)
                || !antigravity_session_workspaces_agree(&project, &metadata)
            {
                return None;
            }
            Some(metadata)
        }
        (Some(metadata), None) => Some(metadata),
        (None, Some(project)) => Some(project),
        (None, None) => None,
    };

    match (authoritative, history_candidates) {
        (Some(authoritative), Some(history)) if !history.is_empty() => {
            antigravity_session_workspaces_agree(&authoritative, &history).then_some(authoritative)
        }
        (Some(authoritative), _) => Some(authoritative),
        (None, history) => history,
    }
}

fn declared_opencode_metadata(path: &Path) -> NativeSessionFileMetadata {
    if path.extension().is_none_or(|extension| extension != "json") {
        // Stable OpenCode's SQLite file contains many sessions and cannot be
        // attributed without launch context. Row selection is performed by
        // `native_session_file_matching_metadata`, which can compare cwd/time
        // and require one stable session ID; this context-free API fails closed.
        return NativeSessionFileMetadata::default();
    }
    let Ok(file) = File::open(path) else {
        return NativeSessionFileMetadata::default();
    };
    let mut contents = Vec::new();
    let mut limited = file.take(NATIVE_SESSION_METADATA_BYTE_LIMIT.saturating_add(1));
    if limited.read_to_end(&mut contents).is_err()
        || contents.len() as u64 > NATIVE_SESSION_METADATA_BYTE_LIMIT
    {
        return NativeSessionFileMetadata::default();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&contents) else {
        return NativeSessionFileMetadata::default();
    };
    NativeSessionFileMetadata {
        session_id: value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
            .map(str::to_owned),
        cwd: declared_json_cwd(&value),
        session_started_at: declared_json_timestamp(&value),
        parent_session_id: None,
        is_subagent: false,
    }
}

fn is_opencode_sqlite_store(path: &Path, agent: &AgentType) -> bool {
    matches!(agent, AgentType::OpenCode) && path.extension().is_some_and(|ext| ext == "db")
}

fn is_goose_sqlite_store(path: &Path, agent: &AgentType) -> bool {
    matches!(agent, AgentType::Goose)
        && path
            .file_name()
            .is_some_and(|name| name == ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE)
}

fn is_shared_sqlite_store(path: &Path, agent: &AgentType) -> bool {
    is_opencode_sqlite_store(path, agent) || is_goose_sqlite_store(path, agent)
}

fn declared_shared_sqlite_sessions(
    path: &Path,
    agent: &AgentType,
) -> Option<Vec<NativeSessionFileMetadata>> {
    if is_opencode_sqlite_store(path, agent) {
        declared_opencode_sqlite_sessions(path)
    } else if is_goose_sqlite_store(path, agent) {
        declared_goose_sqlite_sessions(path)
    } else {
        None
    }
}

fn declared_opencode_sqlite_sessions(path: &Path) -> Option<Vec<NativeSessionFileMetadata>> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};

    // A third-party agent's store is a foreign file. Discovery may re-read it
    // while it waits for a new session, so the whole-file `quick_check` is
    // skipped; every other untrusted-database setting applies, and no file
    // is created or written beside the store
    // (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
    let conn = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().polling(),
    )
    .ok()?;
    let mut statement = conn.prepare("SELECT id, directory, time_created FROM session").ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let session_id = row.get::<_, String>(0).ok()?;
        let cwd = row.get::<_, String>(1).ok()?;
        let created_ms = row.get::<_, i64>(2).ok()?;
        let created_ms = u64::try_from(created_ms).ok()?;
        sessions.push(NativeSessionFileMetadata {
            session_id: Some(session_id),
            cwd: Some(PathBuf::from(cwd)),
            session_started_at: SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_millis(created_ms)),
            parent_session_id: None,
            is_subagent: false,
        });
        if sessions.len() > NATIVE_SESSION_SHARED_STORE_ROW_LIMIT {
            return None;
        }
    }
    Some(sessions)
}

fn declared_goose_sqlite_sessions(path: &Path) -> Option<Vec<NativeSessionFileMetadata>> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};

    // A third-party agent's store is a foreign file. Discovery may re-read it
    // while it waits for a new session, so the whole-file `quick_check` is
    // skipped; every other untrusted-database setting applies, and no file
    // is created or written beside the store
    // (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
    let conn = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().polling(),
    )
    .ok()?;
    let mut statement = conn
        .prepare(
            "SELECT id, working_dir, \
             CAST(strftime('%s', created_at) AS INTEGER) * 1000 \
             FROM sessions",
        )
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let session_id = row.get::<_, String>(0).ok()?;
        let cwd = row.get::<_, String>(1).ok()?;
        let created_ms = row.get::<_, i64>(2).ok()?;
        let created_ms = u64::try_from(created_ms).ok()?;
        sessions.push(NativeSessionFileMetadata {
            session_id: Some(session_id),
            cwd: Some(PathBuf::from(cwd)),
            session_started_at: SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_millis(created_ms)),
            parent_session_id: None,
            is_subagent: false,
        });
        if sessions.len() > NATIVE_SESSION_SHARED_STORE_ROW_LIMIT {
            return None;
        }
    }
    Some(sessions)
}

fn percent_decode_path_segment(value: &str) -> Option<PathBuf> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let pair = bytes.get(index + 1..index + 3)?;
            let pair = std::str::from_utf8(pair).ok()?;
            decoded.push(u8::from_str_radix(pair, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok().map(PathBuf::from)
}

fn declared_grok_metadata(path: &Path) -> NativeSessionFileMetadata {
    let encoded_cwd = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    let session_id = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
        .map(str::to_owned);
    // Grok uses UUIDv7 session directories. UUIDv7 embeds the creation time,
    // so it is launch ownership metadata rather than a mutable filesystem
    // timestamp. Non-UUID and non-time UUID paths cannot prove when their
    // session began and therefore fail closed.
    let session_started_at = session_id
        .as_deref()
        .and_then(|session_id| uuid::Uuid::parse_str(session_id).ok())
        .filter(|session_id| session_id.get_version() == Some(uuid::Version::SortRand))
        .and_then(|session_id| session_id.get_timestamp())
        .and_then(|timestamp| {
            let (seconds, nanos) = timestamp.to_unix();
            SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(seconds))?
                .checked_add(Duration::from_nanos(u64::from(nanos)))
        });
    NativeSessionFileMetadata {
        session_id,
        cwd: encoded_cwd.and_then(percent_decode_path_segment),
        session_started_at,
        parent_session_id: None,
        is_subagent: false,
    }
}

/// Resolve Claude's canonical sidechain path back to its owning main session.
///
/// Claude writes delegated transcripts as
/// `<main-session-id>/subagents/agent-<id>.jsonl` next to
/// `<main-session-id>.jsonl`. The entries repeat the main `sessionId`, so the
/// path plus `isSidechain=true` is the independent lineage proof that keeps an
/// arbitrary same-workspace JSONL file from joining the recording family.
fn claude_sidechain_parent_session_id(path: &Path, session_id: &str) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if !name.starts_with("agent-") || !name.ends_with(".jsonl") {
        return None;
    }
    let subagents = path.parent()?;
    if subagents.file_name()?.to_str()? != "subagents" {
        return None;
    }
    let parent = subagents.parent()?.file_name()?.to_str()?.trim();
    (parent == session_id).then(|| parent.to_owned())
}

/// Read the ownership metadata a native session declares.
fn native_session_file_declared_metadata(
    path: &Path,
    agent: &AgentType,
) -> NativeSessionFileMetadata {
    let mut metadata = match agent {
        AgentType::OpenCode => declared_opencode_metadata(path),
        AgentType::Grok => declared_grok_metadata(path),
        AgentType::Gemini => declared_gemini_metadata(path),
        AgentType::Qwen => declared_qwen_metadata(path),
        AgentType::Copilot => declared_copilot_metadata(path),
        AgentType::ClaudeCode | AgentType::Codex | AgentType::Goose => {
            declared_jsonl_metadata(path, agent)
        }
        _ => NativeSessionFileMetadata::default(),
    };
    if *agent == AgentType::ClaudeCode && metadata.is_subagent {
        metadata.parent_session_id = metadata
            .session_id
            .as_deref()
            .and_then(|session_id| claude_sidechain_parent_session_id(path, session_id));
    }
    metadata
}

/// Compare a native file's declared ownership with a recorder launch.
///
/// Missing workspace or creation metadata rejects the file. The two-second
/// lower tolerance accommodates native formats that store Unix seconds rather
/// than sub-second timestamps. Future skew is bounded separately; the
/// pre-spawn baseline and exclusive workspace lease remain independent required
/// boundaries.
///
/// A Claude Code sub-agent's transcript joins its session by lineage
/// (`specs/AHR-Event-Fusion.md`, rule 3): its path,
/// `<session>/subagents/agent-<id>.jsonl`, and its `sessionId` name the
/// session, which discovery follows only once that session's own transcript
/// has passed every rule. Neither the workspace it declares nor how long after
/// the launch it starts bears on that: the agent starts sub-agents for as
/// long as the session runs, from whichever directory it has moved into. Only
/// the lower bound stays, so a sub-agent that predates the launch (the history
/// of a resumed session) is not taken up.
pub fn native_session_file_matching_metadata(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
) -> Option<NativeSessionFileMetadata> {
    let Ok(file_metadata) = std::fs::symlink_metadata(path) else {
        return None;
    };
    if !file_metadata.file_type().is_file() {
        return None;
    }

    let candidates = if matches!(agent, AgentType::AntiGravity) {
        declared_antigravity_sessions(path)?
    } else if is_shared_sqlite_store(path, agent) {
        declared_shared_sqlite_sessions(path, agent)?
    } else {
        vec![native_session_file_declared_metadata(path, agent)]
    };
    let mut matching = candidates.into_iter().filter(|metadata| {
        let (Some(session_id), Some(declared_cwd), Some(session_started_at)) = (
            metadata.session_id.as_deref(),
            metadata.cwd.as_deref(),
            metadata.session_started_at,
        ) else {
            return false;
        };
        // Only Claude Code proves a sub-agent's lineage by its path
        // (`claude_sidechain_parent_session_id`); another agent's parent is
        // whatever the file declares, so its files keep every rule.
        let joins_by_lineage =
            *agent == AgentType::ClaudeCode && metadata.parent_session_id.is_some();
        if session_id.trim().is_empty()
            || (!joins_by_lineage && !native_session_cwd_matches(declared_cwd, expected_cwd))
        {
            return false;
        }
        if metadata.is_subagent != metadata.parent_session_id.is_some() {
            return false;
        }
        if metadata
            .parent_session_id
            .as_deref()
            .is_some_and(|parent| parent.trim().is_empty())
        {
            return false;
        }
        if *agent == AgentType::Codex && metadata.parent_session_id.as_deref() == Some(session_id) {
            return false;
        }
        let lower_bound_matches = session_started_at
            .checked_add(Duration::from_secs(2))
            .is_some_and(|latest_acceptable| latest_acceptable >= launch_started_at);
        let upper_bound_matches = joins_by_lineage
            || launch_started_at
                .checked_add(MAX_FUTURE_CLOCK_SKEW)
                .is_some_and(|latest_acceptable| session_started_at <= latest_acceptable);
        lower_bound_matches && upper_bound_matches
    });
    let matched = matching.next()?;
    matching.next().is_none().then_some(matched)
}

/// Return whether exactly one native session satisfies the launch boundary.
pub fn native_session_file_matches_launch_filters(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
) -> bool {
    native_session_file_matching_metadata(path, agent, expected_cwd, launch_started_at).is_some()
}

/// Project an ownership-proven native event onto the bounded REST/WebUI
/// contract used by local and guest recorders.
///
/// Ownership must be established before calling this routine. It deliberately
/// preserves the historical REST representation: assistant text is a compact
/// log entry and tool output is character-bounded, while the independent AHR
/// fusion projection may retain the complete native event.
pub fn native_session_file_event_to_api_event(
    event: &SessionFileEvent,
) -> Option<ah_rest_api_contract::SessionEvent> {
    native_session_file_event_to_api_event_with_tool_name(event, None)
}

/// Stateful projector for ownership-proven native session events.
///
/// Several native formats do not repeat the tool name on result rows. The
/// projector remembers the bounded set of unresolved tool calls so a result
/// keeps both the original tool name and the exact execution ID exposed by its
/// corresponding use event. Callers should retain one projector per native
/// session file for the lifetime of live ingestion and final replay.
#[derive(Debug, Default)]
pub struct NativeSessionApiProjector {
    pending_tool_names: HashMap<String, String>,
    pending_tool_order: VecDeque<String>,
}

impl NativeSessionApiProjector {
    /// Project one event onto the bounded REST/WebUI contract.
    pub fn project(
        &mut self,
        event: &SessionFileEvent,
    ) -> Option<ah_rest_api_contract::SessionEvent> {
        use crate::session_watchers::SessionEntryType;

        match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_name, tool_id, ..
            } => {
                let execution_id = tool_id.as_deref().unwrap_or(&event.event_id);
                self.remember_tool(execution_id, tool_name);
                native_session_file_event_to_api_event_with_tool_name(event, None)
            }
            SessionEntryType::ToolResult { tool_id, .. } => {
                let tool_name = self.take_tool_name(tool_id);
                native_session_file_event_to_api_event_with_tool_name(event, tool_name.as_deref())
            }
            _ => native_session_file_event_to_api_event_with_tool_name(event, None),
        }
    }

    fn remember_tool(&mut self, execution_id: &str, tool_name: &str) {
        if let Some(existing) = self.pending_tool_names.get_mut(execution_id) {
            *existing = tool_name.to_owned();
            return;
        }

        while self.pending_tool_names.len() >= NATIVE_SESSION_PENDING_TOOL_LIMIT {
            let Some(oldest) = self.pending_tool_order.pop_front() else {
                self.pending_tool_names.clear();
                break;
            };
            self.pending_tool_names.remove(&oldest);
        }
        self.pending_tool_names.insert(execution_id.to_owned(), tool_name.to_owned());
        self.pending_tool_order.push_back(execution_id.to_owned());
    }

    fn take_tool_name(&mut self, execution_id: &str) -> Option<String> {
        let tool_name = self.pending_tool_names.remove(execution_id)?;
        if let Some(position) = self.pending_tool_order.iter().position(|id| id == execution_id) {
            self.pending_tool_order.remove(position);
        }
        Some(tool_name)
    }
}

fn native_session_file_event_to_api_event_with_tool_name(
    event: &SessionFileEvent,
    correlated_tool_name: Option<&str>,
) -> Option<ah_rest_api_contract::SessionEvent> {
    use crate::session_watchers::SessionEntryType;
    use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionToolStatus};

    let ts = event.detected_at.timestamp_millis() as u64;
    match &event.entry_type {
        SessionEntryType::UserMessage { content } => Some(SessionEvent::user_input(
            content.clone(),
            "text",
            None,
            Some("native-session".into()),
            ts,
        )),
        SessionEntryType::ToolUse {
            tool_name,
            tool_id,
            args,
        } => Some(SessionEvent::tool_use(
            tool_name.clone(),
            args.to_string(),
            tool_id.clone().unwrap_or_else(|| event.event_id.clone()),
            SessionToolStatus::Started,
            ts,
        )),
        SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error,
        } => {
            // A result whose call this projection has not seen names no tool.
            // Its ID is kept whole: no reader puts a tool name into a result's
            // ID (OpenCode's `<tool>:<callID>` went in FSA2 round C), and the
            // IDs that hold a `:` (AntiGravity's `agy:<step>:<ordinal>`) do not
            // start with one.
            let tool_name = correlated_tool_name.unwrap_or(ah_core::UNNAMED_TOOL).to_owned();
            let execution_id = tool_id.clone();
            let status = if *is_error {
                SessionToolStatus::Failed
            } else {
                SessionToolStatus::Completed
            };
            Some(SessionEvent::tool_result(
                tool_name,
                truncate_native_session_tool_output(content),
                execution_id,
                status,
                ts,
            ))
        }
        SessionEntryType::AgentMessage {
            content,
            is_thinking,
        } => {
            if content.trim().is_empty() {
                return None;
            }
            let prefix = if *is_thinking {
                "[session-file:thinking]"
            } else {
                "[session-file:agent]"
            };
            Some(SessionEvent::log(
                SessionLogLevel::Info,
                format!(
                    "{prefix} {}",
                    truncate_native_session_text(content, NATIVE_SESSION_AGENT_MESSAGE_MAX_CHARS)
                ),
                None,
                ts,
            ))
        }
        SessionEntryType::SessionHeader { .. } | SessionEntryType::Unknown { .. } => None,
    }
}

fn truncate_native_session_text(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

fn truncate_native_session_tool_output(value: &str) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!(
            "{truncated}\n\n[... truncated native session tool output to {NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS} characters ...]"
        )
    } else {
        truncated
    }
}

/// Establish a pinned source proof for one launch-owned native session.
fn native_session_file_source_proof(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
) -> Option<NativeSessionSourceProof> {
    let file_metadata = std::fs::symlink_metadata(path).ok()?;
    if !file_metadata.file_type().is_file() {
        return None;
    }
    let identity = native_session_file_identity(path, &file_metadata);
    if !identity.is_available() {
        return None;
    }
    let inode_pin = if cfg!(unix) && !is_shared_sqlite_store(path, agent) {
        Some(Arc::new(open_native_session_inode(path, identity)?))
    } else {
        None
    };
    let metadata =
        native_session_file_matching_metadata(path, agent, expected_cwd, launch_started_at)?;
    Some(NativeSessionSourceProof {
        session_id: metadata.session_id?,
        parent_session_id: metadata.parent_session_id,
        identity,
        created: file_metadata.created().ok(),
        _inode_pin: inode_pin,
        resumed_from: None,
        resumed_store: false,
        forked: None,
    })
}

/// Whether `path` is the main transcript of the fork session `fork_id`: a file
/// named `<fork_id>.jsonl`, as Claude Code names a session's transcript in its
/// project directory, and not inside a `subagents` directory (a sub-agent's
/// transcript, `<session>/subagents/agent-<id>.jsonl`, joins its family by
/// lineage instead).
fn is_forked_main_transcript(path: &Path, fork_id: &str) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == format!("{fork_id}.jsonl"))
        && path.parent().and_then(Path::file_name) != Some(OsStr::new("subagents"))
}

/// Whether the fork's transcript at `path` declares, in its first complete
/// record, the fork `fork_id` or the session it copies (`origin`), as a main
/// transcript (not a sub-agent's) of the launch's workspace. A fork's first
/// records are the copied history, which may declare the origin; the file
/// name, which only the launch's own `--session-id` gives it, is what ties it
/// to the fork.
fn forked_transcript_declares(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    fork_id: &str,
    origin: Option<&str>,
) -> bool {
    let declared = native_session_file_declared_metadata(path, agent);
    declared
        .session_id
        .as_deref()
        .is_some_and(|declared| declared == fork_id || Some(declared) == origin)
        && !declared.is_subagent
        && declared.parent_session_id.is_none()
        && declared
            .cwd
            .as_deref()
            .is_some_and(|cwd| native_session_cwd_matches(cwd, expected_cwd))
}

/// Establish the source proof of the fork's transcript, the one exception to
/// the record-time bound (`specs/AHR-Event-Fusion.md` § "Native Session
/// Ownership Invariant", rule 4, the fork exception; operator, 2026-11-18).
///
/// `None` when `path` is not the main transcript of `fork` (the ordinary
/// rejection then stands); otherwise the proof, or the rule it fails, for
/// the discovery's log. The caller has already refused a file of the
/// pre-spawn baseline, and still refuses one whose object the baseline holds;
/// attribution (rule 3) and the lease apply after, as for any candidate.
///
/// The transcript must be a regular file with one link whose file system
/// birth time is at or after the launch (less
/// [`FORK_TRANSCRIPT_BIRTH_TOLERANCE`], and not beyond the future skew the
/// record-time proof allows), declaring the fork or its origin and the
/// launch's workspace ([`forked_transcript_declares`]). The birth time stands
/// in for the first record's time, which is the origin's: Rust's
/// `Metadata::created` reads it from `statx` on Linux (`STATX_BTIME`),
/// `st_birthtime` on macOS and the creation time on Windows. A file system
/// that records none (some Linux ones, and `statx` before kernel 4.11)
/// cannot bound the file's start, so the transcript is not accepted: the
/// launch then records the fork's transcript as before, not at all.
fn forked_native_session_source_proof(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
    fork: &LaunchFork,
) -> Option<Result<NativeSessionSourceProof, &'static str>> {
    if *agent != AgentType::ClaudeCode || !is_forked_main_transcript(path, &fork.session_id) {
        return None;
    }
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Some(Err("the fork's transcript cannot be read"));
    };
    if !native_session_metadata_is_single_link_regular(&metadata) {
        return Some(Err(
            "the fork's transcript is not a regular file with one link",
        ));
    }
    let identity = native_session_file_identity(path, &metadata);
    if !identity.is_available() {
        return Some(Err(
            "the fork's transcript has no filesystem identity to pin",
        ));
    }
    let Ok(born) = metadata.created() else {
        return Some(Err(
            "the fork's transcript: the file system reports no birth time, so its start \
             cannot be bounded; not accepted (fail closed)",
        ));
    };
    let born_in_launch = born
        .checked_add(FORK_TRANSCRIPT_BIRTH_TOLERANCE)
        .is_some_and(|latest| latest >= launch_started_at)
        && launch_started_at
            .checked_add(MAX_FUTURE_CLOCK_SKEW)
            .is_some_and(|latest| born <= latest);
    if !born_in_launch {
        return Some(Err("the fork's transcript was not born during this launch"));
    }
    let inode_pin = if cfg!(unix) {
        match open_native_session_inode(path, identity) {
            Some(file) => Some(Arc::new(file)),
            None => {
                return Some(Err(
                    "the fork's transcript changed while it was being opened",
                ));
            }
        }
    } else {
        None
    };
    if !forked_transcript_declares(
        path,
        agent,
        expected_cwd,
        &fork.session_id,
        fork.origin_session_id.as_deref(),
    ) {
        return Some(Err(
            "the fork's transcript does not declare the fork (or the session it copies) and \
             this launch's workspace",
        ));
    }
    Some(Ok(NativeSessionSourceProof {
        session_id: fork.session_id.clone(),
        parent_session_id: None,
        identity,
        created: Some(born),
        _inode_pin: inode_pin,
        resumed_from: None,
        resumed_store: false,
        forked: Some(ForkedTranscript {
            origin_session_id: fork.origin_session_id.clone(),
        }),
    }))
}

/// Revalidate the fork's transcript before forwarding one of its events: the
/// same filesystem object with one link and the birth time the proof took
/// (so the bound it passed still holds), still the fork's main transcript by
/// name, and still declaring the fork or its origin and the launch's
/// workspace. The record-time bound does not apply: the copied history
/// predates the launch by construction, and is kept out by the forwarder
/// ([`ForkHistorySkip`]).
fn forked_native_source_still_matches(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    expected_session_id: &str,
    origin: Option<&str>,
    expected_identity: NativeSessionFileIdentity,
    expected_created: Option<SystemTime>,
) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !native_session_metadata_is_single_link_regular(&metadata)
        || !expected_identity.is_available()
        || native_session_file_identity(path, &metadata) != expected_identity
        || expected_created.is_none()
        || metadata.created().ok() != expected_created
    {
        return false;
    }
    is_forked_main_transcript(path, expected_session_id)
        && forked_transcript_declares(path, agent, expected_cwd, expected_session_id, origin)
}

/// Open the regular file `path` names, provided it is still the object whose
/// identity was just read. The open neither follows a symlink nor blocks on a
/// FIFO swapped in since, and the descriptor's own identity is checked, so the
/// returned file is exactly the one the proof describes.
fn open_native_session_inode(path: &Path, expected: NativeSessionFileIdentity) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    (metadata.file_type().is_file() && native_session_file_identity(path, &metadata) == expected)
        .then_some(file)
}

/// Compare native and expected workspaces without treating failed
/// canonicalization as equality.
fn native_session_cwd_matches(declared_cwd: &Path, expected_cwd: &Path) -> bool {
    native_session_cwds_agree(
        declared_cwd,
        expected_cwd,
        &NativeCwdProbe::of(declared_cwd, expected_cwd),
    )
}

/// What the file system says about a declared and an expected working
/// directory, kept apart from the decision so that the decision can be
/// tested for any path form on any host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct NativeCwdProbe {
    declared_canonical: Option<PathBuf>,
    expected_canonical: Option<PathBuf>,
    expected_is_dir: bool,
}

impl NativeCwdProbe {
    fn of(declared_cwd: &Path, expected_cwd: &Path) -> Self {
        Self {
            declared_canonical: declared_cwd.canonicalize().ok(),
            expected_canonical: expected_cwd.canonicalize().ok(),
            expected_is_dir: expected_cwd.is_dir(),
        }
    }
}

/// Does a native session's declared working directory name the recorder's
/// launch directory?
///
/// Where both canonicalize, their canonical forms decide (symlinks and other
/// aliases resolved). Where either cannot be canonicalized (an AgentHarborFS
/// WinFsp volume answers `GetFinalPathNameByHandleW` with
/// `ERROR_UNRECOGNIZED_VOLUME`, `specs/Test-Filesystem.md`), the two must be
/// one directory lexically ([`path_forms::same_cwd`]: OpenCode records
/// `C:/w/p` where the recorder launched in `C:\w\p`) and the expected one
/// must exist. A missing workspace never matches, however it is spelled.
fn native_session_cwds_agree(
    declared_cwd: &Path,
    expected_cwd: &Path,
    probe: &NativeCwdProbe,
) -> bool {
    match (&probe.declared_canonical, &probe.expected_canonical) {
        (Some(declared), Some(expected)) => declared == expected,
        _ => probe.expected_is_dir && path_forms::same_cwd(declared_cwd, expected_cwd),
    }
}

fn native_session_source_still_matches(
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
    expected_session_id: &str,
    expected_parent_session_id: Option<&str>,
    expected_identity: NativeSessionFileIdentity,
) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file()
        || !expected_identity.is_available()
        || native_session_file_identity(path, &metadata) != expected_identity
    {
        return false;
    }
    let Some(declared) =
        native_session_file_matching_metadata(path, agent, expected_cwd, launch_started_at)
    else {
        return false;
    };
    declared.session_id.as_deref() == Some(expected_session_id)
        && declared.parent_session_id.as_deref() == expected_parent_session_id
}

/// The watcher that follows `path`, waiting at its end on the nudges
/// `tails` routes to it.
fn make_watcher(
    agent: &AgentType,
    path: PathBuf,
    session_id: &str,
    tails: &mut TailNudges,
) -> Option<Box<dyn SessionFileWatcher>> {
    let mut watcher = make_agent_watcher(agent, path.clone(), session_id)?;
    watcher.set_tail_wake(tails.wake_for(&path));
    Some(watcher)
}

fn make_agent_watcher(
    agent: &AgentType,
    path: PathBuf,
    session_id: &str,
) -> Option<Box<dyn SessionFileWatcher>> {
    Some(match agent {
        AgentType::ClaudeCode => Box::new(ClaudeCodeSessionWatcher::new(path)),
        AgentType::Codex => Box::new(CodexSessionWatcher::new(path)),
        AgentType::Goose if is_goose_sqlite_store(&path, agent) => {
            Box::new(GooseSessionWatcher::new_pinned(path, session_id.to_owned()))
        }
        AgentType::Goose => Box::new(GooseSessionWatcher::new(path)),
        AgentType::OpenCode => Box::new(OpenCodeSessionWatcher::new_pinned(
            path,
            session_id.to_owned(),
        )),
        AgentType::Grok => Box::new(GrokSessionWatcher::new(path)),
        AgentType::Gemini => Box::new(GeminiSessionWatcher::new(path)),
        AgentType::Qwen => Box::new(QwenSessionWatcher::new(path)),
        AgentType::Copilot => Box::new(CopilotSessionWatcher::new(path)),
        AgentType::AntiGravity => Box::new(AntiGravitySessionWatcher::new(path)),
        _ => return None,
    })
}

/// What a directory beside the roots holds that discovery reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SideDirKind {
    /// The agent's session map: Claude Code's live-session registry.
    SessionMap,
    /// Records an ownership proof correlates with a transcript under the
    /// root: AntiGravity's `history.jsonl`, `agy*.log` and
    /// `cache/conversation_metadata.json`.
    ProofInputs,
}

/// The directories beside `roots` whose files discovery reads, watched
/// non-recursively with the roots ([`DiscoveryWake`]): Claude Code's
/// registry, `<config dir>/sessions` beside each `<config dir>/projects`
/// root; AntiGravity's state directory (the parent of its `brain` root) and
/// its `cache`.
fn native_session_side_dirs(agent: &AgentType, roots: &[PathBuf]) -> Vec<(PathBuf, SideDirKind)> {
    let parents = roots.iter().filter_map(|root| root.parent());
    match agent {
        AgentType::ClaudeCode => parents
            .map(|config_dir| (config_dir.join("sessions"), SideDirKind::SessionMap))
            .collect(),
        AgentType::AntiGravity => parents
            .flat_map(|state_dir| {
                [
                    (state_dir.to_path_buf(), SideDirKind::ProofInputs),
                    (state_dir.join("cache"), SideDirKind::ProofInputs),
                ]
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The roots discovery watches, each narrowed to what can hold this
/// launch's sessions (`specs/AHR-Event-Fusion.md` § "Discovery wakeups"):
/// Claude Code writes a session, its sub-agents' transcripts and its tool
/// output in `projects/<slug of its working directory>`, so a Claude Code
/// root is watched only there (for the launch's working directory as given
/// and with symlinks resolved) and for its own entries. Every other agent's
/// root is watched whole.
fn discovery_roots(agent: &AgentType, plan: &NativeSessionWatchPlan) -> Vec<DiscoveryRoot> {
    plan.roots
        .iter()
        .map(|root| match agent {
            AgentType::ClaudeCode => {
                let mut names = vec![crate::claude_code::session_store::claude_project_slug(
                    &plan.expected_cwd,
                )];
                let canonical = crate::claude_code::session_store::claude_project_dir_for_cwd(
                    &plan.expected_cwd,
                );
                if !names.contains(&canonical) {
                    names.push(canonical);
                }
                DiscoveryRoot {
                    path: root.clone(),
                    only: Some(names),
                }
            }
            _ => DiscoveryRoot::whole(root.clone()),
        })
        .collect()
}

/// A rejection discovery need not repeat: the object it was made for, by
/// its identity and its creation time (where the platform keeps one), so a
/// new file that reuses a freed inode number is not taken for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettledRejection {
    identity: NativeSessionFileIdentity,
    created: Option<SystemTime>,
}

impl SettledRejection {
    fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        let identity = native_session_file_identity(path, &metadata);
        (metadata.file_type().is_file() && identity.is_available()).then(|| Self {
            identity,
            created: metadata.created().ok(),
        })
    }
}

/// Whether the rejection settled for `path` still holds: the path is still
/// the object that was rejected.
fn rejection_still_settled(settled: &HashMap<PathBuf, SettledRejection>, path: &Path) -> bool {
    settled
        .get(path)
        .is_some_and(|rejected| SettledRejection::of(path).as_ref() == Some(rejected))
}

/// A file's size and modification time.
type FileStamp = (u64, Option<SystemTime>);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

/// A sub-agent's transcript within the launch boundary whose parent session
/// this recording does not follow (`specs/AHR-Event-Fusion.md` § "Discovery
/// wakeups", "Waiting sub-agents"): most often another session's. It is not
/// held open, and not read again while it is the same file, but it is not
/// rejected: once its parent is followed it is proven from the start.
#[derive(Debug)]
struct WaitingSubagent {
    parent_session_id: String,
    file: SettledRejection,
    stamp: Option<FileStamp>,
}

impl WaitingSubagent {
    /// The sub-agent at `path` that `proof` proved, or `None` when the path
    /// no longer is that file.
    fn of(path: &Path, proof: &NativeSessionSourceProof, parent: &str) -> Option<Self> {
        let file = SettledRejection {
            identity: proof.identity,
            created: proof.created,
        };
        let stamp = file_stamp(path);
        (SettledRejection::of(path) == Some(file)).then(|| Self {
            parent_session_id: parent.to_owned(),
            file,
            stamp,
        })
    }

    /// Whether `path` still is the file that waits; `written_too` (the
    /// safety rescan) also requires that nothing was written to it, so that
    /// one whose first records were rewritten in place is proven again.
    fn still_waits(&self, path: &Path, written_too: bool) -> bool {
        SettledRejection::of(path) == Some(self.file)
            && (!written_too || file_stamp(path) == self.stamp)
    }
}

/// Whether a sub-agent of `agent` whose parent is not followed is set aside
/// ([`WaitingSubagent`]): its transcript is append-only and its first records
/// declare its lineage for good, as for a settled rejection.
fn waits_for_its_parent(agent: &AgentType) -> bool {
    matches!(agent, AgentType::ClaudeCode | AgentType::Codex)
}

/// Whether `path` is where Claude Code keeps a sub-agent's transcript.
fn is_in_subagents_directory(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some(OsStr::new("subagents"))
}

/// The modification times of `dirs`: an entry added or removed moves its
/// directory's.
fn directory_stamps(dirs: &[impl AsRef<Path>]) -> Vec<Option<SystemTime>> {
    dirs.iter()
        .map(|dir| std::fs::metadata(dir.as_ref()).and_then(|metadata| metadata.modified()).ok())
        .collect()
}

/// The sessions whose files are followed.
fn session_ids_of(sources: &HashMap<PathBuf, NativeSessionSourceProof>) -> HashSet<String> {
    sources.values().map(|proof| proof.session_id.clone()).collect()
}

/// What the followed file at `path` looks like now, with the write-ahead log
/// a shared store is written through.
fn followed_stamp(agent: &AgentType, path: &Path) -> (Option<FileStamp>, Option<FileStamp>) {
    let log = is_shared_sqlite_store(path, agent)
        .then(|| {
            let mut log = path.as_os_str().to_owned();
            log.push("-wal");
            file_stamp(Path::new(&log))
        })
        .flatten();
    (file_stamp(path), log)
}

/// The pause before the next pass on the timer, after one of `pause`.
/// `candidates_changed`: the last pass saw a change of a file this recording
/// may follow. `short_run_awaited`: for how long only a pass could show a
/// short run's session map ([`SHORT_RUN_PROMPT`]), if it must be seen.
fn next_timer_pause(
    pause: Duration,
    candidates_changed: bool,
    short_run_awaited: Option<Duration>,
) -> Duration {
    let longest = match short_run_awaited {
        Some(awaited) if awaited < SHORT_RUN_PROMPT => DISCOVERY_POLL_INTERVAL,
        Some(_) => SHORT_RUN_MAX_PAUSE,
        None => DISCOVERY_TIMER_MAX_PAUSE,
    };
    if candidates_changed {
        DISCOVERY_POLL_INTERVAL
    } else {
        (pause * 2).min(longest)
    }
}

/// What the files at `paths` look like now. A shared store is left out,
/// since every session writes to it; its watcher looks at it on its own
/// fallback.
fn file_stamps<'a>(
    agent: &AgentType,
    paths: impl Iterator<Item = &'a PathBuf>,
) -> HashMap<PathBuf, FileStamp> {
    paths
        .filter(|path| !is_shared_sqlite_store(path, agent))
        .filter_map(|path| Some((path.clone(), file_stamp(path)?)))
        .collect()
}

/// Settle the rejection of `path` when no later write can overturn it, and
/// say whether it was settled. Only append-only JSONL transcripts whose
/// ownership is declared by their first records (Claude Code, Codex) are
/// settled, and only when those records declare a session, a workspace and
/// a start time that the launch filter itself rejects: appending to the file
/// does not change them. A proof that failed for any other reason (the file
/// could not be opened, it was replaced while it was read, a record not
/// written in full yet, a correlated record written elsewhere) is looked at
/// again on every pass.
fn settle_rejection(
    settled: &mut HashMap<PathBuf, SettledRejection>,
    path: &Path,
    agent: &AgentType,
    expected_cwd: &Path,
    launch_started_at: SystemTime,
) -> bool {
    if !matches!(agent, AgentType::ClaudeCode | AgentType::Codex)
        || is_shared_sqlite_store(path, agent)
    {
        return false;
    }
    let Some(before) = SettledRejection::of(path) else {
        return false;
    };
    let declared = native_session_file_declared_metadata(path, agent);
    let complete = declared.session_id.as_deref().is_some_and(|id| !id.trim().is_empty())
        && declared.cwd.is_some()
        && declared.session_started_at.is_some();
    if !complete
        || native_session_file_matching_metadata(path, agent, expected_cwd, launch_started_at)
            .is_some()
    {
        return false;
    }
    // What was read must be the object identified: a path replaced while it
    // was read is left unsettled.
    if SettledRejection::of(path) != Some(before) {
        return false;
    }
    settled.insert(path.to_path_buf(), before);
    true
}

/// The file names SQLite keeps beside a database (`-wal`, `-shm`,
/// `-journal`): <https://www.sqlite.org/tempfiles.html>. A shared store gains
/// rows by writing its write-ahead log first.
fn sqlite_sidecar_database(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .map(|database| path.with_file_name(database))
}

/// What discovery last read of each shared store it was woken for
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups", "a shared store's
/// cursor"). A store gains rows by writes, so a write to it (or to its
/// `-wal`) is a change of interest; but once the recording's session is
/// pinned, all a pass reads of a store are its identity and its session rows,
/// and the writes of the store's other sessions (their messages, every
/// session's `time_updated`) leave those as they were.
#[derive(Debug, Default)]
struct SharedStoreCursors(HashMap<PathBuf, [u8; 32]>);

impl SharedStoreCursors {
    /// Whether every path in `woken_by` is a shared store, or a file SQLite
    /// keeps beside one, whose cursor ([`shared_store_cursor`]) is the one
    /// this last saw: a pass would decide nothing new. Each store's cursor is
    /// read before the pass it may start, so that pass reads at least what
    /// the cursor saw. A store whose cursor cannot be read is always looked
    /// at.
    fn unchanged(&mut self, woken_by: Option<&[PathBuf]>, agent: &AgentType) -> bool {
        let Some(paths) = woken_by.filter(|paths| !paths.is_empty()) else {
            return false;
        };
        let mut stores: Vec<PathBuf> = Vec::new();
        for path in paths {
            let store = if is_shared_sqlite_store(path, agent) {
                path.clone()
            } else {
                match sqlite_sidecar_database(path)
                    .filter(|database| is_shared_sqlite_store(database, agent))
                {
                    Some(database) => database,
                    None => return false,
                }
            };
            if !stores.contains(&store) {
                stores.push(store);
            }
        }
        let mut unchanged = true;
        for store in stores {
            match shared_store_cursor(&store, agent) {
                Some(cursor) => {
                    if self.0.insert(store, cursor) != Some(cursor) {
                        unchanged = false;
                    }
                }
                None => {
                    self.0.remove(&store);
                    unchanged = false;
                }
            }
        }
        unchanged
    }
}

/// A shared store's cursor: a digest of its identity and of every session
/// row's columns ownership is decided by (the session, its workspace, its
/// parent, its creation time; [`declared_shared_sqlite_sessions`],
/// [`opencode_rows_written_since`]). A new row (a sub-agent's session,
/// another launch's), a removed one, an edited one, or a replaced store moves
/// it; a message does not. `None` when the store cannot be read, or holds
/// more rows than discovery reads.
fn shared_store_cursor(path: &Path, agent: &AgentType) -> Option<[u8; 32]> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    use rusqlite::types::ValueRef;

    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let identity = native_session_file_identity(path, &metadata);
    // Opened as discovery's other reads of a foreign store are.
    let conn = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().polling(),
    )
    .ok()?;
    let query = if is_opencode_sqlite_store(path, agent) {
        let has_parent = conn
            .prepare("SELECT 1 FROM pragma_table_info('session') WHERE name = 'parent_id'")
            .and_then(|mut statement| statement.exists([]))
            .ok()?;
        if has_parent {
            "SELECT id, directory, parent_id, time_created FROM session"
        } else {
            "SELECT id, directory, NULL, time_created FROM session"
        }
    } else if is_goose_sqlite_store(path, agent) {
        "SELECT id, working_dir, NULL, created_at FROM sessions"
    } else {
        return None;
    };
    let mut statement = conn.prepare(query).ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut digest = Sha256::new();
    digest.update(identity.primary.to_le_bytes());
    digest.update(identity.secondary.to_le_bytes());
    let mut count = 0_usize;
    while let Some(row) = rows.next().ok()? {
        count += 1;
        if count > NATIVE_SESSION_SHARED_STORE_ROW_LIMIT {
            return None;
        }
        for column in 0..4 {
            // Each value tagged with its type, and text and blobs with their
            // length, so that no two rows digest alike.
            match row.get_ref(column).ok()? {
                ValueRef::Null => digest.update([0]),
                ValueRef::Integer(value) => {
                    digest.update([1]);
                    digest.update(value.to_le_bytes());
                }
                ValueRef::Real(value) => {
                    digest.update([2]);
                    digest.update(value.to_bits().to_le_bytes());
                }
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    digest.update([3]);
                    digest.update((bytes.len() as u64).to_le_bytes());
                    digest.update(bytes);
                }
            }
        }
    }
    Some(digest.finalize().into())
}

/// What [`discovery_interest`] judges a reported change by.
struct DiscoveryState<'a> {
    agent: &'a AgentType,
    plan: &'a NativeSessionWatchPlan,
    side_dirs: &'a [(PathBuf, SideDirKind)],
    watched_sources: &'a HashMap<PathBuf, NativeSessionSourceProof>,
    settled_rejections: &'a HashMap<PathBuf, SettledRejection>,
    waiting_subagents: &'a HashMap<PathBuf, WaitingSubagent>,
    /// A session is pinned.
    pinned: bool,
    /// The registration of the pinned session's process is still looked
    /// for, so a change of an entry of the agent's process tree may name it.
    registration_needed: bool,
    /// A candidate's verdict can change with no file under a root changing:
    /// every change of the session map may decide it.
    unsettled: bool,
    /// A file under a root was proven for now only: a change of a record its
    /// proof correlates with may complete it.
    unproven: bool,
}

/// Which changes of `path` call for a discovery pass
/// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups").
fn discovery_interest(
    path: &Path,
    state: &DiscoveryState<'_>,
) -> crate::session_watchers::discovery_wake::Interest {
    use crate::session_watchers::discovery_wake::Interest;
    // A root itself, or a directory above it: its creation, removal or
    // replacement.
    if state.plan.roots.iter().any(|root| root.starts_with(path)) {
        return Interest::All;
    }
    let under_root = state.plan.roots.iter().any(|root| path.starts_with(root));
    if !under_root {
        // A directory beside the roots. The session map is read on every
        // pass anyway; a change of it alone needs a pass only while the
        // pinned session's registration is looked for (and then only an
        // entry of the agent's own process tree, `<pid>.json`), or while a
        // candidate waits for the map to name it.
        let kind = state
            .side_dirs
            .iter()
            .find(|(dir, _)| path.starts_with(dir))
            .map(|(_, kind)| *kind);
        return match kind {
            Some(SideDirKind::SessionMap) => {
                let of_the_agent = || {
                    let pid = path
                        .file_stem()
                        .and_then(OsStr::to_str)
                        .and_then(|stem| stem.parse::<u32>().ok());
                    match (pid, state.plan.agent_pid) {
                        (Some(pid), Some(agent_pid)) => descends_from(pid, agent_pid),
                        _ => false,
                    }
                };
                // Only an entry of the recorded agent's own process tree can
                // name the pinned session's process, or make a waiting
                // candidate this recording's; any other entry can at most
                // make it another's, which it already does not follow. Other
                // Claude Code processes rewrite their entries constantly.
                if (state.unsettled || state.registration_needed) && of_the_agent() {
                    Interest::All
                } else {
                    Interest::None
                }
            }
            Some(SideDirKind::ProofInputs) if state.unproven || state.unsettled => Interest::All,
            _ => Interest::None,
        };
    }
    // A followed source is tailed by its own watcher, which revalidates it
    // before every event; its declared ownership is in its first records,
    // which appending does not change. A shared store gains rows by writes,
    // so each write is looked at.
    if let Some(proof) = state.watched_sources.get(path) {
        return if proof.resumed_store || is_shared_sqlite_store(path, state.agent) {
            Interest::All
        } else {
            Interest::Structure
        };
    }
    // Neither does appending change whose sub-agent a waiting one is.
    if state.settled_rejections.contains_key(path) || state.waiting_subagents.contains_key(path) {
        return Interest::Structure;
    }
    // A pre-spawn file is never this launch's, whatever is written to it;
    // except a shared store's new rows, and the earlier session a launch
    // continues, which is found by being written to.
    let baseline = &state.plan.baseline;
    if baseline.files.contains(path)
        && !baseline.shared_stores.contains_key(path)
        && (state.plan.continued_session_id.is_none() || state.pinned)
    {
        return Interest::Structure;
    }
    if is_native_session_file(path, state.agent) {
        return Interest::All;
    }
    // Any other file under a root: a shared store's write-ahead log is the
    // store's data; a directory (created, removed, renamed) may hold session
    // files; any other file's data is no session's (another session's tool
    // output, a lock).
    if sqlite_sidecar_database(path)
        .is_some_and(|database| is_shared_sqlite_store(&database, state.agent))
    {
        return Interest::All;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_dir() => Interest::None,
        _ => Interest::Structure,
    }
}

/// Wait until discovery's next pass is due (`specs/AHR-Event-Fusion.md`
/// § "Discovery wakeups"), and return the changed paths that woke it
/// (`Some`, empty after lost events), or `None` when no change did:
///
/// * a change `interest` calls for (none is reported while the roots cannot
///   be watched);
/// * `due`, a deadline the discovery's state sets (the safety rescan at the
///   latest, the timer's pause while the roots cannot be watched);
/// * `interrupted`: the recording stops, or forwarding failed. Discovery
///   learns it from `notices` at once, and looks at the flags every
///   [`DISCOVERY_STOP_CHECK_INTERVAL`] only when the recording gives no
///   stop notice.
///
/// Every change taken, whether it wakes the pass or not, is shown to
/// `observe` first (the registry reader forgets the entries it names).
/// No pass starts sooner than [`DISCOVERY_POLL_INTERVAL`] after the last
/// one, so a burst of changes is one pass.
async fn wait_for_next_discovery_pass(
    wake: &mut DiscoveryWake,
    last_pass_at: tokio::time::Instant,
    due: tokio::time::Instant,
    notices: &DiscoveryNotices,
    interrupted: impl Fn() -> bool,
    mut observe: impl FnMut(&crate::session_watchers::discovery_wake::Changes),
    interest: impl Fn(&Path) -> crate::session_watchers::discovery_wake::Interest,
) -> Option<Vec<PathBuf>> {
    let earliest = last_pass_at + DISCOVERY_POLL_INTERVAL;
    let mut woken_by = None;
    loop {
        // Registered before the flags are read, so a notice given in
        // between still ends the wait.
        let stopped = notices.stop.as_ref().map(|notice| notice.notified());
        let failed = notices.failed.notified();
        tokio::pin!(failed);
        failed.as_mut().enable();
        let mut stopped = stopped.map(Box::pin);
        if let Some(stopped) = stopped.as_mut() {
            stopped.as_mut().enable();
        }
        let now = tokio::time::Instant::now();
        if interrupted() || wake.has_failed() || now >= due {
            break;
        }
        let changes = wake.take_changes();
        observe(&changes);
        if let Some(paths) = changes.needing_pass(&interest) {
            woken_by = Some(paths);
            break;
        }
        let wait = match &stopped {
            Some(_) => due - now,
            None => (due - now).min(DISCOVERY_STOP_CHECK_INTERVAL),
        };
        notices.wakeups.fetch_add(1, Ordering::Relaxed);
        tokio::select! {
            () = wake.changed_within(wait) => {}
            () = async {
                match stopped {
                    Some(stopped) => stopped.await,
                    None => std::future::pending().await,
                }
            } => {}
            () = &mut failed => {}
            () = notices.events.closed() => {}
        }
    }
    tokio::time::sleep_until(earliest).await;
    woken_by
}

/// What ends a discovery's wait at once rather than on its next look at the
/// flags: the recording's stop notice (when it gives one), a forwarder
/// failing the source closed, the recorder's receiver going away.
struct DiscoveryNotices {
    stop: Option<Arc<tokio::sync::Notify>>,
    failed: Arc<tokio::sync::Notify>,
    events: mpsc::Sender<SessionFileEvent>,
    /// Counts the waits ([`DiscoveryStats::discovery_wakeups`]).
    wakeups: Arc<AtomicU64>,
}

/// Spawn a background task that discovers native session files proven to belong
/// to the prepared local launch and forwards parsed events until `stop` is set.
///
/// The returned receiver is drained by the recorder's main loop, which feeds
/// each event into the [`EventFusionBuffer`] via
/// `RecordingSession::feed_session_event`.
///
/// Returns `None` when the agent has no native session-file watcher. There is
/// deliberately no unscoped entry point: changed-after-baseline alone is not
/// evidence that a file belongs to this launch.
pub fn spawn_recorder_session_watcher(
    agent: AgentType,
    plan: NativeSessionWatchPlan,
    stop: Arc<AtomicBool>,
) -> Option<mpsc::Receiver<SessionFileEvent>> {
    if !agent_has_recorder_session_watcher(&agent) {
        return None;
    }
    let (tx, rx) = mpsc::channel(512);
    tokio::spawn(async move {
        run_watch_loop(agent, plan, stop, tx).await;
    });
    Some(rx)
}

async fn run_watch_loop(
    agent: AgentType,
    plan: NativeSessionWatchPlan,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<SessionFileEvent>,
) {
    debug!(
        ?agent,
        roots = ?plan.roots,
        expected_cwd = %plan.expected_cwd.display(),
        "recorder session watcher: looking for native session file"
    );

    let mut watched_sources: HashMap<PathBuf, NativeSessionSourceProof> = HashMap::new();
    let mut pending_sources: HashMap<PathBuf, NativeSessionSourceProof> = HashMap::new();
    let mut pinned_session_id: Option<String> = None;
    // The Claude Code process that runs the pinned session, as its registry
    // names it, and when each new top-level transcript it does not (yet) name
    // was first seen: after `/clear` it names the session it goes on in.
    let mut registration: Option<crate::native_session_owner::ClaudeRegistration> = None;
    let mut next_registration_lookup = tokio::time::Instant::now();
    let mut unproven_roots: HashMap<PathBuf, tokio::time::Instant> = HashMap::new();
    // Whose each new session is, from the session map the agent's store
    // declares (rule 3), and the sessions already reported as not followed.
    let mut attributor = SessionAttributor::new(native_session_process_map(&agent), plan.agent_pid);
    let mut not_followed: HashSet<PathBuf> = HashSet::new();
    // Each native file a discovery rule rejected, logged once with the rule:
    // a launch whose transcript is never followed is otherwise silent about
    // why, as every rule below drops a candidate without a word.
    let mut rejected: HashSet<(PathBuf, &'static str)> = HashSet::new();
    let mut reject = |session_file: &Path, rule: &'static str| {
        if rejected.insert((session_file.to_path_buf(), rule)) {
            debug!(
                session_file = %session_file.display(),
                rule,
                "recorder session watcher: not a candidate for this launch"
            );
        }
    };
    // The reason each main session rule 3 lets this recording follow was
    // given, until its watcher starts and the decision is logged.
    let mut followed_reasons: HashMap<PathBuf, AttributionReason> = HashMap::new();
    // The last reason logged for each main session left out: a session is
    // logged again only when its verdict changes ("one per session and
    // verdict").
    let mut refused_reasons: HashMap<PathBuf, AttributionReason> = HashMap::new();
    // Roots absent at launch are pinned here when they first appear.
    let mut root_identities = plan.root_identities.clone();
    let mut leases_refreshed_at = tokio::time::Instant::now();
    let fail_closed = Arc::new(AtomicBool::new(false));
    // Given by a forwarder that fails the source closed, so that discovery
    // learns it at once ([`DiscoveryNotices`]).
    let failed_notice = Arc::new(tokio::sync::Notify::new());
    let mut forwarders = Vec::new();
    // What tells the forwarders the recording stopped or failed, and the
    // followed files' watchers that their file changed
    // (`specs/AHR-Event-Fusion.md` § "Tail wakeups").
    let attention = ForwarderAttention::new();
    let mut tails = TailNudges::new(
        plan.tail_fallback,
        Arc::clone(&plan.discovery_stats.tail_wakeups),
    );
    let forwarder_wakeups = Arc::clone(&plan.discovery_stats.forwarder_wakeups);
    let mut drain_discovery_started_at = None;
    let mut reported_late_antigravity_full = HashSet::new();
    let mut plan = plan;
    // When the next pass runs (`specs/AHR-Event-Fusion.md` § "Discovery
    // wakeups"): on a change under a root or in the session map, on a
    // deadline the state below sets, or on the low-rate safety rescan.
    let stats = Arc::clone(&plan.discovery_stats);
    let side_dirs = native_session_side_dirs(&agent, &plan.roots);
    let discovery_roots = discovery_roots(&agent, &plan);
    // The directories a narrowed root creates this launch's sessions in.
    let own_dirs = discovery_roots
        .iter()
        .flat_map(|root| {
            root.only.iter().flatten().map(|name| root.path.join(name)).collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut wake = DiscoveryWake::new(
        &discovery_roots,
        &side_dirs.iter().map(|(dir, _)| dir.clone()).collect::<Vec<_>>(),
        plan.discovery_polling.take(),
        Arc::clone(&stats.watch_events),
    )
    .reporting_to(plan.discovery_watch_log())
    .spreading_retries();
    if let Some(resumed) = &plan.resumed {
        wake.include_source(&resumed.path);
    }
    let mut daemon_watch_asked_at: Option<tokio::time::Instant> = None;
    let mut registry = ClaudeRegistryReader::new();
    let mut registration_lookup_deferred: bool;
    // Files a pass rejected for good: their complete ownership record names
    // another workspace or time, and appending to them cannot change that.
    // A change of their data is not looked at again; a new object at the
    // path is, and the safety rescan forgets them all.
    let mut settled_rejections: HashMap<PathBuf, SettledRejection> = HashMap::new();
    let mut settled_since = tokio::time::Instant::now();
    // Sub-agents of sessions this recording does not follow.
    let mut waiting_subagents: HashMap<PathBuf, WaitingSubagent> = HashMap::new();
    // While discovery runs on its timer: the pause after the last pass, what
    // the files this recording may follow looked like then, and since when
    // only a pass shows a short run's session map.
    let mut timer_pause = DISCOVERY_POLL_INTERVAL;
    let mut candidates_seen: Option<HashMap<PathBuf, FileStamp>> = None;
    let mut short_run_awaited_since: Option<tokio::time::Instant> = None;
    // The followed files as their readers were last told of them.
    let mut followed_seen: HashMap<PathBuf, (Option<FileStamp>, Option<FileStamp>)> =
        HashMap::new();
    // When the session map last changed, as a discovery on its timer sees it.
    let mut map_stamps: Vec<Option<SystemTime>> = Vec::new();
    let mut maps_moved_at: Option<tokio::time::Instant> = None;
    // The roots' native files, amended by each change the watch reports.
    let mut native_files = NativeFileIndex::default();
    // When the watch last began to cover something new, and the walk that
    // confirms what was written meanwhile ([`DISCOVERY_CONFIRM_WALK_DELAY`]).
    let mut coverage_seen: Option<u64> = None;
    let mut confirm_walk_at: Option<tokio::time::Instant> = None;
    let notices = DiscoveryNotices {
        stop: plan.stop_notice.clone(),
        failed: Arc::clone(&failed_notice),
        events: tx.clone(),
        wakeups: Arc::clone(&plan.discovery_stats.discovery_wakeups),
    };
    // The changed paths that woke this pass, if a change did.
    let mut woken_by: Option<Vec<PathBuf>> = None;
    // What the last look at each shared store's session rows saw.
    let mut store_cursors = SharedStoreCursors::default();
    // The next look at unsettled candidates, and the wait after it.
    let mut unsettled_recheck: Option<(tokio::time::Instant, Duration)> = None;
    let mut pinned_at: Option<tokio::time::Instant> = None;

    // The transcript the launcher named as the resumed session is followed
    // first, from its pre-spawn length, and pins the session: what the child
    // appends to it is this launch's, and a sub-agent transcript it spawns
    // joins it as for any discovered session. A second independent session
    // still fails closed below.
    if let Some(resumed) = plan.resumed.take() {
        let started = match make_watcher(
            &agent,
            resumed.path.clone(),
            &resumed.session_id,
            &mut tails,
        ) {
            Some(mut watcher) => match watcher
                .start_at(crate::session_watchers::WatchStart::Offset(
                    resumed.start_offset,
                ))
                .await
            {
                Ok(rx) => Some((watcher, rx)),
                Err(error) => {
                    warn!(
                        ?agent,
                        error = %error,
                        session_file = %resumed.path.display(),
                        "recorder session watcher: failed to follow the resumed native session"
                    );
                    None
                }
            },
            None => None,
        };
        let Some((watcher, rx)) = started else {
            // The launch said which session it resumes; recording another
            // in its place would be wrong, so nothing native is forwarded.
            fail_closed.store(true, Ordering::Relaxed);
            return;
        };
        info!(
            ?agent,
            session_file = %resumed.path.display(),
            start_offset = resumed.start_offset,
            "recorder session watcher: following the resumed native session from its pre-spawn length"
        );
        let source_proof = NativeSessionSourceProof {
            session_id: resumed.session_id.clone(),
            parent_session_id: None,
            identity: resumed.identity,
            created: resumed.created,
            _inode_pin: resumed.inode_pin,
            resumed_from: Some(resumed.start_offset),
            resumed_store: false,
            forked: None,
        };
        if !plan.resumed_in_place {
            list_pinned_session(
                plan.ledger.as_ref(),
                &agent,
                &resumed.session_id,
                &resumed.path,
            );
        }
        attribute_execution_transcript(
            plan.ledger.as_ref(),
            &agent,
            &resumed.session_id,
            &resumed.path,
        );
        plan.attribution.push(AttributionRecord::new(
            &resumed.session_id,
            &resumed.path,
            AttributionReason::Resumed,
        ));
        pinned_session_id = Some(resumed.session_id);
        watched_sources.insert(resumed.path.clone(), source_proof.clone());
        forwarders.push(tokio::spawn(forward_events(
            watcher,
            rx,
            tx.clone(),
            NativeSessionForwardContext {
                stop: stop.clone(),
                attention: attention.subscribe(),
                tail_nudger: tails.nudger_of(&resumed.path),
                wakeups: Arc::clone(&forwarder_wakeups),
                failed_notice: Arc::clone(&failed_notice),
                session_file: resumed.path,
                agent: agent.clone(),
                expected_cwd: plan.expected_cwd.clone(),
                launch_started_at: plan.launch_started_at,
                source_proof,
                ownership_locks: Arc::clone(&plan.ownership_locks),
                fail_closed: Arc::clone(&fail_closed),
                main_followed: Some(plan.main_transcript_followed()),
                fork_history: None,
            },
        )));
    }

    'discovery: loop {
        if tx.is_closed() || fail_closed.load(Ordering::Relaxed) {
            // Ends discovery for good: say why, as nothing else will.
            debug!(
                ?agent,
                event_feed_closed = tx.is_closed(),
                failed_closed = fail_closed.load(Ordering::Relaxed),
                "recorder session watcher: discovery ended"
            );
            break;
        }
        if leases_refreshed_at.elapsed() >= OWNERSHIP_LEASE_REFRESH_INTERVAL {
            leases_refreshed_at = tokio::time::Instant::now();
            if let Err(error) = refresh_ownership_leases(&plan.ownership_locks) {
                // A lease that no longer excludes a second recorder is a
                // lost lease (rule 3): what this one would record next could
                // be another launch's.
                warn!(
                    ?agent,
                    %error,
                    "recorder session watcher: native session ownership lease lost; failing closed"
                );
                fail_closed.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break 'discovery;
            }
        }
        let drain_requested = stop.load(Ordering::Relaxed);
        if drain_requested {
            attention.raise();
        }

        // A source followed in a project directory of another name than
        // the launch's is watched there too from now on.
        for source in watched_sources.keys() {
            wake.include_source(source);
        }
        // The daemon watches for this discovery when it can; asked again
        // at most once per safety rescan while this discovery watches for
        // itself, and with each attempt to watch again while it cannot.
        let was_on_timer = wake.polling();
        if !plan.native_watch_sockets.is_empty() {
            let ask = if was_on_timer {
                wake.retry_due()
            } else {
                !wake.daemon_watching()
                    && daemon_watch_asked_at
                        .is_none_or(|at| at.elapsed() >= DISCOVERY_SAFETY_RESCAN_INTERVAL)
            };
            if ask && !drain_requested {
                daemon_watch_asked_at = Some(tokio::time::Instant::now());
                let session = format!("recorder {}", std::process::id());
                // The recording's stop does not wait for a slow daemon.
                let stopped = async {
                    while !stop.load(Ordering::Relaxed) {
                        tokio::time::sleep(DISCOVERY_POLL_INTERVAL).await;
                    }
                };
                tokio::select! {
                    asked = wake.subscribe_to_a_daemon(&plan.native_watch_sockets, &session) => {
                        if let Err(reason) = asked {
                            debug!(%reason,
                                "recorder session watcher: watching native session roots itself");
                        }
                    }
                    () = stopped => continue 'discovery,
                }
            }
        }
        // Watches first, then reads: a change after a watch is added is
        // reported, and one before it is seen by this pass.
        wake.ensure_watches();
        stats.polling.store(wake.polling(), Ordering::Relaxed);
        // Looked at again between the timer's passes: before this pass reads
        // anything, so that what comes later is seen as a change.
        let own_dir_stamps = wake.polling().then(|| directory_stamps(&own_dirs));
        // On its timer, each pass stands for the changes discovery cannot
        // see, for the followed files' watchers too; so does the pass that
        // returns to watching, for what was written since the last one.
        if was_on_timer || wake.polling() {
            tails.nudge_all();
        }
        stats.daemon_watch.store(wake.daemon_watching(), Ordering::Relaxed);
        stats.passes.fetch_add(1, Ordering::Relaxed);
        let pass_started_at = tokio::time::Instant::now();
        let safety_rescan =
            pass_started_at.duration_since(settled_since) >= DISCOVERY_SAFETY_RESCAN_INTERVAL;
        if safety_rescan {
            settled_rejections.clear();
            settled_since = pass_started_at;
        }
        registration_lookup_deferred = false;
        let mut registration_looked_up_for: Option<String> = None;
        // Candidates whose verdict can change with no file under a root
        // changing; files whose proof failed only for now; and whether a
        // candidate that would be followed waits for its identity to prove
        // stable on a consecutive pass.
        let mut unsettled = false;
        let mut unproven_paths: HashSet<PathBuf> = HashSet::new();
        let mut awaiting_stability = false;

        let mut scanned_roots: Vec<&Path> = Vec::new();
        let mut root_appeared = false;
        for root in &plan.roots {
            let current = pinned_native_session_root_identity(root);
            let root_matches = match (root_identities.get_mut(root), current) {
                // Not created yet: there is nothing to scan.
                (Some(None), Ok(None)) => continue,
                // Created since launch (by the agent, normally): pinned now,
                // and held to that identity from here on.
                (Some(pinned @ None), Ok(Some(identity))) => {
                    debug!(
                        ?agent,
                        root = %root.display(),
                        "recorder session watcher: native session root appeared; pinned"
                    );
                    *pinned = Some(identity);
                    root_appeared = true;
                    true
                }
                (Some(Some(expected)), Ok(Some(identity))) => *expected == identity,
                _ => false,
            };
            if !root_matches {
                warn!(
                    ?agent,
                    root = %root.display(),
                    "recorder session watcher: native session root identity changed; failing closed"
                );
                fail_closed.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break 'discovery;
            }
            if root.exists() {
                scanned_roots.push(root);
            }
        }
        // The roots' native files: the changed paths read, or the roots
        // walked whole when the index cannot be amended.
        // The walk that confirms a coverage change, when due; a new
        // coverage change schedules one.
        let confirm_walk = confirm_walk_at.is_some_and(|at| pass_started_at >= at);
        if confirm_walk {
            confirm_walk_at = None;
        }
        if coverage_seen != Some(wake.coverage_epoch()) {
            coverage_seen = Some(wake.coverage_epoch());
            confirm_walk_at = Some(pass_started_at + DISCOVERY_CONFIRM_WALK_DELAY);
        }
        match native_files.refresh(
            &scanned_roots,
            &agent,
            wake.coverage_epoch(),
            wake.polling() || safety_rescan || root_appeared || confirm_walk,
        ) {
            Ok(directories_read) => {
                stats.directories_read.fetch_add(directories_read, Ordering::Relaxed);
            }
            Err((root, error)) => {
                warn!(
                    ?agent,
                    root = %root.display(),
                    %error,
                    "recorder session watcher: native session scan failed; failing closed"
                );
                fail_closed.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break 'discovery;
            }
        }
        let mut found: Vec<PathBuf> = scanned_roots
            .iter()
            .flat_map(|root| native_files.files_under(root))
            .cloned()
            .collect();
        found.sort();
        found.dedup();
        waiting_subagents.retain(|path, _| found.binary_search(path).is_ok());
        // Sub-agents last, so that a session found in the same pass is known
        // before its sub-agents are looked at.
        found.sort_by_key(|path| is_in_subagents_directory(path));
        if agent == AgentType::AntiGravity {
            found = collapse_antigravity_transcripts(
                found,
                &watched_sources,
                &plan.baseline.files,
                &mut reported_late_antigravity_full,
            );
        }

        // Revalidate already-selected sources on every discovery pass. Shared
        // SQLite stores can gain another launch-valid row without changing path
        // or filesystem identity; continuing to trust the originally pinned row
        // would leave the overall launch ownership ambiguous.
        for (session_file, source_proof) in &watched_sources {
            if !source_proof.still_matches(
                session_file,
                &agent,
                &plan.expected_cwd,
                plan.launch_started_at,
            ) {
                warn!(
                    ?agent,
                    session_file = %session_file.display(),
                    pinned_session_id = source_proof.session_id(),
                    "recorder session watcher: pinned source ownership became ambiguous; failing closed"
                );
                fail_closed.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break 'discovery;
            }
        }

        // What the stores' session maps say now (rule 3), read on every
        // pass so a short run's registry entry is seen while it lives.
        attributor.observe(&plan.roots, &mut registry);
        stats.registry_entries_read.store(registry.files_read(), Ordering::Relaxed);

        // A launch that continues an earlier session (`codex resume`,
        // `opencode --session` / `--continue`): that session's file or row
        // predates the launch, so the baseline excludes it below. The one
        // the recorder named before spawn is followed instead once the
        // agent writes to it, from its pre-launch state.
        if pinned_session_id.is_none() {
            if let Some(continued_session_id) = plan.continued_session_id.clone() {
                match resumed_session_of_launch(
                    &agent,
                    &plan.baseline,
                    &plan.expected_cwd,
                    plan.launch_started_at,
                    &continued_session_id,
                    &found,
                ) {
                    // Rule 3 holds for the continued session as for a new
                    // one: another recording of the home and workspace may
                    // be running it (its child wrote to it since this
                    // launch). It is followed when the agent's session map
                    // names this recording's child for it, or, unmapped, by
                    // a first recording still alone on its tuple.
                    ResumedFind::One(session)
                        if {
                            let (path, session_id) = session.path_and_id();
                            let attribution = attributor
                                .attribute(path, session_id, &mut || plan.other_recordings());
                            let reason = plan.attribution_reason(attribution, path);
                            let follow = reason.followed();
                            unsettled |= !follow && attribution != SessionAttribution::Another;
                            if !follow
                                && refused_reasons.insert(path.to_path_buf(), reason)
                                    != Some(reason)
                            {
                                plan.attribution
                                    .push(AttributionRecord::new(session_id, path, reason));
                            }
                            if !follow && not_followed.insert(path.to_path_buf()) {
                                info!(
                                    ?agent,
                                    session_file = %path.display(),
                                    session_id,
                                    ?attribution,
                                    "recorder session watcher: not following the session the \
                                     launch continues: another recording of this workspace may \
                                     be running it"
                                );
                            }
                            !follow
                        } => {}
                    ResumedFind::One(session) => {
                        if let Some((session_file, source_proof, watcher, rx)) =
                            start_resumed_session(
                                &agent,
                                session,
                                plan.launch_started_at,
                                &tx,
                                &mut tails,
                            )
                            .await
                        {
                            info!(
                                ?agent,
                                session_file = %session_file.display(),
                                session_id = source_proof.session_id(),
                                "recorder session watcher: following the session the launch continues"
                            );
                            list_pinned_session(
                                plan.ledger.as_ref(),
                                &agent,
                                source_proof.session_id(),
                                &session_file,
                            );
                            attribute_execution_transcript(
                                plan.ledger.as_ref(),
                                &agent,
                                source_proof.session_id(),
                                &session_file,
                            );
                            plan.attribution.push(AttributionRecord::new(
                                source_proof.session_id(),
                                &session_file,
                                AttributionReason::Resumed,
                            ));
                            pinned_session_id = Some(source_proof.session_id.clone());
                            watched_sources.insert(session_file.clone(), source_proof.clone());
                            forwarders.push(tokio::spawn(forward_events(
                                watcher,
                                rx,
                                tx.clone(),
                                NativeSessionForwardContext {
                                    stop: stop.clone(),
                                    attention: attention.subscribe(),
                                    tail_nudger: tails.nudger_of(&session_file),
                                    wakeups: Arc::clone(&forwarder_wakeups),
                                    failed_notice: Arc::clone(&failed_notice),
                                    session_file,
                                    agent: agent.clone(),
                                    expected_cwd: plan.expected_cwd.clone(),
                                    launch_started_at: plan.launch_started_at,
                                    source_proof,
                                    ownership_locks: Arc::clone(&plan.ownership_locks),
                                    fail_closed: Arc::clone(&fail_closed),
                                    // The session the launch continues is
                                    // the agent's main one (T0).
                                    main_followed: Some(plan.main_transcript_followed()),
                                    fork_history: None,
                                },
                            )));
                        }
                    }
                    ResumedFind::Ambiguous(session_ids) => {
                        unsettled = true;
                        debug!(
                            ?agent,
                            ?session_ids,
                            "recorder session watcher: several earlier sessions were written to \
                             since the launch; waiting without following one"
                        );
                    }
                    ResumedFind::None => {}
                }
            }
        }

        let mut candidates = Vec::new();
        let mut unstable_candidate_paths = HashSet::new();
        let mut observed_pending_sources = HashSet::new();
        let family = session_ids_of(&watched_sources);
        for session_file in found {
            if watched_sources.contains_key(&session_file) {
                continue;
            }
            // A pre-spawn file can be appended by an unrelated or resumed
            // process. Without a native session ID supplied by the launcher,
            // that mutation cannot prove ownership, so local discovery accepts
            // only files absent from the pre-spawn baseline.
            let baseline_shared_store = plan.baseline.shared_stores.get(&session_file);
            if plan.baseline.files.contains(&session_file) && baseline_shared_store.is_none() {
                reject(&session_file, "it existed before the launch");
                continue;
            }
            if rejection_still_settled(&settled_rejections, &session_file) {
                continue;
            }
            if let Some(waiting) = waiting_subagents.get(&session_file) {
                let parent = &waiting.parent_session_id;
                if !family.contains(parent)
                    && !candidates.iter().any(|(_, id, _): &(_, String, _)| id == parent)
                    && waiting.still_waits(&session_file, safety_rescan)
                {
                    continue;
                }
                // Its session is followed now or may be in the next pass, or
                // it is another file: proven
                // from the start.
                waiting_subagents.remove(&session_file);
            }
            let source_proof = match native_session_file_source_proof(
                &session_file,
                &agent,
                &plan.expected_cwd,
                plan.launch_started_at,
            ) {
                Some(proof) => proof,
                // Rule 4, the fork exception: the transcript of the fork the
                // launch named opens with the copied history of the session
                // it forks, whose first record predates the launch. It is
                // proved by its name, birth time and workspace instead, and
                // the rest of this pass treats it as any candidate.
                None => match plan.forked.as_ref().and_then(|fork| {
                    forked_native_session_source_proof(
                        &session_file,
                        &agent,
                        &plan.expected_cwd,
                        plan.launch_started_at,
                        fork,
                    )
                }) {
                    Some(Ok(proof)) => proof,
                    Some(Err(rule)) => {
                        // Not settled: the fork's proof may hold once more of
                        // its transcript is written.
                        unproven_paths.insert(session_file.clone());
                        reject(&session_file, rule);
                        continue;
                    }
                    None => {
                        // The named fork's transcript is never settled: its
                        // copied first record fails the launch filter by
                        // design, and only the fork proof may take it.
                        let named_fork = plan.forked.as_ref().is_some_and(|fork| {
                            session_file
                                .file_stem()
                                .is_some_and(|stem| stem == fork.session_id.as_str())
                        });
                        if baseline_shared_store.is_none()
                            && !named_fork
                            && settle_rejection(
                                &mut settled_rejections,
                                &session_file,
                                &agent,
                                &plan.expected_cwd,
                                plan.launch_started_at,
                            )
                        {
                            reject(
                                &session_file,
                                "no source proof: its cwd or its start is not this launch's",
                            );
                            continue;
                        }
                        unproven_paths.insert(session_file.clone());
                        reject(
                            &session_file,
                            "no source proof: its cwd or its start is not this launch's",
                        );
                        continue;
                    }
                },
            };
            let session_id = source_proof.session_id().to_owned();
            if baseline_shared_store.is_none()
                && plan.baseline.holds_object(source_proof.identity, source_proof.created)
            {
                reject(&session_file, "the pre-launch baseline holds its object");
                continue;
            }
            if let Some(baseline) = baseline_shared_store {
                if !baseline.identity.is_available()
                    || baseline.identity != source_proof.identity
                    || baseline
                        .session_ids
                        .as_ref()
                        .is_none_or(|session_ids| session_ids.contains(&session_id))
                {
                    reject(&session_file, "a shared store's baseline holds it");
                    continue;
                }
            }
            // Set aside at once, so that a home full of other sessions'
            // sub-agents is not held open together even for one pass. One
            // whose session is itself followed later is proven then.
            if let Some(parent) = source_proof.parent_session_id.as_ref().filter(|parent| {
                waits_for_its_parent(&agent)
                    && !family.contains(*parent)
                    && !candidates.iter().any(|(_, id, _): &(_, String, _)| id == *parent)
            }) {
                if let Some(waiting) = WaitingSubagent::of(&session_file, &source_proof, parent) {
                    waiting_subagents.insert(session_file, waiting);
                    continue;
                }
            }
            observed_pending_sources.insert(session_file.clone());
            if !native_session_candidate_is_stable(
                &mut pending_sources,
                &session_file,
                &source_proof,
            ) {
                unstable_candidate_paths.insert(session_file.clone());
                debug!(
                    ?agent,
                    session_file = %session_file.display(),
                    session_id,
                    "recorder session watcher: waiting for native source identity to stabilize"
                );
            }
            candidates.push((session_file, session_id, source_proof));
        }
        // Stability is consecutive: a source that disappears or temporarily
        // ceases to satisfy launch ownership must start the proof again.
        pending_sources.retain(|path, _| observed_pending_sources.contains(path));

        // Rule 3: a new main session another process runs is that process's,
        // never this launch's second session; one no session map names is
        // followed only by a first recording still alone on its tuple. Both
        // are left out of the set below, so neither makes discovery
        // ambiguous or stops forwarding. A sub-agent's session joins its
        // family by lineage, as before.
        let mut attributed = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let (session_file, session_id, proof) = &candidate;
            if proof.parent_session_id.is_some() {
                attributed.push(candidate);
                continue;
            }
            let attribution =
                attributor.attribute(session_file, session_id, &mut || plan.other_recordings());
            let reason = plan.attribution_reason(attribution, session_file);
            let follow = reason.followed();
            unsettled |= !follow && attribution != SessionAttribution::Another;
            if follow {
                // Logged when its watcher starts: an ambiguity can still
                // keep it waiting.
                followed_reasons.insert(session_file.clone(), reason);
                attributed.push(candidate);
            } else {
                if refused_reasons.insert(session_file.clone(), reason) != Some(reason) {
                    plan.attribution.push(AttributionRecord::new(session_id, session_file, reason));
                }
                if !not_followed.insert(session_file.clone()) {
                    continue;
                }
                info!(
                    ?agent,
                    session_file = %session_file.display(),
                    session_id,
                    ?attribution,
                    has_session_map = attributor.has_map(),
                    "recorder session watcher: not following a native session of this \
                     workspace that is not this recording's child's"
                );
            }
        }
        let candidates = attributed;

        let candidate_lineage = candidates
            .iter()
            .map(|(_, session_id, proof)| (session_id.clone(), proof.parent_session_id.clone()))
            .collect::<Vec<_>>();
        let mut selected = Vec::new();
        let mut remaining = candidates;
        let mut accepted_session_ids = watched_sources
            .values()
            .map(|proof| proof.session_id.clone())
            .collect::<HashSet<_>>();

        if let Some(pinned) = pinned_session_id.clone() {
            // A new lineage root is a second independent native session even
            // when it copies the pinned session ID. Only an ownership-proven
            // child whose declared parent is already in the accepted family
            // may add another source file after pinning, and the session the
            // agent goes on in after `/clear` (#682): a new root the registry
            // entry of the Claude Code process that runs the pinned session
            // (the recorded agent or one it started) now names, that process
            // still live. While such a registration is known, a new root it
            // does not name waits up to SUCCESSOR_PROOF_GRACE, never
            // forwarded, and then fails closed; without one, and once the
            // agent has exited, a new root fails closed at once, as before.
            if registration.is_none() {
                registration = pinned_session_registration(
                    &agent,
                    plan.agent_pid,
                    &watched_sources,
                    &pinned,
                    &mut next_registration_lookup,
                    &mut registry,
                    &mut registration_lookup_deferred,
                );
                registration_looked_up_for = Some(pinned.clone());
            }
            let current = registration
                .as_ref()
                .and_then(|registration| registry.current_session_id(registration));
            let mut successor = None;
            let mut unproven = Vec::new();
            for (index, (session_file, session_id, proof)) in remaining.iter().enumerate() {
                if proof.parent_session_id.is_some() {
                    continue;
                }
                if successor.is_none()
                    && current.as_deref() == Some(session_id.as_str())
                    && !accepted_session_ids.contains(session_id)
                {
                    successor = Some(index);
                } else {
                    unproven.push(session_file.clone());
                }
            }
            unproven_roots.retain(|session_file, _| unproven.contains(session_file));
            let now = tokio::time::Instant::now();
            for session_file in &unproven {
                unproven_roots.entry(session_file.clone()).or_insert(now);
            }
            let expired = !unproven.is_empty()
                && (registration.is_none()
                    || drain_requested
                    || unproven_roots.values().any(|first_seen| {
                        now.duration_since(*first_seen) >= SUCCESSOR_PROOF_GRACE
                    }));
            if expired {
                warn!(
                    ?agent,
                    pinned_session_id = pinned,
                    candidate_lineage = ?candidate_lineage,
                    "recorder session watcher: a second launch-valid native session appeared; failing closed"
                );
                fail_closed.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break;
            }
            if let Some(index) = successor {
                awaiting_stability |= unstable_candidate_paths.contains(&remaining[index].0);
                if !unstable_candidate_paths.contains(&remaining[index].0) {
                    let root = remaining.remove(index);
                    info!(
                        ?agent,
                        previous_session_id = pinned,
                        session_id = root.1,
                        "recorder session watcher: the agent goes on in a new session (its registration names it); following it"
                    );
                    accepted_session_ids.insert(root.1.clone());
                    pinned_session_id = Some(root.1.clone());
                    selected.push(root);
                }
            }
        } else if !remaining.is_empty() {
            let root_indices = remaining
                .iter()
                .enumerate()
                .filter_map(|(index, (_, _, proof))| {
                    proof.parent_session_id.is_none().then_some(index)
                })
                .collect::<Vec<_>>();
            if root_indices.len() > 1 || (root_indices.is_empty() && !waits_for_its_parent(&agent))
            {
                warn!(
                    ?agent,
                    candidate_lineage = ?candidate_lineage,
                    "recorder session watcher: native session ownership is ambiguous; waiting without forwarding"
                );
                if drain_requested {
                    break;
                }
                // Nothing is selected; the pass ends and waits like any other.
                unsettled = true;
            } else if let Some(&root_index) = root_indices.first() {
                // (None: only sub-agents of sessions not followed.)
                awaiting_stability |= unstable_candidate_paths.contains(&remaining[root_index].0);
                if !unstable_candidate_paths.contains(&remaining[root_index].0) {
                    let root = remaining.remove(root_index);
                    accepted_session_ids.insert(root.1.clone());
                    selected.push(root);
                }
            }
        }

        // Resolve descendants in lineage order. A grandchild can appear in the
        // same scan as its parent, so repeat until no additional candidate is
        // connected to the accepted family. Unresolved children remain
        // unobserved and can be reconsidered on the next bounded scan.
        loop {
            let Some(index) = remaining.iter().position(|(path, _, proof)| {
                !unstable_candidate_paths.contains(path)
                    && proof
                        .parent_session_id
                        .as_ref()
                        .is_some_and(|parent| accepted_session_ids.contains(parent))
            }) else {
                break;
            };
            let child = remaining.remove(index);
            accepted_session_ids.insert(child.1.clone());
            selected.push(child);
        }
        // A sub-agent of a session that is neither followed nor a candidate
        // waits for it without being held open or read again. Only an
        // append-only transcript does, whose first records declare its
        // lineage for good (as for a settled rejection).
        if waits_for_its_parent(&agent) {
            let candidate_roots = remaining
                .iter()
                .filter(|(_, _, proof)| proof.parent_session_id.is_none())
                .map(|(_, session_id, _)| session_id.clone())
                .collect::<HashSet<_>>();
            remaining.retain(|(path, _, proof)| {
                let Some(parent) = &proof.parent_session_id else {
                    return true;
                };
                if accepted_session_ids.contains(parent) || candidate_roots.contains(parent) {
                    return true;
                }
                let Some(waiting) = WaitingSubagent::of(path, proof, parent) else {
                    return true;
                };
                pending_sources.remove(path);
                waiting_subagents.insert(path.clone(), waiting);
                false
            });
        }
        // A child of the accepted family still proving its identity stable.
        awaiting_stability |= remaining.iter().any(|(path, _, proof)| {
            unstable_candidate_paths.contains(path)
                && proof
                    .parent_session_id
                    .as_ref()
                    .is_some_and(|parent| accepted_session_ids.contains(parent))
        });

        for (session_file, session_id, source_proof) in selected {
            if source_proof.parent_session_id.as_ref().is_some_and(|parent| {
                !watched_sources.values().any(|proof| &proof.session_id == parent)
                    && pinned_session_id.as_ref() != Some(parent)
            }) {
                // The parent watcher failed to start. Do not allow a child to
                // become the family root merely because it was preselected.
                continue;
            }
            let Some(mut watcher) =
                make_watcher(&agent, session_file.clone(), &session_id, &mut tails)
            else {
                continue;
            };
            info!(
                ?agent,
                session_file = %session_file.display(),
                "recorder session watcher: found native session file, starting watcher"
            );
            if agent == AgentType::AntiGravity
                && crate::agy_session::source::is_lossy_transcript_path(&session_file)
            {
                warn!(
                    session_file = %session_file.display(),
                    "recorder session watcher: discovery found no regular transcript_full.jsonl \
                     (absent, or a symlink the scan refuses), so the recording uses the lossy \
                     transcript.jsonl; it elides long fields (listed in truncated_fields)"
                );
            }
            // `start_from_end = false`: also process entries already written
            // before we discovered the file (the agent may finish a short turn
            // before the recorder's poll notices the file).
            let rx = match watcher.start(false).await {
                Ok(rx) => rx,
                Err(e) => {
                    warn!(
                        ?agent,
                        error = %e,
                        session_file = %session_file.display(),
                        "recorder session watcher: failed to start watcher"
                    );
                    continue;
                }
            };
            pending_sources.remove(&session_file);
            // A fork's transcript holds the copied history of the session it
            // forks, which this recording never saw (the fork's own records
            // are all it forwards). As for a native session resumed in place,
            // it is left out of the ledger, so `ah session import --upload`
            // still uploads it whole (`specs/Fleet-Session-Archive.md` §3
            // "Exclusions"): a duplicate at worst, never a loss.
            if source_proof.parent_session_id.is_none() {
                attribute_execution_transcript(
                    plan.ledger.as_ref(),
                    &agent,
                    &session_id,
                    &session_file,
                );
            }
            if source_proof.forked.is_none() {
                list_pinned_session(plan.ledger.as_ref(), &agent, &session_id, &session_file);
            } else {
                info!(
                    ?agent,
                    session_file = %session_file.display(),
                    fork_session_id = %session_id,
                    "recorder session watcher: following the fork's transcript from its own \
                     records; its copied history is not forwarded"
                );
            }
            if source_proof.parent_session_id.is_none() {
                // A sub-agent's transcript joins its session by lineage and
                // is not logged. A main one reached here only through rule
                // 3's verdict; the session the agent goes on in after
                // `/clear` is the recording's own if it ever lacks one.
                let reason =
                    followed_reasons.remove(&session_file).unwrap_or(AttributionReason::Own);
                plan.attribution
                    .push(AttributionRecord::new(&session_id, &session_file, reason));
            }
            pinned_session_id.get_or_insert_with(|| session_id.clone());
            let session_file_for_forwarder = session_file.clone();
            let tail_nudger = tails.nudger_of(&session_file);
            watched_sources.insert(session_file, source_proof.clone());
            let tx = tx.clone();
            let stop = stop.clone();
            let attention_rx = attention.subscribe();
            let wakeups = Arc::clone(&forwarder_wakeups);
            let failed_notice = Arc::clone(&failed_notice);
            let ownership_locks = Arc::clone(&plan.ownership_locks);
            let fail_closed = Arc::clone(&fail_closed);
            let agent_for_forwarder = agent.clone();
            let expected_cwd = plan.expected_cwd.clone();
            let launch_started_at = plan.launch_started_at;
            let main_followed = source_proof
                .parent_session_id
                .is_none()
                .then(|| plan.main_transcript_followed());
            let fork_history = source_proof
                .forked
                .as_ref()
                .map(|_| ForkHistorySkip::new(plan.launch_started_at));
            forwarders.push(tokio::spawn(async move {
                forward_events(
                    watcher,
                    rx,
                    tx,
                    NativeSessionForwardContext {
                        stop,
                        attention: attention_rx,
                        tail_nudger,
                        wakeups,
                        failed_notice,
                        session_file: session_file_for_forwarder,
                        agent: agent_for_forwarder,
                        expected_cwd,
                        launch_started_at,
                        source_proof,
                        ownership_locks,
                        fail_closed,
                        main_followed,
                        fork_history,
                    },
                )
                .await;
            }));
        }

        // A waiting sub-agent whose session was followed in this pass is
        // proven in the next ones.
        let family = session_ids_of(&watched_sources);
        let subagent_due = waiting_subagents
            .values()
            .any(|waiting| family.contains(&waiting.parent_session_id));
        awaiting_stability |= subagent_due;

        // The process that runs the session just pinned, read now: its entry
        // names another session once the agent goes on in one (`/clear`).
        if registration.is_none() {
            if let Some(pinned) = pinned_session_id.as_deref() {
                // Once a pass has looked the session up, a second look in the
                // same pass would only be deferred, and would owe a pass for
                // nothing.
                if registration_looked_up_for.as_deref() != Some(pinned) {
                    registration = pinned_session_registration(
                        &agent,
                        plan.agent_pid,
                        &watched_sources,
                        pinned,
                        &mut next_registration_lookup,
                        &mut registry,
                        &mut registration_lookup_deferred,
                    );
                }
            }
        }
        stats.registry_entries_read.store(registry.files_read(), Ordering::Relaxed);

        // The recorded child has exited. The scan above is deliberately still
        // performed once so a file created between the previous poll and exit
        // is discovered. A source first seen during that final scan receives a
        // bounded extra pass so the consecutive identity proof remains valid,
        // then each watcher drains its post-exit source state.
        if drain_requested {
            let started = *drain_discovery_started_at.get_or_insert_with(tokio::time::Instant::now);
            if (!pending_sources.is_empty() || subagent_due)
                && started.elapsed() < SOURCE_STABILITY_DRAIN_TIMEOUT
            {
                tokio::time::sleep(DISCOVERY_POLL_INTERVAL).await;
                continue;
            }
            break;
        }
        drain_discovery_started_at = None;

        if pinned_session_id.is_some() {
            pinned_at.get_or_insert(pass_started_at);
        }
        // Unsettled candidates are looked at again after 1 s, then 2 s,
        // 4 s, ... up to the safety rescan; a change starts that over.
        unsettled_recheck = if unsettled {
            match unsettled_recheck {
                Some((at, wait)) if woken_by.is_none() && pass_started_at >= at => {
                    let wait = (wait * 2).min(DISCOVERY_SAFETY_RESCAN_INTERVAL);
                    Some((pass_started_at + wait, wait))
                }
                Some(recheck) if woken_by.is_none() => Some(recheck),
                _ => Some((
                    pass_started_at + DISCOVERY_UNSETTLED_FIRST_RECHECK,
                    DISCOVERY_UNSETTLED_FIRST_RECHECK,
                )),
            }
        } else {
            None
        };
        let registration_needed = agent == AgentType::ClaudeCode
            && plan.agent_pid.is_some()
            && pinned_session_id.is_some()
            && registration.is_none();
        // The deadlines the state sets: a candidate's identity proof that
        // needs a consecutive pass, a new root waiting for its registration
        // (both bounded), a registry lookup that was deferred, unsettled
        // candidates, the lease refresh, and the safety rescan.
        let mut due = (pass_started_at + DISCOVERY_SAFETY_RESCAN_INTERVAL)
            .min(leases_refreshed_at + OWNERSHIP_LEASE_REFRESH_INTERVAL);
        if awaiting_stability || !unproven_roots.is_empty() {
            due = due.min(pass_started_at + DISCOVERY_POLL_INTERVAL);
        }
        if registration.is_none() && registration_lookup_deferred {
            due = due.min(next_registration_lookup);
        }
        // A registry no watch reports (a symlink, no watcher): its entry is
        // looked up on the lookup interval for a while after the pin.
        if registration_needed
            && pinned_at.is_some_and(|at| at.elapsed() < REGISTRATION_UNWATCHED_LOOKUP_WINDOW)
            && side_dirs
                .iter()
                .any(|(dir, kind)| *kind == SideDirKind::SessionMap && !wake.watches(dir))
        {
            due = due.min(next_registration_lookup.max(pass_started_at + DISCOVERY_POLL_INTERVAL));
        }
        if let Some((at, _)) = unsettled_recheck {
            due = due.min(at);
        }
        // The session map must be seen while a short run lives (rule 3).
        // The registry is looked at between passes, below; an open
        // descriptor only by a pass, which a companion recording needs to
        // follow its child's session at all.
        let short_run_unmapped = attributor.map() == Some(NativeSessionProcessMap::OpenDescriptor)
            && pinned_session_id.is_none()
            && plan.needs_the_session_map();
        // On the timer: the next attempt to watch, and the next pass, later
        // each time no file this recording may follow changed. One it follows
        // already needs its reader, not a pass.
        if let Some(retry_at) = wake.retry_at() {
            let candidates = file_stamps(&agent, remaining.iter().map(|(path, _, _)| path));
            short_run_awaited_since = short_run_unmapped
                .then(|| short_run_awaited_since.unwrap_or_else(tokio::time::Instant::now));
            timer_pause = next_timer_pause(
                timer_pause,
                candidates_seen.as_ref() != Some(&candidates),
                short_run_awaited_since.map(|since| since.elapsed()),
            );
            candidates_seen = Some(candidates);
            // From the pass's end: one that takes longer than the pause (a
            // large store on a slow disk) is not followed by the next at once.
            due = due.min(retry_at).min(tokio::time::Instant::now() + timer_pause);
        } else {
            timer_pause = DISCOVERY_POLL_INTERVAL;
            candidates_seen = None;
            short_run_awaited_since = None;
        }
        if let Some(at) = confirm_walk_at {
            due = due.min(at);
        }
        let side_maps = side_dirs
            .iter()
            .filter(|(_, kind)| *kind == SideDirKind::SessionMap)
            .map(|(dir, _)| dir.as_path())
            .collect::<Vec<_>>();
        // Once the session is pinned and nothing waits to be proven, a write
        // to a shared store that leaves its session rows as they were (another
        // session's message) is no pass: the store's cursor is looked at
        // instead, at most once per poll interval.
        let store_cursor_gate = pinned_session_id.is_some()
            && !unsettled
            && unproven_paths.is_empty()
            && !awaiting_stability;
        let mut looked_at = pass_started_at;
        // On the timer nothing reports what the followed files gain: they are
        // looked at between two passes, one `stat` each, and the reader of one
        // that changed is told.
        // Nothing reports a new session either: the directories
        // this launch's sessions are created in are looked at between two
        // passes, one `stat` each. Nor a new entry of the session map, and a
        // short run's lives only while the run does: between two passes its
        // directory's time is looked at, and its entries are read for as long
        // as SESSION_MAP_SETTLES after it moved (an entry is created, then
        // written).
        let look_between_passes = wake.polling()
            && !(own_dirs.is_empty() && side_maps.is_empty() && watched_sources.is_empty());
        woken_by = loop {
            let wait_until = if look_between_passes {
                due.min(tokio::time::Instant::now() + DISCOVERY_POLL_INTERVAL)
            } else {
                due
            };
            let woken = wait_for_next_discovery_pass(
                &mut wake,
                looked_at,
                wait_until,
                &notices,
                || {
                    let interrupted = stop.load(Ordering::Relaxed)
                        || tx.is_closed()
                        || fail_closed.load(Ordering::Relaxed);
                    if interrupted {
                        attention.raise();
                    }
                    interrupted
                },
                |changes| {
                    tails.route(changes);
                    native_files.note(changes);
                    // An entry a change names is read again even when its size
                    // and times look unchanged (a rewrite within one timestamp
                    // tick).
                    for path in changes.paths.keys() {
                        if side_maps.iter().any(|map| path.starts_with(map)) {
                            registry.forget(path);
                        }
                    }
                },
                |path| {
                    discovery_interest(
                        path,
                        &DiscoveryState {
                            agent: &agent,
                            plan: &plan,
                            side_dirs: &side_dirs,
                            watched_sources: &watched_sources,
                            settled_rejections: &settled_rejections,
                            waiting_subagents: &waiting_subagents,
                            pinned: pinned_session_id.is_some(),
                            registration_needed,
                            unsettled,
                            unproven: !unproven_paths.is_empty(),
                        },
                    )
                },
            )
            .await;
            if look_between_passes
                && woken.is_none()
                && tokio::time::Instant::now() < due
                && !stop.load(Ordering::Relaxed)
                && !tx.is_closed()
                && !fail_closed.load(Ordering::Relaxed)
                && !wake.has_failed()
            {
                let followed = watched_sources
                    .keys()
                    .map(|path| (path.clone(), followed_stamp(&agent, path)))
                    .collect::<HashMap<_, _>>();
                for (path, stamp) in &followed {
                    if followed_seen.get(path) != Some(stamp) {
                        tails.nudge(path);
                    }
                }
                followed_seen = followed;
                if own_dir_stamps.as_ref() != Some(&directory_stamps(&own_dirs)) {
                    // A new session of this workspace: a pass, now.
                    break None;
                }
                let stamps = directory_stamps(&side_maps);
                if map_stamps != stamps {
                    map_stamps = stamps;
                    maps_moved_at = Some(tokio::time::Instant::now());
                }
                if maps_moved_at.is_some_and(|at| at.elapsed() < SESSION_MAP_SETTLES) {
                    attributor.observe(&plan.roots, &mut registry);
                }
                continue;
            }
            if store_cursor_gate && store_cursors.unchanged(woken.as_deref(), &agent) {
                stats.store_writes_passed_over.fetch_add(1, Ordering::Relaxed);
                looked_at = tokio::time::Instant::now();
                continue;
            }
            break woken;
        };
    }

    // A watcher that failed closed no longer follows the agent's main
    // transcript, whatever it followed before: the recorder's state feed then
    // stops reporting the task ledger's last counts (Session-Activity-States.md
    // T0). Its forwarders clear the flag too, for a source they fail closed.
    if fail_closed.load(Ordering::Relaxed) {
        plan.main_followed.store(false, Ordering::Relaxed);
    }
    // However discovery ended, the forwarders look at the flags now.
    attention.raise();
    for forwarder in forwarders {
        if let Err(error) = forwarder.await {
            warn!(?agent, %error, "recorder session watcher forwarder task failed");
        }
    }
}

/// Start following the session a launch continues
/// ([`resumed_session_of_launch`]): a Codex rollout from its pre-launch
/// length, its header (which that length skips) sent first; an OpenCode
/// session from the launch's start, the watcher sending its header. `None`
/// when the watcher cannot start or the header cannot be sent.
async fn start_resumed_session(
    agent: &AgentType,
    session: ResumedSession,
    launch_started_at: SystemTime,
    tx: &mpsc::Sender<SessionFileEvent>,
    tails: &mut TailNudges,
) -> Option<(
    PathBuf,
    NativeSessionSourceProof,
    Box<dyn SessionFileWatcher>,
    mpsc::Receiver<SessionFileEvent>,
)> {
    match session {
        ResumedSession::Rollout {
            path,
            session_id,
            identity,
            created,
            start_offset,
            inode_pin,
        } => {
            let mut watcher = make_watcher(agent, path.clone(), &session_id, tails)?;
            let rx = match watcher
                .start_at(crate::session_watchers::WatchStart::Offset(start_offset))
                .await
            {
                Ok(rx) => rx,
                Err(error) => {
                    warn!(
                        ?agent,
                        %error,
                        session_file = %path.display(),
                        "recorder session watcher: failed to follow the continued session"
                    );
                    return None;
                }
            };
            if let Some(header) = codex_rollout_header(&path) {
                tx.send(header).await.ok()?;
            }
            Some((
                path,
                NativeSessionSourceProof {
                    session_id,
                    parent_session_id: None,
                    identity,
                    created,
                    _inode_pin: inode_pin,
                    resumed_from: Some(start_offset),
                    resumed_store: false,
                    forked: None,
                },
                watcher,
                rx,
            ))
        }
        ResumedSession::OpenCode {
            path,
            session_id,
            identity,
        } => {
            let mut watcher: Box<dyn SessionFileWatcher> = Box::new(
                OpenCodeSessionWatcher::new_pinned(path.clone(), session_id.clone())
                    .with_history_before(launch_started_at),
            );
            // Nudged like every other followed source (`make_watcher`), so
            // the continued store is not polled every 50 ms while the agent
            // waits for input.
            watcher.set_tail_wake(tails.wake_for(&path));
            let rx = match watcher.start(false).await {
                Ok(rx) => rx,
                Err(error) => {
                    warn!(
                        ?agent,
                        %error,
                        session_file = %path.display(),
                        "recorder session watcher: failed to follow the continued session"
                    );
                    return None;
                }
            };
            Some((
                path,
                NativeSessionSourceProof {
                    session_id,
                    parent_session_id: None,
                    identity,
                    created: None,
                    _inode_pin: None,
                    resumed_from: None,
                    resumed_store: true,
                    forked: None,
                },
                watcher,
                rx,
            ))
        }
    }
}

struct NativeSessionForwardContext {
    stop: Arc<AtomicBool>,
    /// Raised by discovery once `stop` or `fail_closed` is set
    /// ([`ForwarderAttention`]).
    attention: tokio::sync::watch::Receiver<bool>,
    /// What wakes the watcher at the end of its file, nudged on every tick
    /// of a drain so that the watcher reads what the agent wrote last.
    tail_nudger: Option<TailNudger>,
    /// Counts this forwarder's clock ticks ([`DiscoveryStats::forwarder_wakeups`]).
    wakeups: Arc<AtomicU64>,
    /// Notified when this forwarder fails the source closed, so that
    /// discovery learns it at once ([`DiscoveryNotices`]).
    failed_notice: Arc<tokio::sync::Notify>,
    session_file: PathBuf,
    agent: AgentType,
    expected_cwd: PathBuf,
    launch_started_at: SystemTime,
    source_proof: NativeSessionSourceProof,
    ownership_locks: Arc<Vec<NativeSessionOwnershipLease>>,
    fail_closed: Arc<AtomicBool>,
    /// For a main transcript (not a sub-agent's): the plan's
    /// [`NativeSessionWatchPlan::main_transcript_followed`], set once this
    /// source has been read to its end and every event forwarded received.
    main_followed: Option<Arc<AtomicBool>>,
    /// For the transcript of the fork the launch named: what keeps the
    /// copied history out of the forwarded events.
    fork_history: Option<ForkHistorySkip>,
}

/// Keeps the copied history out of what a fork's transcript forwards
/// (`specs/AHR-Event-Fusion.md` rule 4, the fork exception: "the copied
/// history is skipped").
///
/// A fork's transcript opens with the history of the session it forks,
/// copied with that history's own record times, all before the launch; the
/// fork's own records follow, written by the child, all after it. So an
/// event is the fork's own when its record is stamped at or after the
/// launch, and history when stamped before it. A record that carries no time
/// (a metadata row) is the fork's own once a stamped own record has been
/// seen, and history before that: in file order, forwarding starts at the
/// first record stamped at or after the launch.
///
/// Why the record's time, and not "everything after the copied prefix" as a
/// byte offset: the prefix's end is not known when the transcript is found
/// (the fork may still be writing its copy, or have written none of its own
/// records yet), and Claude Code's watcher releases a turn's records in
/// causal rather than file order (its parent-chain gate), so the first own
/// event to arrive need not be at the lowest own offset. Each record's own
/// time classifies it wherever it arrives.
///
/// Why the launch time itself (to the millisecond), without the tolerance the
/// ownership proofs allow: Claude Code stamps records to the millisecond from
/// the clock the launch time was read from, and the child writes nothing before it is
/// spawned, after the launch time was taken. The baseline's last fed turn
/// can end a moment before the fork is launched, and a copied fed reply let
/// through by a tolerance would be read as the fork's reply
/// (`specs/Manager-Agent.md`, "a fork's session events hold only its own
/// turn").
#[derive(Debug)]
struct ForkHistorySkip {
    /// The launch's start: a record stamped earlier is copied history.
    own_records_from: SystemTime,
    /// Set once a record stamped at or after `own_records_from` was seen.
    own_record_seen: AtomicBool,
}

impl ForkHistorySkip {
    /// The skip for a fork launched at `launch_started_at`. The bound is
    /// taken to the whole millisecond, the precision Claude Code stamps its
    /// records with (and [`timestamp_from_json_value`] reads them at): a
    /// record the child writes in the launch's own millisecond is stamped
    /// with that millisecond, which would otherwise read as earlier than the
    /// launch.
    fn new(launch_started_at: SystemTime) -> Self {
        let own_records_from = launch_started_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok())
            .and_then(|millis| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
            .unwrap_or(launch_started_at);
        Self {
            own_records_from,
            own_record_seen: AtomicBool::new(false),
        }
    }

    /// Whether `event` belongs to the fork's own records rather than to the
    /// copied history.
    fn is_own(&self, event: &SessionFileEvent) -> bool {
        match native_event_record_time(event) {
            Some(stamped) => {
                let own = stamped >= self.own_records_from;
                if own {
                    self.own_record_seen.store(true, Ordering::Relaxed);
                }
                own
            }
            None => self.own_record_seen.load(Ordering::Relaxed),
        }
    }
}

/// The time the native record behind `event` declares (its raw line's
/// `timestamp`, or the other spellings [`declared_json_timestamp`] reads), or
/// `None` when it carries none or its raw line was not kept.
fn native_event_record_time(event: &SessionFileEvent) -> Option<SystemTime> {
    let record: serde_json::Value = serde_json::from_str(event.raw_json.as_deref()?).ok()?;
    declared_json_timestamp(&record)
}

/// How a forwarder's read loop ended.
enum ForwardEnd {
    /// The recording was stopped and the watcher has read its source to the
    /// end, or ran out of time doing so: stop it and forward what it still
    /// yields.
    Drain,
    /// The watcher's channel closed, the recorder's receiver is gone, or the
    /// source failed closed: nothing more may or can be forwarded.
    Abandon,
}

async fn forward_events(
    mut watcher: Box<dyn SessionFileWatcher>,
    mut rx: mpsc::Receiver<SessionFileEvent>,
    tx: mpsc::Sender<SessionFileEvent>,
    context: NativeSessionForwardContext,
) {
    let mut drain_started_at = None;
    let mut attention = context.attention.clone();
    // Once discovery is gone nothing raises the attention: the clock looks
    // at the flags instead.
    let mut attention_open = true;
    let end = loop {
        // The clock is needed only for what no event or word from discovery
        // announces: the main transcript read to its end, a drain's progress.
        let ticking = !attention_open
            || context.stop.load(Ordering::Relaxed)
            || context
                .main_followed
                .as_ref()
                .is_some_and(|followed| !followed.load(Ordering::Relaxed));
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Some(ev) => {
                        if !forward_event(&tx, &context, ev).await {
                            break ForwardEnd::Abandon;
                        }
                        continue;
                    }
                    None => break ForwardEnd::Abandon,
                }
            }
            changed = attention.changed(), if attention_open => {
                if changed.is_err() {
                    attention_open = false;
                }
            }
            () = tx.closed() => break ForwardEnd::Abandon,
            () = tokio::time::sleep(FORWARDER_TICK), if ticking => {
                context.wakeups.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Followed once read to its end with every event the watcher
        // released forwarded (its own channel empty) and received
        // (the recorder's empty): no line read so far reaches the
        // recorder after it marks the ledger's classes known.
        if let Some(followed) = &context.main_followed {
            // Never once the source failed closed: it is no longer followed,
            // and the flag is cleared below as forwarding ends.
            if !followed.load(Ordering::Relaxed)
                && !context.fail_closed.load(Ordering::Relaxed)
                && watcher.is_caught_up()
                && rx.is_empty()
                && tx.capacity() == tx.max_capacity()
            {
                followed.store(true, Ordering::Relaxed);
            }
        }
        if context.fail_closed.load(Ordering::Relaxed) || tx.is_closed() {
            break ForwardEnd::Abandon;
        }
        if context.stop.load(Ordering::Relaxed) {
            // The agent's last writes may not have been reported
            // yet: the watcher looks on every tick, as it polled.
            if let Some(nudger) = &context.tail_nudger {
                nudger.nudge();
            }
            let started = *drain_started_at.get_or_insert_with(tokio::time::Instant::now);
            let elapsed = started.elapsed();
            // The end of the input, not `is_caught_up`: the records
            // Claude Code's causal gate still holds are released by
            // stopping the watcher, below, not by waiting for its
            // clock, and a record the agent never completed (a last
            // line without its newline, an unfinished OpenCode part)
            // will not complete now that the session has ended.
            if elapsed >= WATCHER_DRAIN_MINIMUM && watcher.has_read_to_end() {
                break ForwardEnd::Drain;
            }
            if elapsed >= WATCHER_DRAIN_TIMEOUT {
                warn!(
                    agent = ?context.agent,
                    session_file = %context.session_file.display(),
                    "recorder session watcher timed out draining native source"
                );
                break ForwardEnd::Drain;
            }
        }
    };
    // Keep the exclusive source leases alive until the watcher is stopped.
    let _ownership_locks = &context.ownership_locks;
    match end {
        ForwardEnd::Drain => match stop_and_drain(watcher.as_mut(), &mut rx).await {
            Ok(released) => {
                for ev in released {
                    if !forward_event(&tx, &context, ev).await {
                        break;
                    }
                }
            }
            Err(error) => warn!(
                agent = ?context.agent,
                session_file = %context.session_file.display(),
                %error,
                "recorder session watcher failed to stop; its held records are lost"
            ),
        },
        ForwardEnd::Abandon => {
            // A source failed closed is no longer followed (T0); one abandoned
            // because the recorder is gone has no one left to tell.
            if context.fail_closed.load(Ordering::Relaxed) {
                if let Some(followed) = &context.main_followed {
                    followed.store(false, Ordering::Relaxed);
                }
            }
            let _ = watcher.stop().await;
        }
    }
}

/// Forward one watcher event to the recorder, after checking that the source
/// still belongs to this launch. Returns `false` when forwarding must end: the
/// source failed closed (here or in another forwarder), or the recorder's
/// receiver is gone.
async fn forward_event(
    tx: &mpsc::Sender<SessionFileEvent>,
    context: &NativeSessionForwardContext,
    ev: SessionFileEvent,
) -> bool {
    if context.fail_closed.load(Ordering::Relaxed) {
        return false;
    }
    if !context.source_proof.still_matches(
        &context.session_file,
        &context.agent,
        &context.expected_cwd,
        context.launch_started_at,
    ) {
        warn!(
            agent = ?context.agent,
            session_file = %context.session_file.display(),
            "recorder session watcher: source ownership changed; stopping forwarder"
        );
        context.fail_closed.store(true, Ordering::Relaxed);
        context.stop.store(true, Ordering::Relaxed);
        context.failed_notice.notify_one();
        return false;
    }
    // A resumed transcript's history, everything before the length it had when
    // the launch was prepared, is never this launch's to forward. A watcher
    // only reaches it again when the file was rewritten or truncated, which
    // the identity and length checks above refuse first; this is the last
    // gate, and it fails the whole source closed.
    if let Some(start_offset) = context.source_proof.resumed_from {
        if ev.file_offset < start_offset {
            warn!(
                agent = ?context.agent,
                session_file = %context.session_file.display(),
                file_offset = ev.file_offset,
                start_offset,
                "recorder session watcher: an event of the resumed session's history reached the \
                 forwarder; failing closed"
            );
            context.fail_closed.store(true, Ordering::Relaxed);
            context.stop.store(true, Ordering::Relaxed);
            context.failed_notice.notify_one();
            return false;
        }
    }
    // A fork's copied history is not this launch's to forward, though it is
    // no sign that the source changed hands: it is dropped, and forwarding
    // goes on.
    if context.fork_history.as_ref().is_some_and(|skip| !skip.is_own(&ev)) {
        return true;
    }
    if context.fail_closed.load(Ordering::Relaxed) {
        return false;
    }
    tx.send(ev).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_watchers::SessionEntryType;
    use anyhow::{Context, Result};

    struct RecorderIngestTestLog {
        path: PathBuf,
    }

    impl RecorderIngestTestLog {
        fn new(test_name: &str) -> Result<Self> {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-ingest");
            std::fs::create_dir_all(&directory).with_context(|| {
                format!(
                    "create recorder-ingest log directory {}",
                    directory.display()
                )
            })?;
            let path = directory.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={test_name}\n"))
                .with_context(|| format!("initialize recorder-ingest log {}", path.display()))?;
            Ok(Self { path })
        }

        fn append(&self, line: impl AsRef<str>) -> Result<()> {
            use std::io::Write as _;

            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .with_context(|| format!("open recorder-ingest log {}", self.path.display()))?;
            writeln!(log, "{}", line.as_ref())
                .with_context(|| format!("append recorder-ingest log {}", self.path.display()))
        }

        fn failure_hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
        }
    }

    impl Drop for RecorderIngestTestLog {
        #[allow(clippy::disallowed_methods)] // Test output reports the full-log path and size.
        fn drop(&mut self) {
            println!("test log: {}", self.failure_hint());
        }
    }

    #[cfg(target_os = "linux")]
    fn open_descriptors_below(root: &Path) -> Result<Vec<PathBuf>> {
        let mut descriptors = Vec::new();
        for entry in std::fs::read_dir("/proc/self/fd").context("read /proc/self/fd")? {
            let entry = entry.context("read /proc/self/fd entry")?;
            let Ok(target) = std::fs::read_link(entry.path()) else {
                continue;
            };
            if target.starts_with(root) {
                descriptors.push(target);
            }
        }
        descriptors.sort();
        Ok(descriptors)
    }

    fn codex_user_message(content: &str) -> String {
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": content }]
            }
        })
        .to_string()
            + "\n"
    }

    fn codex_session(cwd: &Path, content: &str) -> String {
        codex_session_with_lineage(cwd, &uuid::Uuid::new_v4().to_string(), None, content)
    }

    fn codex_session_with_lineage(
        cwd: &Path,
        session_id: &str,
        parent_session_id: Option<&str>,
        content: &str,
    ) -> String {
        let source = parent_session_id.map_or_else(
            || serde_json::Value::String("exec".to_owned()),
            |parent| {
                serde_json::json!({
                    "subagent": {
                        "thread_spawn": {
                            "parent_thread_id": parent,
                            "depth": 1
                        }
                    }
                })
            },
        );
        serde_json::json!({
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "type": "session_meta",
            "payload": {
                "id": session_id,
                "cwd": cwd,
                "originator": "recorder-isolation-test",
                "source": source
            }
        })
        .to_string()
            + "\n"
            + &codex_user_message(content)
    }

    fn codex_metadata(cwd: &Path, session_id: &str, timestamp: SystemTime) -> String {
        serde_json::json!({
            "timestamp": chrono::DateTime::<chrono::Utc>::from(timestamp).to_rfc3339(),
            "type": "session_meta",
            "payload": {
                "meta": {
                    "id": session_id,
                    "cwd": cwd,
                    "originator": "recorder-isolation-test"
                }
            }
        })
        .to_string()
            + "\n"
    }

    fn claude_user_message(cwd: &Path, content: &str) -> String {
        claude_user_message_with_lineage(
            cwd,
            &uuid::Uuid::new_v4().to_string(),
            false,
            None,
            content,
        )
    }

    fn claude_user_message_with_lineage(
        cwd: &Path,
        session_id: &str,
        is_sidechain: bool,
        agent_id: Option<&str>,
        content: &str,
    ) -> String {
        serde_json::json!({
            "parentUuid": null,
            "isSidechain": is_sidechain,
            "userType": "external",
            "cwd": cwd,
            "sessionId": session_id,
            "version": "test",
            "type": "user",
            "message": { "role": "user", "content": content },
            "uuid": uuid::Uuid::new_v4().to_string(),
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "agentId": agent_id,
        })
        .to_string()
            + "\n"
    }

    fn copilot_session(cwd: &Path, session_id: &str, user: &str, assistant: &str) -> String {
        let start_event_id = uuid::Uuid::new_v4().to_string();
        let user_event_id = uuid::Uuid::new_v4().to_string();
        let assistant_event_id = uuid::Uuid::new_v4().to_string();
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        [
            serde_json::json!({
                "type": "session.start",
                "data": {
                    "sessionId": session_id,
                    "version": 1,
                    "producer": "copilot-agent",
                    "copilotVersion": "1.0.40",
                    "startTime": timestamp,
                    "context": {"cwd": cwd}
                },
                "id": start_event_id,
                "timestamp": timestamp,
                "parentId": null
            }),
            serde_json::json!({
                "type": "user.message",
                "data": {"content": user},
                "id": user_event_id,
                "timestamp": timestamp,
                "parentId": start_event_id
            }),
            serde_json::json!({
                "type": "assistant.message",
                "data": {
                    "messageId": "message-1",
                    "content": assistant
                },
                "id": assistant_event_id,
                "timestamp": timestamp,
                "parentId": user_event_id
            }),
        ]
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n"
    }

    /// Write the project registry and `.project_root` marker the way REAL
    /// Gemini writes them: both are keyed by `ProjectRegistry.normalizePath()`,
    /// which case-folds on Windows. `std::fs::canonicalize` would produce the `\\?\`
    /// verbatim spelling on Windows, which no Gemini build ever writes and which
    /// would make this fixture prove the wrong thing.
    fn write_gemini_project_state(home: &Path, workspace: &Path, slug: &str) -> Result<PathBuf> {
        let workspace_text = crate::gemini::gemini_project_key(workspace);
        let workspace_text = workspace_text.as_str();
        let project_dir = home.join(".gemini/tmp").join(slug);
        std::fs::create_dir_all(project_dir.join("chats"))
            .context("create Gemini fixture chats")?;
        std::fs::write(project_dir.join(".project_root"), workspace_text)
            .context("write Gemini fixture project marker")?;
        let registry_path = home.join(".gemini/projects.json");
        let mut registry = std::fs::read(&registry_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({"projects": {}}));
        registry["projects"][workspace_text] = serde_json::Value::String(slug.to_owned());
        std::fs::write(&registry_path, serde_json::to_vec(&registry)?)
            .context("write Gemini fixture project registry")?;
        Ok(project_dir)
    }

    fn write_gemini_session(
        project_dir: &Path,
        workspace: &Path,
        session_id: uuid::Uuid,
        user: &str,
        assistant: &str,
    ) -> Result<PathBuf> {
        // `projectHash` is `sha256(Storage.getProjectRoot())` over the
        // UN-normalized cwd — the real-cased path, NOT the case-folded registry
        // key and NOT the `\\?\` verbatim form. `dunce` keeps the ordinary
        // Windows spelling while still resolving symlinks for macOS.
        let workspace =
            dunce::canonicalize(workspace).context("canonicalize Gemini session workspace")?;
        let workspace_text = workspace.to_str().context("UTF-8 Gemini session workspace")?;
        let started_at = chrono::Utc::now();
        let session_path = project_dir.join("chats").join(format!(
            "session-{}-{}.jsonl",
            started_at.format("%Y-%m-%dT%H-%M"),
            &session_id.to_string()[..8]
        ));
        let timestamp = started_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let records = [
            serde_json::json!({
                "sessionId": session_id,
                "projectHash": format!("{:x}", Sha256::digest(workspace_text.as_bytes())),
                "startTime": timestamp,
                "lastUpdated": timestamp,
                "kind": "main"
            }),
            serde_json::json!({
                "id": uuid::Uuid::new_v4(),
                "timestamp": timestamp,
                "type": "user",
                "content": [{"text": user}]
            }),
            serde_json::json!({
                "id": uuid::Uuid::new_v4(),
                "timestamp": timestamp,
                "type": "gemini",
                "content": assistant,
                "thoughts": [],
                "tokens": {"input": 100, "output": 50, "total": 150},
                "model": "gemini-2.5-flash"
            }),
        ];
        let contents = records
            .into_iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&session_path, contents).context("write Gemini fixture session")?;
        Ok(session_path)
    }

    fn write_qwen_session(
        runtime_dir: &Path,
        workspace: &Path,
        session_id: uuid::Uuid,
        user: &str,
        assistant: &str,
    ) -> Result<PathBuf> {
        let workspace = workspace.canonicalize().context("canonicalize Qwen fixture workspace")?;
        let slug = qwen_project_slug(&workspace).context("derive Qwen fixture project slug")?;
        let chats_dir = runtime_dir.join("projects").join(slug).join("chats");
        std::fs::create_dir_all(&chats_dir).context("create Qwen fixture chats")?;
        let session_path = chats_dir.join(format!("{session_id}.jsonl"));
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let user_uuid = uuid::Uuid::new_v4();
        let telemetry_uuid = uuid::Uuid::new_v4();
        let attribution_uuid = uuid::Uuid::new_v4();
        let file_history_uuid = uuid::Uuid::new_v4();
        let records = [
            serde_json::json!({
                "uuid": user_uuid,
                "parentUuid": null,
                "sessionId": session_id,
                "timestamp": timestamp,
                "type": "user",
                "cwd": workspace,
                "version": "0.19.9",
                "message": {"role": "user", "parts": [{"text": user}]}
            }),
            serde_json::json!({
                "uuid": telemetry_uuid,
                "parentUuid": user_uuid,
                "sessionId": session_id,
                "timestamp": timestamp,
                "type": "system",
                "subtype": "ui_telemetry",
                "cwd": workspace,
                "version": "0.19.9",
                "systemPayload": {"uiEvent": {"type": "submit"}}
            }),
            serde_json::json!({
                "uuid": attribution_uuid,
                "parentUuid": telemetry_uuid,
                "sessionId": session_id,
                "timestamp": timestamp,
                "type": "system",
                "subtype": "attribution_snapshot",
                "cwd": workspace,
                "version": "0.19.9",
                "systemPayload": {"snapshot": {"promptCount": 1}}
            }),
            serde_json::json!({
                "uuid": file_history_uuid,
                "parentUuid": attribution_uuid,
                "sessionId": session_id,
                "timestamp": timestamp,
                "type": "system",
                "subtype": "file_history_snapshot",
                "cwd": workspace,
                "version": "0.19.9",
                "systemPayload": {"snapshots": [{"id": "initial"}]}
            }),
            serde_json::json!({
                "uuid": uuid::Uuid::new_v4(),
                "parentUuid": file_history_uuid,
                "sessionId": session_id,
                "timestamp": timestamp,
                "type": "assistant",
                "cwd": workspace,
                "version": "0.19.9",
                "model": "qwen3.5-plus",
                "message": {"role": "model", "parts": [{"text": assistant}]}
            }),
        ];
        let contents = records
            .into_iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&session_path, contents).context("write Qwen fixture session")?;
        Ok(session_path)
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_watch_root_prefers_codex_home() {
        let roots =
            native_session_watch_roots(&AgentType::Codex, &env(&[("CODEX_HOME", "/w/.codex")]));
        assert!(
            roots.contains(&PathBuf::from("/w/.codex/sessions")),
            "roots={roots:?}"
        );
    }

    /// OpenCode's watch root follows the child's `XDG_DATA_HOME` (on every
    /// platform, Windows included: OpenCode has no Windows data directory of
    /// its own), and a relative value, which OpenCode would resolve against
    /// its own working directory, falls back to the child's HOME instead of
    /// becoming a root relative to the recorder's working directory.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_watch_root_follows_a_rooted_xdg_data_home_only() -> Result<()> {
        let log = RecorderIngestTestLog::new("opencode-watch-root-xdg-data-home")?;
        let local_app_data = r"C:\Users\u\AppData\Local";
        let overridden = native_session_watch_roots(
            &AgentType::OpenCode,
            &env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", local_app_data)]),
        );
        log.append(format!("overridden roots={overridden:?}"))?;
        // `C:\…` is rooted on Windows only; elsewhere it is a relative name.
        let expected = if cfg!(windows) {
            PathBuf::from(local_app_data).join("opencode")
        } else {
            PathBuf::from("/home/u/.local/share/opencode")
        };
        anyhow::ensure!(
            overridden.first() == Some(&expected),
            "XDG_DATA_HOME root: roots={overridden:?}; {}",
            log.failure_hint()
        );
        let relative = native_session_watch_roots(
            &AgentType::OpenCode,
            &env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "relative/data")]),
        );
        log.append(format!("relative roots={relative:?}"))?;
        anyhow::ensure!(
            relative.first() == Some(&PathBuf::from("/home/u/.local/share/opencode"))
                && !relative.iter().any(|root| root.starts_with("relative")),
            "a relative XDG_DATA_HOME became a root: roots={relative:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_watch_root_honors_explicit_child_home() -> Result<()> {
        let log = RecorderIngestTestLog::new("codex-watch-root-explicit-child-home")?;
        let roots = native_session_watch_roots(&AgentType::Codex, &env(&[("HOME", "/home/u")]));
        log.append(format!("roots={roots:?}"))?;
        anyhow::ensure!(
            roots.contains(&PathBuf::from("/home/u/.codex/sessions")),
            "explicit child HOME was ignored: roots={roots:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_watch_root_prefers_explicit_gemini_cli_home() -> Result<()> {
        let log = RecorderIngestTestLog::new("gemini-watch-root-explicit-cli-home")?;
        let roots = native_session_watch_roots(
            &AgentType::Gemini,
            &env(&[
                ("GEMINI_CLI_HOME", "/launch/gemini-home"),
                ("HOME", "/launch/home-that-must-not-win"),
                ("USERPROFILE", r"C:\Users\that-must-not-win"),
            ]),
        );
        log.append(format!("roots={roots:?}"))?;
        anyhow::ensure!(
            roots == vec![PathBuf::from("/launch/gemini-home/.gemini/tmp")],
            "GEMINI_CLI_HOME did not take exclusive precedence over HOME/ambient state: \
             roots={roots:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_watch_root_and_metadata_follow_current_project_registry() -> Result<()> {
        let log = RecorderIngestTestLog::new("gemini-current-project-registry-metadata")?;
        let temp = tempfile::TempDir::new().context("create Gemini metadata fixture")?;
        // The ingest accepts only canonical paths (a link anywhere on the way
        // is refused), and the temp root may sit behind one (macOS `/tmp`).
        let root = dunce::canonicalize(temp.path()).context("canonicalize the fixture root")?;
        let home = root.join("home");
        let workspace = root.join("workspace");
        let foreign_workspace = root.join("foreign-workspace");
        std::fs::create_dir_all(&home).context("create Gemini fixture home")?;
        std::fs::create_dir(&workspace).context("create Gemini fixture workspace")?;
        std::fs::create_dir(&foreign_workspace).context("create foreign Gemini workspace")?;
        let home_text = home.to_str().context("UTF-8 Gemini fixture home")?;
        let roots = native_session_watch_roots(&AgentType::Gemini, &env(&[("HOME", home_text)]));
        let project = write_gemini_project_state(&home, &workspace, "workspace")?;
        let session_id = uuid::Uuid::new_v4();
        let session = write_gemini_session(
            &project,
            &workspace,
            session_id,
            "What is 2+2?",
            "The answer is 4.",
        )?;
        let launch_started_at = SystemTime::now()
            .checked_sub(Duration::from_secs(1))
            .context("construct Gemini launch boundary")?;
        let owned = native_session_file_matching_metadata(
            &session,
            &AgentType::Gemini,
            &workspace,
            launch_started_at,
        );
        let foreign = native_session_file_matching_metadata(
            &session,
            &AgentType::Gemini,
            &foreign_workspace,
            launch_started_at,
        );
        log.append(format!(
            "roots={roots:?}\nsession={}\nowned={owned:?}\nforeign={foreign:?}",
            session.display()
        ))?;
        anyhow::ensure!(
            agent_has_recorder_session_watcher(&AgentType::Gemini)
                && roots == vec![home.join(".gemini/tmp")]
                && is_native_session_file(&session, &AgentType::Gemini)
                && owned.as_ref().and_then(|metadata| metadata.session_id.as_deref())
                    == Some(session_id.to_string().as_str())
                // The ingest reports the REAL-cased ordinary spelling, not the
                // case-folded registry key and not `std::fs::canonicalize`'s
                // Windows verbatim (`\\?\`-prefixed) form.
                && owned.as_ref().and_then(|metadata| metadata.cwd.as_deref())
                    == Some(dunce::canonicalize(&workspace)?.as_path())
                && foreign.is_none(),
            "Gemini recorder metadata did not enforce the current project ownership chain; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_metadata_rejects_linked_special_and_replaced_ownership_files() -> Result<()> {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::symlink;

        let log = RecorderIngestTestLog::new("gemini-linked-special-ownership-rejection")?;
        let temp = tempfile::TempDir::new().context("create Gemini link fixture")?;
        // The ingest accepts only canonical paths (a link anywhere on the way
        // is refused), and the temp root may sit behind one (macOS `/tmp`).
        let root = dunce::canonicalize(temp.path()).context("canonicalize the fixture root")?;
        let home = root.join("home");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&home).context("create Gemini link home")?;
        std::fs::create_dir(&workspace).context("create Gemini link workspace")?;
        let project = write_gemini_project_state(&home, &workspace, "workspace")?;
        let session_id = uuid::Uuid::new_v4();
        let session = write_gemini_session(&project, &workspace, session_id, "owned", "answer")?;
        let launch_started_at = SystemTime::now()
            .checked_sub(Duration::from_secs(1))
            .context("construct Gemini link launch boundary")?;
        let matches = |path: &Path| {
            native_session_file_matches_launch_filters(
                path,
                &AgentType::Gemini,
                &workspace,
                launch_started_at,
            )
        };
        anyhow::ensure!(
            matches(&session),
            "valid Gemini fixture was rejected; {}",
            log.failure_hint()
        );

        let hard_link_path = root.join("gemini-session-hard-link");
        std::fs::hard_link(&session, &hard_link_path).context("create Gemini hard link")?;
        let hard_link_rejected = !matches(&session);
        std::fs::remove_file(&hard_link_path).context("remove Gemini hard link")?;

        let marker = project.join(".project_root");
        let external_marker = root.join("external-project-root");
        std::fs::write(
            &external_marker,
            workspace.canonicalize()?.as_os_str().as_bytes(),
        )
        .context("write external Gemini marker")?;
        std::fs::remove_file(&marker).context("remove Gemini project marker")?;
        symlink(&external_marker, &marker).context("link Gemini project marker")?;
        let marker_link_rejected = !matches(&session);
        std::fs::remove_file(&marker).context("remove linked Gemini project marker")?;
        std::fs::write(&marker, workspace.canonicalize()?.as_os_str().as_bytes())
            .context("restore Gemini project marker")?;

        let external_session = root.join("external-session.jsonl");
        std::fs::copy(&session, &external_session).context("copy external Gemini session")?;
        std::fs::remove_file(&session).context("remove owned Gemini session")?;
        symlink(&external_session, &session).context("link Gemini session source")?;
        let session_link_rejected = !matches(&session);
        std::fs::remove_file(&session).context("remove linked Gemini session")?;

        let fifo_id = uuid::Uuid::new_v4();
        let fifo = project.join("chats").join(format!(
            "session-{}-{}.jsonl",
            chrono::Utc::now().format("%Y-%m-%dT%H-%M"),
            &fifo_id.to_string()[..8]
        ));
        let fifo_path = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
        let mkfifo_result = unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) };
        anyhow::ensure!(
            mkfifo_result == 0,
            "create Gemini FIFO: {}",
            io::Error::last_os_error()
        );
        let fifo_rejected = !matches(&fifo);
        let external_contents = std::fs::read_to_string(&external_session)?;
        log.append(format!(
            "hard_link_rejected={hard_link_rejected}\nmarker_link_rejected={marker_link_rejected}\n\
             session_link_rejected={session_link_rejected}\nfifo_rejected={fifo_rejected}\n\
             external_session_bytes={}",
            external_contents.len()
        ))?;
        anyhow::ensure!(
            hard_link_rejected
                && marker_link_rejected
                && session_link_rejected
                && fifo_rejected
                && external_contents.contains("owned"),
            "Gemini recorder ownership accepted a linked/special source; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn gemini_recorder_watcher_projects_one_owned_turn_and_fails_closed_on_ambiguity()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("gemini-owned-turn-and-ambiguity")?;
        let temp = tempfile::TempDir::new().context("create Gemini watcher fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).context("create Gemini watcher workspace")?;

        let run_workspace = workspace.clone();
        let run = move |home: PathBuf, ambiguous: bool| {
            let workspace = run_workspace.clone();
            async move {
                std::fs::create_dir_all(&home).context("create Gemini watcher home")?;
                let home_text = home.to_str().context("UTF-8 Gemini watcher home")?;
                let plan = prepare_recorder_session_watcher(
                    &AgentType::Gemini,
                    &env(&[("HOME", home_text)]),
                    &workspace,
                )?;
                let project = write_gemini_project_state(&home, &workspace, "workspace")?;
                let first = write_gemini_session(
                    &project,
                    &workspace,
                    uuid::Uuid::new_v4(),
                    "What is 2+2?",
                    "The answer is 4.",
                )?;
                let second = ambiguous
                    .then(|| {
                        write_gemini_session(
                            &project,
                            &workspace,
                            uuid::Uuid::new_v4(),
                            "second independent turn",
                            "must not be projected",
                        )
                    })
                    .transpose()?;
                let stop = Arc::new(AtomicBool::new(false));
                let mut receiver =
                    spawn_recorder_session_watcher(AgentType::Gemini, plan, Arc::clone(&stop))
                        .context("Gemini recorder watcher was not registered")?;
                let received: std::result::Result<Vec<SessionFileEvent>, String> = if ambiguous {
                    match tokio::time::timeout(Duration::from_millis(900), receiver.recv()).await {
                        Ok(Some(event)) => Ok(vec![event]),
                        Ok(None) => Ok(Vec::new()),
                        Err(error) => Err(error.to_string()),
                    }
                } else {
                    match tokio::time::timeout(Duration::from_secs(4), async {
                        let mut events = Vec::new();
                        while events.len() < 3 {
                            let event = receiver
                                .recv()
                                .await
                                .context("Gemini recorder watcher channel closed")?;
                            events.push(event);
                        }
                        Result::<Vec<SessionFileEvent>>::Ok(events)
                    })
                    .await
                    {
                        Ok(Ok(events)) => Ok(events),
                        Ok(Err(error)) => Err(format!("{error:#}")),
                        Err(error) => Err(error.to_string()),
                    }
                };
                stop.store(true, Ordering::Relaxed);
                let drained = tokio::time::timeout(Duration::from_secs(3), async {
                    while receiver.recv().await.is_some() {}
                })
                .await;
                Ok::<_, anyhow::Error>((first, second, received, drained))
            }
        };

        let owned = run(temp.path().join("owned-home"), false).await?;
        let ambiguous = run(temp.path().join("ambiguous-home"), true).await?;
        log.append(format!("owned={owned:#?}\nambiguous={ambiguous:#?}"))?;
        let owned_events = owned
            .2
            .map_err(|error| anyhow::anyhow!("owned Gemini watcher failed: {error}"))?;
        anyhow::ensure!(
            owned.3.is_ok()
                && owned_events.len() == 3
                && matches!(
                    &owned_events[0].entry_type,
                    SessionEntryType::SessionHeader { session_id, cwd, .. }
                        if !session_id.is_empty() && cwd.is_empty()
                )
                && matches!(
                    &owned_events[1].entry_type,
                    SessionEntryType::UserMessage { content } if content == "What is 2+2?"
                )
                && matches!(
                    &owned_events[2].entry_type,
                    SessionEntryType::AgentMessage { content, is_thinking: false }
                        if content == "The answer is 4."
                )
                && ambiguous.2.is_err()
                && ambiguous.3.is_ok(),
            "Gemini recorder watcher did not project exactly one owned turn or reject ambiguity; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qwen_runtime_override_and_metadata_bind_exact_session_workspace() -> Result<()> {
        let log = RecorderIngestTestLog::new("qwen-runtime-and-ownership-metadata")?;
        let roots = native_session_watch_roots(
            &AgentType::Qwen,
            &env(&[
                ("QWEN_RUNTIME_DIR", "/launch/qwen-runtime"),
                ("HOME", "/launch/home-that-must-not-win"),
                ("USERPROFILE", r"C:\Users\that-must-not-win"),
            ]),
        );
        let qwen_home_roots = native_session_watch_roots(
            &AgentType::Qwen,
            &env(&[
                ("QWEN_HOME", "/launch/qwen-home"),
                ("HOME", "/launch/home-that-must-not-win"),
            ]),
        );
        let temp = tempfile::TempDir::new().context("create Qwen metadata fixture")?;
        // The ingest accepts only canonical paths (a link anywhere on the way
        // is refused), and the temp root may sit behind one (macOS `/tmp`).
        let root = dunce::canonicalize(temp.path()).context("canonicalize the fixture root")?;
        let workspace = root.join("workspace.with-punctuation");
        let foreign_workspace = root.join("foreign-workspace");
        let runtime = root.join("runtime");
        std::fs::create_dir(&workspace).context("create Qwen fixture workspace")?;
        std::fs::create_dir(&foreign_workspace).context("create foreign Qwen workspace")?;
        let session_id = uuid::Uuid::new_v4();
        let session = write_qwen_session(
            &runtime,
            &workspace,
            session_id,
            "Qwen prompt: punctuation !?[]{}",
            "Qwen exact answer.",
        )?;
        let launch_started_at = SystemTime::now()
            .checked_sub(Duration::from_secs(1))
            .context("construct Qwen launch boundary")?;
        let owned = native_session_file_matching_metadata(
            &session,
            &AgentType::Qwen,
            &workspace,
            launch_started_at,
        );
        let foreign = native_session_file_matching_metadata(
            &session,
            &AgentType::Qwen,
            &foreign_workspace,
            launch_started_at,
        );
        let uppercase_name = session.with_file_name(format!(
            "{}.jsonl",
            session_id.to_string().to_ascii_uppercase()
        ));
        log.append(format!(
            "roots={roots:?}\nqwen_home_roots={qwen_home_roots:?}\nsession={}\nowned={owned:?}\nforeign={foreign:?}\nuppercase={}",
            session.display(),
            uppercase_name.display()
        ))?;
        anyhow::ensure!(
            roots == vec![PathBuf::from("/launch/qwen-runtime/projects")],
            "QWEN_RUNTIME_DIR did not take exclusive runtime-base precedence: {roots:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            qwen_home_roots == vec![PathBuf::from("/launch/qwen-home/projects")]
                && qwen_project_slug_text(r"C:\Work\Kelvin", true) == "c--work-kelvin"
                && agent_has_recorder_session_watcher(&AgentType::Qwen)
                && is_native_session_file(&session, &AgentType::Qwen)
                && !is_native_session_file(&uppercase_name, &AgentType::Qwen)
                && owned.as_ref().and_then(|metadata| metadata.session_id.as_deref())
                    == Some(session_id.to_string().as_str())
                && owned.as_ref().and_then(|metadata| metadata.cwd.as_deref())
                    == Some(workspace.canonicalize()?.as_path())
                && foreign.is_none(),
            "Qwen ownership did not bind the canonical path, session UUID, cwd, and start time; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn qwen_metadata_rejects_links_special_files_and_source_replacement() -> Result<()> {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::symlink;

        let log = RecorderIngestTestLog::new("qwen-source-identity-rejection")?;
        let temp = tempfile::TempDir::new().context("create Qwen source fixture")?;
        // The ingest accepts only canonical paths (a link anywhere on the way
        // is refused), and the temp root may sit behind one (macOS `/tmp`).
        let root = dunce::canonicalize(temp.path()).context("canonicalize the fixture root")?;
        let workspace = root.join("workspace");
        let runtime = root.join("runtime");
        std::fs::create_dir(&workspace).context("create Qwen source workspace")?;
        let session_id = uuid::Uuid::new_v4();
        let session = write_qwen_session(
            &runtime,
            &workspace,
            session_id,
            "owned prompt",
            "owned answer",
        )?;
        let launch_started_at = SystemTime::now()
            .checked_sub(Duration::from_secs(1))
            .context("construct Qwen source launch boundary")?;
        let matches = |path: &Path| {
            native_session_file_matches_launch_filters(
                path,
                &AgentType::Qwen,
                &workspace,
                launch_started_at,
            )
        };
        anyhow::ensure!(
            matches(&session),
            "valid Qwen fixture was rejected; {}",
            log.failure_hint()
        );
        let source_proof = native_session_file_source_proof(
            &session,
            &AgentType::Qwen,
            &workspace,
            launch_started_at,
        )
        .context("capture Qwen source proof")?;

        let hard_link = root.join("qwen-session-hard-link");
        std::fs::hard_link(&session, &hard_link).context("create Qwen session hard link")?;
        let hard_link_rejected = !matches(&session);
        std::fs::remove_file(&hard_link).context("remove Qwen session hard link")?;

        let original = std::fs::read(&session).context("read Qwen source")?;
        let external = root.join("external-qwen-session.jsonl");
        std::fs::write(&external, &original).context("write external Qwen source")?;
        std::fs::remove_file(&session).context("remove Qwen source before symlink")?;
        symlink(&external, &session).context("link Qwen source")?;
        let symlink_rejected = !matches(&session);
        std::fs::remove_file(&session).context("remove linked Qwen source")?;

        // `source_proof` still holds the original open, so its inode stays
        // allocated and this replacement gets a different one on every
        // filesystem, including ext4, which would otherwise recycle it.
        let replacement = session.with_extension("replacement");
        std::fs::write(&replacement, &original).context("write Qwen replacement")?;
        std::fs::rename(&replacement, &session).context("install Qwen replacement")?;
        let replacement_still_valid = matches(&session);
        let pinned_identity_rejected =
            !source_proof.still_matches(&session, &AgentType::Qwen, &workspace, launch_started_at);

        let fifo_id = uuid::Uuid::new_v4();
        let fifo = session.with_file_name(format!("{fifo_id}.jsonl"));
        let fifo_path = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
        let mkfifo_result = unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) };
        anyhow::ensure!(
            mkfifo_result == 0,
            "create Qwen FIFO: {}",
            io::Error::last_os_error()
        );
        let fifo_rejected = !matches(&fifo);
        log.append(format!(
            "hard_link_rejected={hard_link_rejected}\nsymlink_rejected={symlink_rejected}\n\
             replacement_still_valid={replacement_still_valid}\n\
             pinned_identity_rejected={pinned_identity_rejected}\nfifo_rejected={fifo_rejected}"
        ))?;
        anyhow::ensure!(
            hard_link_rejected
                && symlink_rejected
                && replacement_still_valid
                && pinned_identity_rejected
                && fifo_rejected,
            "Qwen discovery accepted a linked/special source or retained a replaced identity; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn qwen_recorder_projects_exact_owned_turn_and_rejects_ambiguity() -> Result<()> {
        let log = RecorderIngestTestLog::new("qwen-owned-turn-and-ambiguity")?;
        let temp = tempfile::TempDir::new().context("create Qwen watcher fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).context("create Qwen watcher workspace")?;

        let run_workspace = workspace.clone();
        let run = move |runtime: PathBuf, ambiguous: bool| {
            let workspace = run_workspace.clone();
            async move {
                let runtime_text = runtime.to_str().context("UTF-8 Qwen runtime")?;
                let plan = prepare_recorder_session_watcher(
                    &AgentType::Qwen,
                    &env(&[("QWEN_RUNTIME_DIR", runtime_text)]),
                    &workspace,
                )?;
                let first = write_qwen_session(
                    &runtime,
                    &workspace,
                    uuid::Uuid::new_v4(),
                    "Qwen owned prompt !?[]{}",
                    "Qwen owned answer.",
                )?;
                let second = ambiguous
                    .then(|| {
                        write_qwen_session(
                            &runtime,
                            &workspace,
                            uuid::Uuid::new_v4(),
                            "Qwen competing prompt",
                            "must not be projected",
                        )
                    })
                    .transpose()?;
                let stop = Arc::new(AtomicBool::new(false));
                let mut receiver =
                    spawn_recorder_session_watcher(AgentType::Qwen, plan, Arc::clone(&stop))
                        .context("Qwen recorder watcher was not registered")?;
                let received: std::result::Result<Vec<SessionFileEvent>, String> = if ambiguous {
                    match tokio::time::timeout(Duration::from_millis(900), receiver.recv()).await {
                        Ok(Some(event)) => Ok(vec![event]),
                        Ok(None) => Ok(Vec::new()),
                        Err(error) => Err(error.to_string()),
                    }
                } else {
                    match tokio::time::timeout(Duration::from_secs(4), async {
                        let mut events = Vec::new();
                        while events.len() < 2 {
                            events.push(
                                receiver
                                    .recv()
                                    .await
                                    .context("Qwen recorder watcher channel closed")?,
                            );
                        }
                        Result::<Vec<SessionFileEvent>>::Ok(events)
                    })
                    .await
                    {
                        Ok(Ok(events)) => Ok(events),
                        Ok(Err(error)) => Err(format!("{error:#}")),
                        Err(error) => Err(error.to_string()),
                    }
                };
                let unexpected = if ambiguous {
                    None
                } else {
                    Some(tokio::time::timeout(Duration::from_millis(400), receiver.recv()).await)
                };
                stop.store(true, Ordering::Relaxed);
                drop(receiver);
                Ok::<_, anyhow::Error>((first, second, received, unexpected))
            }
        };

        let owned = run(temp.path().join("owned-runtime"), false).await?;
        let ambiguous = run(temp.path().join("ambiguous-runtime"), true).await?;
        log.append(format!("owned={owned:#?}\nambiguous={ambiguous:#?}"))?;
        let owned_events =
            owned.2.map_err(|error| anyhow::anyhow!("Qwen owned watcher failed: {error}"))?;
        anyhow::ensure!(
            owned_events.len() == 2
                && matches!(
                    &owned_events[0].entry_type,
                    SessionEntryType::UserMessage { content }
                        if content == "Qwen owned prompt !?[]{}"
                )
                && matches!(
                    &owned_events[1].entry_type,
                    SessionEntryType::AgentMessage { content, is_thinking: false }
                        if content == "Qwen owned answer."
                )
                && owned.3.is_some_and(|unexpected| unexpected.is_err())
                && ambiguous.2.is_err(),
            "Qwen recorder did not emit one exact ordered turn or reject ambiguity; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_environment_adds_explicit_ah_managed_native_roots() -> Result<()> {
        let log = RecorderIngestTestLog::new("wrapper-environment-ah-managed-native-roots")?;
        let wrapper_env = env(&[
            ("AH_HOME", "/launch/ah-home"),
            ("HOME", "/launch/child-home"),
            ("XDG_DATA_HOME", "/launch/child-home/.local/share"),
            // Goose ignores XDG on Windows and reads %APPDATA% instead, so the
            // wrapper environment publishes both data-home roots for the same
            // child home. Whichever one the platform's goose actually honors,
            // the derived root must be the same directory.
            ("APPDATA", "/launch/child-home/AppData/Roaming"),
        ]);
        let child_home = PathBuf::from("/launch/child-home");
        let managed_goose_home = PathBuf::from("/launch/ah-home/agents/goose");
        let cases = [
            (
                AgentType::ClaudeCode,
                PathBuf::from("/launch/child-home/.claude/projects"),
                PathBuf::from("/launch/ah-home/agents/claude/.claude/projects"),
            ),
            (
                AgentType::Codex,
                PathBuf::from("/launch/child-home/.codex/sessions"),
                PathBuf::from("/launch/ah-home/agents/codex/.codex/sessions"),
            ),
            (
                // Platform-specific by construction — see `ah_core::agent_paths`.
                AgentType::Goose,
                goose_sessions_dir(&child_home),
                goose_sessions_dir(&managed_goose_home),
            ),
            (
                AgentType::OpenCode,
                PathBuf::from("/launch/child-home/.local/share/opencode"),
                PathBuf::from("/launch/ah-home/agents/opencode/.local/share/opencode"),
            ),
            (
                AgentType::Grok,
                PathBuf::from("/launch/child-home/.grok/sessions"),
                PathBuf::from("/launch/ah-home/agents/grok/.grok/sessions"),
            ),
            (
                AgentType::Gemini,
                PathBuf::from("/launch/child-home/.gemini/tmp"),
                PathBuf::from("/launch/ah-home/agents/gemini/.gemini/tmp"),
            ),
            (
                AgentType::Qwen,
                PathBuf::from("/launch/child-home/.qwen/projects"),
                PathBuf::from("/launch/ah-home/agents/qwen/.qwen/projects"),
            ),
            (
                AgentType::Copilot,
                PathBuf::from("/launch/child-home/.copilot/session-state"),
                PathBuf::from("/launch/ah-home/agents/copilot/.copilot/session-state"),
            ),
            (
                AgentType::AntiGravity,
                PathBuf::from("/launch/child-home/.gemini/antigravity-cli/brain"),
                PathBuf::from("/launch/ah-home/agents/agy/.gemini/antigravity-cli/brain"),
            ),
        ];

        for (agent, direct_root, managed_root) in cases {
            let roots = native_session_watch_roots(&agent, &wrapper_env);
            log.append(format!("agent={agent:?} roots={roots:?}"))?;
            anyhow::ensure!(
                roots.contains(&direct_root),
                "{agent:?} lost the explicit direct-child root {}: {roots:?}; {}",
                direct_root.display(),
                log.failure_hint()
            );
            anyhow::ensure!(
                roots.contains(&managed_root),
                "{agent:?} omitted the explicit AH-managed root {}: {roots:?}; {}",
                managed_root.display(),
                log.failure_hint()
            );
            anyhow::ensure!(
                roots.len() == 2,
                "{agent:?} escaped the two explicit launch roots: {roots:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn copilot_root_and_file_filter_follow_installed_1_0_40_layout() -> Result<()> {
        let log = RecorderIngestTestLog::new("copilot-root-and-file-filter")?;
        let roots = native_session_watch_roots(
            &AgentType::Copilot,
            &env(&[
                ("COPILOT_HOME", "/isolated/copilot-root"),
                ("HOME", "/home/that-must-not-win"),
                ("USERPROFILE", r"C:\Users\that-must-not-win"),
                ("XDG_CONFIG_HOME", "/xdg/config-that-must-not-win"),
                ("XDG_STATE_HOME", "/xdg/state-that-must-not-win"),
            ]),
        );
        let root = PathBuf::from("/isolated/copilot-root/session-state");
        let valid = root.join("40000000-0000-4000-8000-000000000001").join("events.jsonl");
        let metadata = valid.with_file_name("workspace.yaml");
        let wrong_name = valid.with_file_name("other.jsonl");
        let wrong_id = root.join("not-a-uuid/events.jsonl");
        log.append(format!(
            "roots={roots:?}\nvalid={}\nmetadata={}\nwrong_name={}\nwrong_id={}",
            valid.display(),
            metadata.display(),
            wrong_name.display(),
            wrong_id.display()
        ))?;

        anyhow::ensure!(
            roots == vec![root],
            "Copilot live root did not give COPILOT_HOME exclusive precedence: {roots:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            agent_has_recorder_session_watcher(&AgentType::Copilot)
                && is_native_session_file(&valid, &AgentType::Copilot)
                && !is_native_session_file(&metadata, &AgentType::Copilot)
                && !is_native_session_file(&wrong_name, &AgentType::Copilot)
                && !is_native_session_file(&wrong_id, &AgentType::Copilot),
            "Copilot discovery admitted a non-events.jsonl source; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn copilot_ownership_requires_matching_header_path_workspace_and_start_time() -> Result<()> {
        let log = RecorderIngestTestLog::new("copilot-ownership-metadata")?;
        let temp = tempfile::TempDir::new().context("create Copilot ownership fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).context("create Copilot ownership workspace")?;
        let root = temp.path().join(".copilot/session-state");
        let valid_id = uuid::Uuid::new_v4().to_string();
        let valid = root.join(&valid_id).join("events.jsonl");
        std::fs::create_dir_all(valid.parent().context("valid events parent")?)?;
        std::fs::write(
            &valid,
            copilot_session(&workspace, &valid_id, "VALID_USER", "VALID_ASSISTANT"),
        )?;
        let cutoff = SystemTime::now() - Duration::from_secs(1);
        let metadata =
            native_session_file_matching_metadata(&valid, &AgentType::Copilot, &workspace, cutoff);

        let mismatch_id = uuid::Uuid::new_v4().to_string();
        let mismatch = root.join(&mismatch_id).join("events.jsonl");
        std::fs::create_dir_all(mismatch.parent().context("mismatch events parent")?)?;
        std::fs::write(
            &mismatch,
            copilot_session(&workspace, &valid_id, "MISMATCH", "MISMATCH"),
        )?;

        let malformed_id = uuid::Uuid::new_v4().to_string();
        let malformed = root.join(&malformed_id).join("events.jsonl");
        std::fs::create_dir_all(malformed.parent().context("malformed events parent")?)?;
        std::fs::write(
            &malformed,
            br#"{"type":"session.start","data":{"sessionId":"unterminated"#,
        )?;

        let no_cwd_id = uuid::Uuid::new_v4().to_string();
        let no_cwd = root.join(&no_cwd_id).join("events.jsonl");
        std::fs::create_dir_all(no_cwd.parent().context("no-cwd events parent")?)?;
        let mut no_cwd_start = serde_json::from_str::<serde_json::Value>(
            copilot_session(&workspace, &no_cwd_id, "NO_CWD", "NO_CWD")
                .lines()
                .next()
                .context("Copilot start fixture")?,
        )?;
        no_cwd_start["data"]
            .as_object_mut()
            .context("Copilot start data object")?
            .remove("context");
        std::fs::write(&no_cwd, format!("{no_cwd_start}\n"))?;

        let mismatch_metadata = native_session_file_matching_metadata(
            &mismatch,
            &AgentType::Copilot,
            &workspace,
            cutoff,
        );
        let malformed_metadata = native_session_file_matching_metadata(
            &malformed,
            &AgentType::Copilot,
            &workspace,
            cutoff,
        );
        let no_cwd_metadata =
            native_session_file_matching_metadata(&no_cwd, &AgentType::Copilot, &workspace, cutoff);
        log.append(format!(
            "valid={metadata:?}\nmismatch={mismatch_metadata:?}\nmalformed={malformed_metadata:?}\nno_cwd={no_cwd_metadata:?}"
        ))?;
        anyhow::ensure!(
            metadata.as_ref().and_then(|metadata| metadata.session_id.as_deref())
                == Some(valid_id.as_str()),
            "valid Copilot ownership metadata was rejected: {metadata:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            mismatch_metadata.is_none()
                && malformed_metadata.is_none()
                && no_cwd_metadata.is_none(),
            "invalid Copilot ownership metadata was accepted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn copilot_recorder_discovers_only_new_launch_owned_events_jsonl() -> Result<()> {
        let log = RecorderIngestTestLog::new("copilot-recorder-launch-isolation")?;
        let temp = tempfile::TempDir::new().context("create Copilot recorder fixture")?;
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        let copilot_home = temp.path().join("copilot-home");
        let root = copilot_home.join("session-state");
        std::fs::create_dir_all(&workspace).context("create target workspace")?;
        std::fs::create_dir_all(&foreign_workspace).context("create foreign workspace")?;
        std::fs::create_dir_all(&root).context("create Copilot session-state root")?;

        let historical_id = uuid::Uuid::new_v4().to_string();
        let historical = root.join(&historical_id).join("events.jsonl");
        std::fs::create_dir_all(historical.parent().context("historical parent")?)?;
        std::fs::write(
            &historical,
            copilot_session(
                &workspace,
                &historical_id,
                "HISTORICAL_USER",
                "HISTORICAL_ASSISTANT",
            ),
        )?;

        let watcher_env = env(&[(
            "COPILOT_HOME",
            copilot_home.to_str().context("UTF-8 Copilot home")?,
        )]);
        let plan = prepare_recorder_session_watcher(&AgentType::Copilot, &watcher_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Copilot, plan, stop.clone())
            .context("Copilot recorder watcher unavailable")?;

        let foreign_id = uuid::Uuid::new_v4().to_string();
        let foreign = root.join(&foreign_id).join("events.jsonl");
        std::fs::create_dir_all(foreign.parent().context("foreign parent")?)?;
        std::fs::write(
            &foreign,
            copilot_session(
                &foreign_workspace,
                &foreign_id,
                "FOREIGN_USER",
                "FOREIGN_ASSISTANT",
            ),
        )?;

        let target_id = uuid::Uuid::new_v4().to_string();
        let target_dir = root.join(&target_id);
        let target = target_dir.join("events.jsonl");
        std::fs::create_dir_all(&target_dir).context("target session parent")?;
        std::fs::write(target_dir.join("workspace.yaml"), "cwd: foreign\n")?;
        std::fs::write(
            &target,
            copilot_session(&workspace, &target_id, "TARGET_USER", "TARGET_ASSISTANT"),
        )?;

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while received.len() < 3 {
                let Some(event) = events.recv().await else {
                    break;
                };
                received.push(event);
            }
        })
        .await
        .with_context(|| format!("wait for Copilot recorder events; {}", log.failure_hint()))?;
        let unexpected = tokio::time::timeout(Duration::from_millis(500), events.recv()).await;
        log.append(format!(
            "historical={}\nforeign={}\ntarget={}\nreceived={received:#?}\nunexpected={unexpected:?}",
            historical.display(),
            foreign.display(),
            target.display()
        ))?;
        anyhow::ensure!(
            received.len() == 3
                && matches!(
                    &received[0].entry_type,
                    SessionEntryType::SessionHeader { session_id, cwd, .. }
                        if session_id == &target_id && Path::new(cwd) == workspace
                )
                && matches!(
                    &received[1].entry_type,
                    SessionEntryType::UserMessage { content } if content == "TARGET_USER"
                )
                && matches!(
                    &received[2].entry_type,
                    SessionEntryType::AgentMessage { content, is_thinking: false }
                        if content == "TARGET_ASSISTANT"
                ),
            "Copilot recorder did not emit the exact target semantic stream: {received:#?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            unexpected.is_err()
                && received.iter().all(|event| {
                    !event
                        .raw_json
                        .as_deref()
                        .is_some_and(|raw| raw.contains("HISTORICAL_") || raw.contains("FOREIGN_"))
                }),
            "historical/foreign Copilot data crossed the recorder boundary; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// REGRESSION (Windows): the recorder used to watch the hardcoded XDG path
    /// `<home>/.local/share/goose/sessions` while goose (via `etcetera`'s
    /// Windows strategy) wrote its store to
    /// `%APPDATA%\Block\goose\data\sessions`. The watcher therefore saw an
    /// empty directory and every recorded goose run produced ZERO tool events.
    ///
    /// Pin the consumer (this watch root) to the producer (`GooseAgent`'s data
    /// directory, which is what `prepare_session_home` provisions and what the
    /// launched goose actually writes) so the two can never drift again.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_watch_root_matches_the_launcher_session_store() -> Result<()> {
        use crate::traits::AgentExecutor as _;

        let log = RecorderIngestTestLog::new("goose-watch-root-matches-launcher")?;
        let ah_home = PathBuf::from("/launch/ah-home");
        let managed_home = ah_home.join("agents").join("goose");
        let launcher_store =
            crate::goose::GooseAgent::new().state_dir(&managed_home).join("sessions");

        let roots = native_session_watch_roots(
            &AgentType::Goose,
            &env(&[("AH_HOME", "/launch/ah-home"), ("HOME", "")]),
        );
        log.append(format!(
            "roots={roots:?} launcher_store={}",
            launcher_store.display()
        ))?;

        anyhow::ensure!(
            roots.contains(&launcher_store),
            "recorder watches {roots:?} but goose writes to {}; {}",
            launcher_store.display(),
            log.failure_hint()
        );

        // And spell out the platform expectation, so a regression in the shared
        // helper cannot make both sides agree on the WRONG directory.
        let expected_tail = if cfg!(windows) {
            "AppData/Roaming/Block/goose/data/sessions"
        } else {
            ".local/share/goose/sessions"
        };
        let normalized = launcher_store.to_string_lossy().replace('\\', "/");
        anyhow::ensure!(
            normalized.ends_with(expected_tail),
            "goose session store {normalized} does not end with {expected_tail}; {}",
            log.failure_hint()
        );

        let explicit_path_root = PathBuf::from("/launch/isolated-goose-root");
        let explicit_roots = native_session_watch_roots(
            &AgentType::Goose,
            &env(&[
                (GOOSE_PATH_ROOT_ENV_VAR, "/launch/isolated-goose-root"),
                ("HOME", "/developer/home-that-must-not-win"),
                ("XDG_DATA_HOME", "/developer/xdg-that-must-not-win"),
                ("APPDATA", "/developer/appdata-that-must-not-win"),
            ]),
        );
        let expected_explicit = goose_sessions_dir_under_path_root(&explicit_path_root);
        log.append(format!(
            "explicit_path_root={} explicit_roots={explicit_roots:?}",
            explicit_path_root.display()
        ))?;
        anyhow::ensure!(
            explicit_roots == vec![expected_explicit],
            "GOOSE_PATH_ROOT did not take exclusive precedence over lower state roots: {explicit_roots:?}; {}",
            log.failure_hint()
        );

        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_roots_exclude_ambient_native_home() -> Result<()> {
        let log = RecorderIngestTestLog::new("default-roots-exclude-ambient-native-home")?;
        let roots = native_session_watch_roots(
            &AgentType::ClaudeCode,
            &env(&[
                ("AH_HOME", "/ah-managed"),
                // Suppress any inherited developer override so this root
                // assertion is deterministic on every workstation.
                ("CLAUDE_CONFIG_DIR", ""),
            ]),
        );
        log.append(format!("roots={roots:?}"))?;
        anyhow::ensure!(
            roots == vec![PathBuf::from("/ah-managed/agents/claude/.claude/projects")],
            "default discovery escaped the AH-managed home: {roots:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_watch_root_uses_config_dir_then_home() {
        let roots = native_session_watch_roots(
            &AgentType::ClaudeCode,
            &env(&[("HOME", "/home/u"), ("CLAUDE_CONFIG_DIR", "/cfg/.claude")]),
        );
        assert!(
            roots.contains(&PathBuf::from("/cfg/.claude/projects")),
            "roots={roots:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_watch_root_and_file_classification_are_production_scoped() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-watch-root-and-classification")?;
        let roots = native_session_watch_roots(
            &AgentType::AntiGravity,
            &env(&[("GEMINI_DIR", "/isolated/.gemini")]),
        );
        let expected = PathBuf::from("/isolated/.gemini/antigravity-cli/brain");
        let transcript = expected
            .join("550e8400-e29b-41d4-a716-446655440000")
            .join(".system_generated/logs/transcript.jsonl");
        let misplaced = expected.join("transcript.jsonl");
        log.append(format!(
            "roots={roots:?} transcript={} misplaced={}",
            transcript.display(),
            misplaced.display()
        ))?;

        anyhow::ensure!(
            roots == vec![expected],
            "AntiGravity discovery did not honor GEMINI_DIR: {roots:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            agent_has_recorder_session_watcher(&AgentType::AntiGravity),
            "AntiGravity was not registered with the shared recorder watcher; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            is_native_session_file(&transcript, &AgentType::AntiGravity),
            "production AntiGravity transcript was not recognized; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !is_native_session_file(&misplaced, &AgentType::AntiGravity),
            "a transcript outside the production directory shape was accepted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_ownership_requires_unique_prompt_history_correlation() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-ownership-correlation")?;
        let temp = tempfile::tempdir().context("create AntiGravity ownership fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).context("create AntiGravity workspace")?;
        let state = temp.path().join("home/.gemini/antigravity-cli");
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let transcript = state
            .join("brain")
            .join(session_id)
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().context("transcript parent")?)
            .context("create AntiGravity transcript directory")?;

        let launch_started_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let transcript_started_at = launch_started_at + Duration::from_millis(500);
        let history_started_at = transcript_started_at + Duration::from_millis(600);
        let prompt = "secure AntiGravity prompt";
        let transcript_line = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": chrono::DateTime::<chrono::Utc>::from(transcript_started_at)
                .to_rfc3339(),
            "content": format!(
                "<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>ignored</ADDITIONAL_METADATA>"
            ),
        })
        .to_string();
        std::fs::write(&transcript, format!("{transcript_line}\n"))
            .context("write AntiGravity transcript")?;

        let history_timestamp = history_started_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .context("history timestamp before epoch")?
            .as_millis() as u64;
        let history_line = serde_json::json!({
            "display": prompt,
            "timestamp": history_timestamp,
            "workspace": workspace.display().to_string(),
        })
        .to_string();
        let history = state.join("history.jsonl");
        std::fs::write(&history, format!("{history_line}\n"))
            .context("write AntiGravity history")?;

        let metadata = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("single_match={metadata:?}"))?;
        anyhow::ensure!(
            metadata.as_ref().and_then(|value| value.session_id.as_deref()) == Some(session_id),
            "correlated AntiGravity transcript was not accepted: {metadata:?}; {}",
            log.failure_hint()
        );

        std::fs::write(&history, format!("{history_line}\n{history_line}\n"))
            .context("write ambiguous AntiGravity history")?;
        let ambiguous = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("ambiguous={ambiguous:?}"))?;
        anyhow::ensure!(
            ambiguous.is_none(),
            "duplicate AntiGravity ownership records did not fail closed: {ambiguous:?}; {}",
            log.failure_hint()
        );

        std::fs::write(&history, "{malformed}\n").context("write malformed history")?;
        let malformed = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("malformed={malformed:?}"))?;
        anyhow::ensure!(
            malformed.is_none(),
            "malformed AntiGravity history did not fail closed: {malformed:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_headless_ownership_uses_conversation_workspace_metadata() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-headless-metadata-correlation")?;
        let temp = tempfile::tempdir().context("create AntiGravity metadata fixture")?;
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        std::fs::create_dir(&workspace).context("create AntiGravity workspace")?;
        std::fs::create_dir(&foreign_workspace).context("create foreign workspace")?;
        let state = temp.path().join("home/.gemini/antigravity-cli");
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let transcript = state
            .join("brain")
            .join(session_id)
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().context("transcript parent")?)
            .context("create AntiGravity transcript directory")?;

        let launch_started_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let transcript_started_at = launch_started_at + Duration::from_millis(500);
        let prompt = "headless AntiGravity prompt";
        let transcript_line = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": chrono::DateTime::<chrono::Utc>::from(transcript_started_at)
                .to_rfc3339(),
            "content": format!(
                "<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>ignored</ADDITIONAL_METADATA>"
            ),
        })
        .to_string();
        std::fs::write(&transcript, format!("{transcript_line}\n"))
            .context("write AntiGravity transcript")?;

        let workspace_uri = url::Url::from_file_path(&workspace)
            .map_err(|()| anyhow::anyhow!("workspace path could not become a file URI"))?;
        let metadata_path = state.join("cache/conversation_metadata.json");
        std::fs::create_dir_all(metadata_path.parent().context("metadata parent")?)?;
        std::fs::write(
            &metadata_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "conversations": {
                    session_id: {
                        "summary": {
                            "ID": session_id,
                            "WorkspaceURIs": [workspace_uri.as_str()],
                            "AppDataDir": "antigravity-cli"
                        }
                    }
                }
            }))?,
        )
        .context("write AntiGravity conversation metadata")?;

        let metadata = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("metadata_only={metadata:?}"))?;
        anyhow::ensure!(
            metadata.as_ref().and_then(|value| value.session_id.as_deref()) == Some(session_id),
            "headless conversation metadata was not accepted: {metadata:?}; {}",
            log.failure_hint()
        );

        for (label, ambiguous_uri) in [
            {
                let mut uri = workspace_uri.clone();
                uri.set_query(Some("workspace=foreign"));
                ("query", uri)
            },
            {
                let mut uri = workspace_uri.clone();
                uri.set_fragment(Some("foreign"));
                ("fragment", uri)
            },
        ] {
            std::fs::write(
                &metadata_path,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "conversations": {
                        session_id: {
                            "summary": {
                                "ID": session_id,
                                "WorkspaceURIs": [ambiguous_uri.as_str()],
                                "AppDataDir": "antigravity-cli"
                            }
                        }
                    }
                }))?,
            )
            .with_context(|| format!("write AntiGravity {label} URI metadata"))?;
            let ambiguous = native_session_file_matching_metadata(
                &transcript,
                &AgentType::AntiGravity,
                &workspace,
                launch_started_at,
            );
            log.append(format!("{label}_uri={ambiguous:?}"))?;
            anyhow::ensure!(
                ambiguous.is_none(),
                "file URI with a {label} must fail closed: {ambiguous:?}; {}",
                log.failure_hint()
            );
        }

        std::fs::write(
            &metadata_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "conversations": {
                    session_id: {
                        "summary": {
                            "ID": session_id,
                            "WorkspaceURIs": [workspace_uri.as_str()],
                            "AppDataDir": "antigravity-cli"
                        }
                    }
                }
            }))?,
        )
        .context("restore AntiGravity conversation metadata")?;

        let history_timestamp = transcript_started_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .context("history timestamp before epoch")?
            .as_millis() as u64;
        std::fs::write(
            state.join("history.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "display": prompt,
                    "timestamp": history_timestamp,
                    "workspace": foreign_workspace,
                })
            ),
        )
        .context("write conflicting AntiGravity history")?;
        let conflicting = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("conflicting_history={conflicting:?}"))?;
        anyhow::ensure!(
            conflicting.is_none(),
            "conflicting vendor ownership sources must fail closed: {conflicting:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_headless_ownership_uses_log_project_correlation() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-log-project-correlation")?;
        let temp = tempfile::tempdir().context("create AntiGravity log fixture")?;
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        std::fs::create_dir(&workspace).context("create AntiGravity workspace")?;
        std::fs::create_dir(&foreign_workspace).context("create foreign workspace")?;
        let state = temp.path().join("home/.gemini/antigravity-cli");
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let project_id = "307bb736-81d2-43dc-bbcf-543629c42333";
        let foreign_project_id = "f46e1c02-8f32-4ef7-b014-85f133c0957f";
        let transcript = state
            .join("brain")
            .join(session_id)
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().context("transcript parent")?)
            .context("create AntiGravity transcript directory")?;

        let launch_started_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let transcript_started_at = launch_started_at + Duration::from_millis(500);
        let transcript_line = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": chrono::DateTime::<chrono::Utc>::from(transcript_started_at)
                .to_rfc3339(),
            "content": "<USER_REQUEST>\nheadless log prompt\n</USER_REQUEST>",
        });
        std::fs::write(&transcript, format!("{transcript_line}\n"))
            .context("write AntiGravity transcript")?;

        std::fs::write(
            state.join("agy-task.log"),
            format!(
                "I server.go:988] Conversation using project ID: {project_id}\n\
                 I server.go:1017] Created conversation {session_id}\n"
            ),
        )
        .context("write AntiGravity native log")?;
        let projects = state.parent().context("Gemini state parent")?.join("config/projects");
        std::fs::create_dir_all(&projects).context("create AntiGravity project registry")?;
        let project_uri = url::Url::from_file_path(&workspace)
            .map_err(|()| anyhow::anyhow!("workspace path could not become a file URI"))?;
        std::fs::write(
            projects.join(format!("{project_id}.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": project_id,
                "name": "workspace",
                "projectResources": {
                    "resources": [{"folderUri": project_uri.as_str()}]
                }
            }))?,
        )
        .context("write AntiGravity project metadata")?;

        let correlated = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("log_project_match={correlated:?}"))?;
        anyhow::ensure!(
            correlated.as_ref().and_then(|value| value.session_id.as_deref()) == Some(session_id),
            "log/project-correlated AntiGravity transcript was not accepted: {correlated:?}; {}",
            log.failure_hint()
        );

        let foreign_uri = url::Url::from_file_path(&foreign_workspace)
            .map_err(|()| anyhow::anyhow!("foreign path could not become a file URI"))?;
        std::fs::write(
            projects.join(format!("{foreign_project_id}.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": foreign_project_id,
                "name": "foreign-workspace",
                "projectResources": {
                    "resources": [{"folderUri": foreign_uri.as_str()}]
                }
            }))?,
        )
        .context("write conflicting AntiGravity project metadata")?;
        std::fs::write(
            state.join("agy-conflict.log"),
            format!(
                "I server.go:988] Conversation using project ID: {foreign_project_id}\n\
                 I server.go:1017] Created conversation {session_id}\n"
            ),
        )
        .context("write conflicting AntiGravity native log")?;

        let conflicting = native_session_file_matching_metadata(
            &transcript,
            &AgentType::AntiGravity,
            &workspace,
            launch_started_at,
        );
        log.append(format!("conflicting_log_mapping={conflicting:?}"))?;
        anyhow::ensure!(
            conflicting.is_none(),
            "conflicting conversation/project mappings must fail closed: {conflicting:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// One synthetic AntiGravity conversation under an isolated `GEMINI_DIR`,
    /// correlated to `workspace` through `history.jsonl`.
    struct AgyRecorderFixture {
        _temp: tempfile::TempDir,
        gemini_dir: PathBuf,
        workspace: PathBuf,
        logs_dir: PathBuf,
        session_id: String,
        prompt: String,
    }

    impl AgyRecorderFixture {
        fn new(prompt: &str) -> Result<Self> {
            let temp = tempfile::tempdir().context("create AntiGravity recorder fixture")?;
            let root = temp.path().canonicalize().context("canonicalize fixture root")?;
            let workspace = root.join("workspace");
            std::fs::create_dir(&workspace).context("create AntiGravity workspace")?;
            let gemini_dir = root.join("home/.gemini");
            let session_id = uuid::Uuid::new_v4().to_string();
            let logs_dir = gemini_dir
                .join("antigravity-cli/brain")
                .join(&session_id)
                .join(".system_generated/logs");
            Ok(Self {
                _temp: temp,
                gemini_dir,
                workspace,
                logs_dir,
                session_id,
                prompt: prompt.to_owned(),
            })
        }

        fn state_dir(&self) -> PathBuf {
            self.gemini_dir.join("antigravity-cli")
        }

        fn full(&self) -> PathBuf {
            self.logs_dir.join(crate::agy_session::source::TRANSCRIPT_FULL_FILE_NAME)
        }

        fn lossy(&self) -> PathBuf {
            self.logs_dir.join(crate::agy_session::source::TRANSCRIPT_FILE_NAME)
        }

        fn env(&self) -> Result<Vec<(String, String)>> {
            Ok(env(&[(
                "GEMINI_DIR",
                self.gemini_dir.to_str().context("UTF-8 GEMINI_DIR")?,
            )]))
        }

        /// The USER_INPUT step plus the prompt-history row that proves
        /// ownership, both stamped `started_at`.
        fn user_input_line(&self, started_at: SystemTime) -> Result<String> {
            std::fs::create_dir_all(&self.logs_dir).context("create AntiGravity logs dir")?;
            let history_timestamp = started_at
                .duration_since(SystemTime::UNIX_EPOCH)
                .context("history timestamp before epoch")?
                .as_millis() as u64;
            let history_line = serde_json::json!({
                "display": self.prompt,
                "timestamp": history_timestamp,
                "workspace": self.workspace.display().to_string(),
            });
            std::fs::write(
                self.state_dir().join("history.jsonl"),
                format!("{history_line}\n"),
            )
            .context("write AntiGravity history")?;
            Ok(serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": chrono::DateTime::<chrono::Utc>::from(started_at).to_rfc3339(),
                "content": format!("<USER_REQUEST>\n{}\n</USER_REQUEST>", self.prompt),
            })
            .to_string())
        }
    }

    /// A PLANNER_RESPONSE step whose prose names the transcript it came from.
    fn agy_planner_line(step_index: u64, content: &str, lossy: bool) -> String {
        let mut line = serde_json::json!({
            "step_index": step_index,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": chrono::Utc::now().to_rfc3339(),
            "content": content,
        });
        if lossy {
            line["truncated_fields"] = serde_json::json!(["content"]);
        }
        line.to_string()
    }

    fn append_line(path: &Path, line: &str) -> Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .with_context(|| format!("open {} for append", path.display()))?;
        writeln!(file, "{line}").with_context(|| format!("append to {}", path.display()))
    }

    fn agent_message_text(event: &SessionFileEvent) -> Option<&str> {
        match &event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => Some(content),
            _ => None,
        }
    }

    /// Receive events until one carries `marker`, or time out.
    async fn recv_until_marker(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        seen: &mut Vec<String>,
        marker: &str,
    ) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = events.recv().await {
                let text = agent_message_text(&event).unwrap_or_default().to_owned();
                seen.push(format!("{:?}", event.entry_type));
                if text.contains(marker) {
                    return Ok(());
                }
            }
            anyhow::bail!("recorder event stream closed before {marker}: {seen:?}")
        })
        .await
        .with_context(|| format!("timed out waiting for {marker}: {seen:?}"))?
    }

    /// Stop the recorder and collect whatever it still drains.
    async fn stop_and_drain(
        stop: &AtomicBool,
        events: &mut mpsc::Receiver<SessionFileEvent>,
        seen: &mut Vec<String>,
    ) -> Result<()> {
        stop.store(true, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(event) = events.recv().await {
                seen.push(format!("{:?}", event.entry_type));
            }
        })
        .await
        .context("recorder did not drain after stop")
    }

    fn occurrences(seen: &[String], marker: &str) -> usize {
        seen.iter().filter(|event| event.contains(marker)).count()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_classification_and_ownership_accept_either_transcript() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-either-transcript-ownership")?;
        let fixture = AgyRecorderFixture::new("either transcript prompt")?;
        let launch_started_at = SystemTime::now();
        let user = fixture.user_input_line(launch_started_at + Duration::from_millis(200))?;
        std::fs::write(fixture.full(), format!("{user}\n")).context("write full transcript")?;
        std::fs::write(fixture.lossy(), format!("{user}\n")).context("write lossy transcript")?;

        for transcript in [fixture.full(), fixture.lossy()] {
            anyhow::ensure!(
                is_native_session_file(&transcript, &AgentType::AntiGravity),
                "{} was not classified as an AntiGravity session file; {}",
                transcript.display(),
                log.failure_hint()
            );
            let metadata = native_session_file_matching_metadata(
                &transcript,
                &AgentType::AntiGravity,
                &fixture.workspace,
                launch_started_at,
            );
            log.append(format!("{} -> {metadata:?}", transcript.display()))?;
            anyhow::ensure!(
                metadata.as_ref().and_then(|value| value.session_id.as_deref())
                    == Some(fixture.session_id.as_str()),
                "{} was not matched to its launch: {metadata:?}; {}",
                transcript.display(),
                log.failure_hint()
            );
        }
        let other = fixture.logs_dir.join("transcript_other.jsonl");
        anyhow::ensure!(
            !is_native_session_file(&other, &AgentType::AntiGravity)
                && antigravity_session_identity(&other).is_none(),
            "a third file name in the logs directory was accepted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_discovery_keeps_one_transcript_per_conversation() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-collapse-transcripts")?;
        let logs = |id: &str| {
            PathBuf::from("/g/antigravity-cli/brain")
                .join(id)
                .join(".system_generated/logs")
        };
        let (a, b, c) = (logs("a"), logs("b"), logs("c"));
        let full = |dir: &Path| dir.join("transcript_full.jsonl");
        let lossy = |dir: &Path| dir.join("transcript.jsonl");
        let proof = NativeSessionSourceProof {
            session_id: "a".to_owned(),
            parent_session_id: None,
            identity: NativeSessionFileIdentity::default(),
            created: None,
            _inode_pin: None,
            resumed_from: None,
            resumed_store: false,
            forked: None,
        };
        let none_watched = HashMap::new();
        let no_baseline = HashSet::new();
        let mut reported = HashSet::new();

        // Both files: the full one only. Lossy only: the fallback.
        let collapsed = collapse_antigravity_transcripts(
            vec![full(&a), lossy(&a), lossy(&b)],
            &none_watched,
            &no_baseline,
            &mut reported,
        );
        log.append(format!("both_and_fallback={collapsed:?}"))?;
        anyhow::ensure!(
            collapsed == vec![full(&a), lossy(&b)],
            "discovery did not prefer the full transcript or fall back: {collapsed:?}; {}",
            log.failure_hint()
        );

        // A pinned lossy source stays pinned when its full sibling appears,
        // and the late appearance is reported once.
        let watched_lossy = HashMap::from([(lossy(&a), proof.clone())]);
        let collapsed = collapse_antigravity_transcripts(
            vec![full(&a), lossy(&a)],
            &watched_lossy,
            &no_baseline,
            &mut reported,
        );
        log.append(format!("late_full={collapsed:?} reported={reported:?}"))?;
        anyhow::ensure!(
            collapsed == vec![lossy(&a)] && reported.contains(&lossy(&a)),
            "a pinned lossy transcript was switched or the late full file went unreported: \
             {collapsed:?}; {}",
            log.failure_hint()
        );

        // A pinned full source keeps its lossy sibling out.
        let watched_full = HashMap::from([(full(&a), proof)]);
        let collapsed = collapse_antigravity_transcripts(
            vec![full(&a), lossy(&a)],
            &watched_full,
            &no_baseline,
            &mut reported,
        );
        anyhow::ensure!(
            collapsed == vec![full(&a)],
            "a pinned full transcript admitted its lossy sibling: {collapsed:?}; {}",
            log.failure_hint()
        );

        // A conversation with a pre-spawn transcript is dropped even when the
        // other file is new.
        let baseline = HashSet::from([lossy(&c)]);
        let collapsed = collapse_antigravity_transcripts(
            vec![full(&b), full(&c)],
            &none_watched,
            &baseline,
            &mut reported,
        );
        log.append(format!("baseline_sibling={collapsed:?}"))?;
        anyhow::ensure!(
            collapsed == vec![full(&b)],
            "a pre-spawn conversation became eligible through its new sibling: {collapsed:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Both transcripts exist from the start: the recording carries the full
    /// content, each step exactly once, and the second file is not a second
    /// session (no ambiguity, no fail-closed).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_recorder_tails_the_full_transcript_once() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-recorder-tails-full")?;
        let fixture = AgyRecorderFixture::new("record the full transcript")?;
        let plan = prepare_recorder_session_watcher(
            &AgentType::AntiGravity,
            &fixture.env()?,
            &fixture.workspace,
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::AntiGravity, plan, Arc::clone(&stop))
                .context("AntiGravity recorder watcher unavailable")?;

        let user = fixture.user_input_line(SystemTime::now())?;
        let full_step = agy_planner_line(1, "FULL_STEP_ONE complete output", false);
        let lossy_step = agy_planner_line(1, "LOSSY_STEP_ONE", true);
        std::fs::write(fixture.lossy(), format!("{user}\n{lossy_step}\n"))
            .context("write lossy transcript")?;
        std::fs::write(fixture.full(), format!("{user}\n{full_step}\n"))
            .context("write full transcript")?;

        let mut seen = Vec::new();
        recv_until_marker(&mut events, &mut seen, "FULL_STEP_ONE").await?;
        let full_step_two = agy_planner_line(2, "FULL_STEP_TWO", false);
        append_line(
            &fixture.lossy(),
            &agy_planner_line(2, "LOSSY_STEP_TWO", true),
        )?;
        append_line(&fixture.full(), &full_step_two)?;
        recv_until_marker(&mut events, &mut seen, "FULL_STEP_TWO").await?;
        let failed_closed = stop.load(Ordering::Relaxed);
        stop_and_drain(&stop, &mut events, &mut seen).await?;
        log.append(format!("failed_closed={failed_closed} events={seen:?}"))?;

        anyhow::ensure!(
            !failed_closed,
            "the second transcript of one conversation failed the recording closed; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            occurrences(&seen, "LOSSY_STEP") == 0,
            "the lossy transcript was recorded next to the full one: {seen:?}; {}",
            log.failure_hint()
        );
        for marker in [
            "FULL_STEP_ONE",
            "FULL_STEP_TWO",
            "record the full transcript",
        ] {
            anyhow::ensure!(
                occurrences(&seen, marker) == 1,
                "{marker} was not recorded exactly once: {seen:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Only `transcript.jsonl` exists when recording starts, so the recorder
    /// falls back to it. When `transcript_full.jsonl` appears later, the
    /// recorder keeps tailing the lossy file: every step is recorded exactly
    /// once, nothing from the full file is replayed, and the recording is not
    /// failed closed as a second session.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_recorder_falls_back_and_ignores_a_late_full_transcript() -> Result<()> {
        let log = RecorderIngestTestLog::new("antigravity-recorder-late-full")?;
        let fixture = AgyRecorderFixture::new("record the lossy fallback")?;
        let plan = prepare_recorder_session_watcher(
            &AgentType::AntiGravity,
            &fixture.env()?,
            &fixture.workspace,
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::AntiGravity, plan, Arc::clone(&stop))
                .context("AntiGravity recorder watcher unavailable")?;

        let user = fixture.user_input_line(SystemTime::now())?;
        let lossy_step_one = agy_planner_line(1, "LOSSY_STEP_ONE", true);
        std::fs::write(fixture.lossy(), format!("{user}\n{lossy_step_one}\n"))
            .context("write lossy transcript")?;

        let mut seen = Vec::new();
        recv_until_marker(&mut events, &mut seen, "LOSSY_STEP_ONE").await?;

        // The full transcript appears mid-recording with the same steps, then
        // both files gain step 2.
        std::fs::write(
            fixture.full(),
            format!("{user}\n{}\n", agy_planner_line(1, "FULL_STEP_ONE", false)),
        )
        .context("write late full transcript")?;
        // Let at least two discovery passes see both files before the next
        // step, so a switch or a fail-closed would have happened by now.
        tokio::time::sleep(DISCOVERY_POLL_INTERVAL * 3).await;
        append_line(
            &fixture.full(),
            &agy_planner_line(2, "FULL_STEP_TWO", false),
        )?;
        append_line(
            &fixture.lossy(),
            &agy_planner_line(2, "LOSSY_STEP_TWO", true),
        )?;
        recv_until_marker(&mut events, &mut seen, "LOSSY_STEP_TWO").await?;
        let failed_closed = stop.load(Ordering::Relaxed);
        stop_and_drain(&stop, &mut events, &mut seen).await?;
        log.append(format!("failed_closed={failed_closed} events={seen:?}"))?;

        anyhow::ensure!(
            !failed_closed,
            "a late transcript_full.jsonl failed the recording closed; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            occurrences(&seen, "FULL_STEP") == 0,
            "the recorder replayed steps from the late full transcript: {seen:?}; {}",
            log.failure_hint()
        );
        for marker in [
            "LOSSY_STEP_ONE",
            "LOSSY_STEP_TWO",
            "record the lossy fallback",
        ] {
            anyhow::ensure!(
                occurrences(&seen, marker) == 1,
                "{marker} was not recorded exactly once: {seen:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_file_classification() {
        assert!(is_native_session_file(
            Path::new("/x/rollout-2026-01-01-abc.jsonl"),
            &AgentType::Codex
        ));
        assert!(is_native_session_file(
            Path::new("/x/abc.rollout.jsonl"),
            &AgentType::Codex
        ));
        assert!(is_native_session_file(
            Path::new("/x/projects/-w/sess.jsonl"),
            &AgentType::ClaudeCode
        ));
        assert!(is_native_session_file(
            Path::new("/x/opencode.db"),
            &AgentType::OpenCode
        ));
        assert!(!is_native_session_file(
            Path::new("/x/notes.txt"),
            &AgentType::Codex
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_discovery_and_metadata_reads_are_resource_bounded() -> Result<()> {
        use std::io::Write as _;

        let log = RecorderIngestTestLog::new("native-discovery-resource-bounds")?;
        let temp = tempfile::TempDir::new().context("create resource-bound fixture")?;
        let root = temp.path().join("sessions");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&root).context("create bounded scan root")?;
        std::fs::create_dir_all(&workspace).context("create bounded scan workspace")?;

        let mut nested = root.clone();
        for index in 0..=NATIVE_SESSION_SCAN_DEPTH_LIMIT {
            nested.push(format!("level-{index}"));
            std::fs::create_dir(&nested).context("create over-depth native directory")?;
        }
        let scan_error = collect_native_session_files(&root, &AgentType::Codex, &mut Vec::new())
            .expect_err("over-depth native tree must fail closed");
        anyhow::ensure!(
            scan_error.kind() == io::ErrorKind::InvalidData,
            "over-depth scan returned the wrong error: {scan_error}; {}",
            log.failure_hint()
        );

        let rollout = temp.path().join("rollout-oversized-metadata.jsonl");
        let mut file = File::create(&rollout).context("create oversized metadata fixture")?;
        file.write_all(&vec![b'x'; NATIVE_SESSION_METADATA_BYTE_LIMIT as usize])?;
        file.write_all(b"\n")?;
        file.write_all(codex_metadata(&workspace, "late-valid-id", SystemTime::now()).as_bytes())?;
        file.sync_all()?;
        let metadata = native_session_file_matching_metadata(
            &rollout,
            &AgentType::Codex,
            &workspace,
            SystemTime::now(),
        );
        log.append(format!("scan_error={scan_error} metadata={metadata:?}"))?;
        anyhow::ensure!(
            metadata.is_none(),
            "ownership metadata beyond the byte limit was accepted; {}",
            log.failure_hint()
        );

        let opencode_created_ms = chrono::Utc::now().timestamp_millis();
        let valid_opencode_metadata = temp.path().join("valid-opencode-session.json");
        let valid_opencode_payload = serde_json::json!({
            "id": "valid-opencode-id",
            "directory": workspace.display().to_string(),
            "time": {"created": opencode_created_ms},
        });
        std::fs::write(
            &valid_opencode_metadata,
            serde_json::to_vec(&valid_opencode_payload)?,
        )
        .context("write valid OpenCode metadata fixture")?;
        let valid_declared = declared_opencode_metadata(&valid_opencode_metadata);
        anyhow::ensure!(
            valid_declared.session_id.as_deref() == Some("valid-opencode-id")
                && valid_declared.cwd.as_deref() == Some(workspace.as_path())
                && valid_declared.session_started_at.is_some(),
            "bounded OpenCode ownership metadata was not preserved: {valid_declared:?}; {}",
            log.failure_hint()
        );

        let opencode_metadata = temp.path().join("oversized-opencode-session.json");
        let opencode_payload = serde_json::json!({
            "id": "oversized-opencode-id",
            "directory": workspace.display().to_string(),
            "time": {"created": opencode_created_ms},
            "padding": "x".repeat(NATIVE_SESSION_METADATA_BYTE_LIMIT as usize),
        });
        std::fs::write(&opencode_metadata, serde_json::to_vec(&opencode_payload)?)
            .context("write oversized OpenCode metadata fixture")?;
        let declared = declared_opencode_metadata(&opencode_metadata);
        log.append(format!("opencode_metadata={declared:?}"))?;
        anyhow::ensure!(
            declared == NativeSessionFileMetadata::default(),
            "oversized OpenCode ownership metadata was accepted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_watcher_for_unwatched_agent() {
        assert!(!agent_has_recorder_session_watcher(&AgentType::MockAgent));
        assert!(agent_has_recorder_session_watcher(&AgentType::Codex));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_api_projection_truncates_agent_messages_on_char_boundaries() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "native-api-projection-truncates-agent-messages-on-char-boundaries",
        )?;
        let event = SessionFileEvent::new(
            "utf8-agent-message".to_owned(),
            SessionEntryType::AgentMessage {
                content: "é".repeat(NATIVE_SESSION_AGENT_MESSAGE_MAX_CHARS + 1),
                is_thinking: false,
            },
            0,
            AgentType::ClaudeCode,
        );
        let projected = native_session_file_event_to_api_event(&event)
            .context("agent message should have a REST projection")?;
        let ah_rest_api_contract::SessionEvent::Log(projected) = projected else {
            anyhow::bail!(
                "agent message projected to the wrong event type; {}",
                log.failure_hint()
            );
        };
        let rendered = String::from_utf8(projected.message).with_context(|| {
            format!(
                "truncation split a UTF-8 code point; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!("rendered_chars={}", rendered.chars().count()))?;
        anyhow::ensure!(
            rendered
                == format!(
                    "[session-file:agent] {}...",
                    "é".repeat(NATIVE_SESSION_AGENT_MESSAGE_MAX_CHARS)
                ),
            "agent projection did not preserve the agent-message bound; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_api_projection_correlates_tool_result_name_and_execution_id() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "native-api-projection-correlates-tool-result-name-and-execution-id",
        )?;
        let tool_id = "agy:7:0";
        let tool_use = SessionFileEvent::new(
            "antigravity-tool-use".to_owned(),
            SessionEntryType::ToolUse {
                tool_name: "run_command".to_owned(),
                tool_id: Some(tool_id.to_owned()),
                args: serde_json::json!({"CommandLine": "curl https://example.invalid"}),
            },
            0,
            AgentType::AntiGravity,
        );
        let tool_result = SessionFileEvent::new(
            "antigravity-tool-result".to_owned(),
            SessionEntryType::ToolResult {
                tool_id: tool_id.to_owned(),
                content: "NETWORK_BLOCKED".to_owned(),
                is_error: false,
            },
            1,
            AgentType::AntiGravity,
        );
        let mut projector = NativeSessionApiProjector::default();

        let projected_use = projector.project(&tool_use).context("project tool use")?;
        let projected_result = projector.project(&tool_result).context("project tool result")?;
        let duplicate_result =
            projector.project(&tool_result).context("project duplicate result")?;
        let ah_rest_api_contract::SessionEvent::ToolUse(projected_use) = projected_use else {
            anyhow::bail!(
                "tool use projected to the wrong variant; {}",
                log.failure_hint()
            );
        };
        let ah_rest_api_contract::SessionEvent::ToolResult(projected_result) = projected_result
        else {
            anyhow::bail!(
                "tool result projected to the wrong variant; {}",
                log.failure_hint()
            );
        };
        let ah_rest_api_contract::SessionEvent::ToolResult(duplicate_result) = duplicate_result
        else {
            anyhow::bail!(
                "duplicate result projected to the wrong variant; {}",
                log.failure_hint()
            );
        };
        let use_name = String::from_utf8(projected_use.tool_name)?;
        let use_id = String::from_utf8(projected_use.tool_execution_id)?;
        let result_name = String::from_utf8(projected_result.tool_name)?;
        let result_id = String::from_utf8(projected_result.tool_execution_id)?;
        let duplicate_name = String::from_utf8(duplicate_result.tool_name)?;
        let duplicate_id = String::from_utf8(duplicate_result.tool_execution_id)?;
        log.append(format!(
            "use={use_name}:{use_id} result={result_name}:{result_id} duplicate={duplicate_name}:{duplicate_id}"
        ))?;

        anyhow::ensure!(
            use_name == "run_command"
                && result_name == use_name
                && use_id == tool_id
                && result_id == use_id,
            "correlated projection changed tool identity; {}",
            log.failure_hint()
        );
        // The call took its result, so the duplicate pairs with nothing: it
        // keeps its ID whole and names no tool (FSA2 round C2; before, the
        // ID was split at its first `:` into tool `agy` and ID `7:0`).
        anyhow::ensure!(
            duplicate_name == ah_core::UNNAMED_TOOL && duplicate_id == tool_id,
            "completed tool state was retained after the result; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// FSA2 round C2: a result whose call the projection has not seen keeps
    /// its tool ID whole and names no tool. No reader writes a tool name into
    /// a result's ID any more (OpenCode's `<tool>:<callID>` went in round C),
    /// and the IDs that do hold a `:`, AntiGravity's positional
    /// `agy:<step>:<ordinal>`, have no tool name in them: splitting one made
    /// a tool `agy` with execution ID `3:0`.
    #[test]
    #[serial_test::parallel(env)]
    fn an_uncorrelated_result_keeps_its_id_and_names_no_tool() -> Result<()> {
        let log = RecorderIngestTestLog::new("uncorrelated-result-keeps-its-id")?;
        for (agent, tool_id) in [
            (AgentType::AntiGravity, "agy:3:0"),
            (AgentType::AntiGravity, "agy:unknown:1"),
            (AgentType::ClaudeCode, "toolu_01"),
            (AgentType::OpenCode, "call_abc"),
        ] {
            let result = SessionFileEvent::new(
                "uncorrelated-result".to_owned(),
                SessionEntryType::ToolResult {
                    tool_id: tool_id.to_owned(),
                    content: "output".to_owned(),
                    is_error: false,
                },
                0,
                agent.clone(),
            );
            let stateless = native_session_file_event_to_api_event(&result);
            let projected = NativeSessionApiProjector::default().project(&result);
            for (route, event) in [("stateless", stateless), ("projector", projected)] {
                let Some(ah_rest_api_contract::SessionEvent::ToolResult(event)) = event else {
                    anyhow::bail!(
                        "{route} {tool_id}: not a tool result; {}",
                        log.failure_hint()
                    );
                };
                let name = String::from_utf8(event.tool_name)?;
                let id = String::from_utf8(event.tool_execution_id)?;
                log.append(format!("{agent:?} {route} {tool_id} -> {name} {id}"))?;
                anyhow::ensure!(
                    name == ah_core::UNNAMED_TOOL && id == tool_id,
                    "{route} {tool_id}: projected as tool {name:?}, ID {id:?}; {}",
                    log.failure_hint()
                );
            }
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Stable OpenCode stores every live session in one database. Discovery
    /// must select exactly one launch-owned row and pin its ID; another matching
    /// row makes the store ambiguous and therefore ineligible.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_sqlite_discovery_pins_one_launch_owned_session() -> Result<()> {
        let log = RecorderIngestTestLog::new("opencode-sqlite-discovery-pins-one-session")?;
        let temp = tempfile::TempDir::new().context("create OpenCode fixture")?;
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        std::fs::create_dir_all(&workspace).context("create OpenCode workspace")?;
        std::fs::create_dir_all(&foreign_workspace).context("create foreign workspace")?;
        let database = temp.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&database).context("create OpenCode database")?;
        conn.execute_batch(
            "CREATE TABLE session (\
                id TEXT PRIMARY KEY, directory TEXT NOT NULL, time_created INTEGER NOT NULL\
             );",
        )
        .context("create OpenCode session table")?;
        let launch_started_at = SystemTime::now();
        let created_ms = chrono::Utc::now().timestamp_millis() + 30_000;
        conn.execute(
            "INSERT INTO session (id, directory, time_created) VALUES (?1, ?2, ?3)",
            rusqlite::params!["ses_target", workspace.display().to_string(), created_ms],
        )
        .context("insert target OpenCode session")?;
        conn.execute(
            "INSERT INTO session (id, directory, time_created) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                "ses_foreign",
                foreign_workspace.display().to_string(),
                created_ms
            ],
        )
        .context("insert foreign OpenCode session")?;

        let metadata = native_session_file_matching_metadata(
            &database,
            &AgentType::OpenCode,
            &workspace,
            launch_started_at,
        );
        anyhow::ensure!(
            metadata.as_ref().and_then(|metadata| metadata.session_id.as_deref())
                == Some("ses_target"),
            "one matching OpenCode row was not pinned: {metadata:?}; {}",
            log.failure_hint()
        );

        conn.execute(
            "INSERT INTO session (id, directory, time_created) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                "ses_same_workspace_concurrent",
                workspace.display().to_string(),
                created_ms
            ],
        )
        .context("insert concurrent same-workspace OpenCode session")?;
        let ambiguous = native_session_file_matching_metadata(
            &database,
            &AgentType::OpenCode,
            &workspace,
            launch_started_at,
        );
        let malformed = temp.path().join("malformed.db");
        std::fs::write(&malformed, b"not sqlite").context("write malformed OpenCode database")?;
        let malformed = native_session_file_matching_metadata(
            &malformed,
            &AgentType::OpenCode,
            &workspace,
            launch_started_at,
        );
        log.append(format!(
            "pinned={metadata:?} ambiguous={ambiguous:?} malformed={malformed:?}"
        ))?;
        anyhow::ensure!(
            ambiguous.is_none() && malformed.is_none(),
            "ambiguous or malformed OpenCode state did not fail closed; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn opencode_sqlite_baseline_rejects_preexisting_row_but_accepts_new_session() -> Result<()>
    {
        let log = RecorderIngestTestLog::new("opencode-sqlite-row-baseline")?;
        let temp = tempfile::TempDir::new().context("create OpenCode baseline fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create OpenCode workspace")?;
        let data_home = temp.path().join("data");
        let root = data_home.join("opencode");
        std::fs::create_dir_all(&root).context("create OpenCode data root")?;
        let database = root.join("opencode.db");
        let conn = rusqlite::Connection::open(&database).context("create OpenCode database")?;
        conn.execute_batch(
            "CREATE TABLE session (\
                id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL\
             );\
             CREATE TABLE message (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL, \
                time_created INTEGER NOT NULL\
             );\
             CREATE TABLE part (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL, \
                data TEXT NOT NULL, time_created INTEGER NOT NULL\
             );",
        )
        .context("create OpenCode schema")?;

        let created_ms = chrono::Utc::now().timestamp_millis() + 30_000;
        let insert_session =
            |conn: &rusqlite::Connection, id: &str, sentinel: &str| -> Result<()> {
                let message_id = format!("msg_{id}");
                let part_id = format!("prt_{id}");
                conn.execute(
                    "INSERT INTO session (id, directory, time_created, time_updated) \
                 VALUES (?1, ?2, ?3, ?3)",
                    rusqlite::params![id, workspace.display().to_string(), created_ms],
                )?;
                conn.execute(
                "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    id,
                    serde_json::json!({"role": "user"}).to_string(),
                    created_ms
                ],
            )?;
                conn.execute(
                    "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        part_id,
                        id,
                        message_id,
                        serde_json::json!({"id": part_id, "type": "text", "text": sentinel})
                            .to_string(),
                        created_ms
                    ],
                )?;
                Ok(())
            };
        insert_session(&conn, "ses_preexisting", "PREEXISTING_SQLITE_SENTINEL")?;

        let watcher_env = env(&[(
            "XDG_DATA_HOME",
            data_home.to_str().context("UTF-8 data home")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::OpenCode, &watcher_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
            .context("OpenCode recorder watcher unavailable")?;

        anyhow::ensure!(
            tokio::time::timeout(Duration::from_millis(500), events.recv()).await.is_err(),
            "pre-existing shared-store row was replayed; {}",
            log.failure_hint()
        );
        conn.execute_batch("DELETE FROM part; DELETE FROM message; DELETE FROM session;")
            .context("remove pre-existing OpenCode row")?;
        insert_session(&conn, "ses_current", "CURRENT_SQLITE_SENTINEL")?;

        let event = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if event
                    .raw_json
                    .as_deref()
                    .is_some_and(|raw| raw.contains("CURRENT_SQLITE_SENTINEL"))
                {
                    return Some(event);
                }
            }
            None
        })
        .await
        .with_context(|| format!("wait for current OpenCode row; {}", log.failure_hint()))?
        .with_context(|| format!("OpenCode watcher closed; {}", log.failure_hint()))?;
        log.append(format!("accepted={:?}", event.entry_type))?;
        anyhow::ensure!(
            !event
                .raw_json
                .as_deref()
                .is_some_and(|raw| raw.contains("PREEXISTING_SQLITE_SENTINEL")),
            "pre-existing SQLite payload crossed the row baseline; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// A shared store that was unambiguous at discovery can become ambiguous
    /// later. The recorder must stop all forwarding as soon as a second
    /// launch-valid same-workspace identity appears.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn watched_opencode_store_fails_closed_on_late_identity_ambiguity() -> Result<()> {
        let log = RecorderIngestTestLog::new("opencode-late-identity-ambiguity")?;
        let temp = tempfile::TempDir::new().context("create OpenCode ambiguity fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create OpenCode workspace")?;
        let data_home = temp.path().join("data");
        let root = data_home.join("opencode");
        std::fs::create_dir_all(&root).context("create OpenCode data root")?;
        let database = root.join("opencode.db");
        let conn = rusqlite::Connection::open(&database).context("create OpenCode database")?;
        conn.execute_batch(
            "CREATE TABLE session (\
                id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL\
             );\
             CREATE TABLE message (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL, \
                time_created INTEGER NOT NULL\
             );\
             CREATE TABLE part (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL, \
                data TEXT NOT NULL, time_created INTEGER NOT NULL\
             );",
        )
        .context("create OpenCode schema")?;

        let watcher_env = env(&[(
            "XDG_DATA_HOME",
            data_home.to_str().context("UTF-8 data home")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::OpenCode, &watcher_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::OpenCode, plan, Arc::clone(&stop))
                .context("OpenCode recorder watcher unavailable")?;
        let created_ms = chrono::Utc::now().timestamp_millis() + 30_000;

        let insert_session = |id: &str| -> Result<()> {
            conn.execute(
                "INSERT INTO session (id, directory, time_created, time_updated) \
                 VALUES (?1, ?2, ?3, ?3)",
                rusqlite::params![id, workspace.display().to_string(), created_ms],
            )?;
            Ok(())
        };
        let insert_event = |session_id: &str, suffix: &str, sentinel: &str| -> Result<()> {
            let message_id = format!("msg_{suffix}");
            let part_id = format!("prt_{suffix}");
            conn.execute(
                "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    session_id,
                    serde_json::json!({"role": "user"}).to_string(),
                    created_ms
                ],
            )?;
            conn.execute(
                "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    part_id,
                    session_id,
                    message_id,
                    serde_json::json!({"id": part_id, "type": "text", "text": sentinel})
                        .to_string(),
                    created_ms
                ],
            )?;
            Ok(())
        };

        insert_session("ses_target")?;
        insert_event("ses_target", "initial", "INITIAL_TARGET_SENTINEL")?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if event
                    .raw_json
                    .as_deref()
                    .is_some_and(|raw| raw.contains("INITIAL_TARGET_SENTINEL"))
                {
                    return Some(event);
                }
            }
            None
        })
        .await
        .with_context(|| format!("wait for initial target event; {}", log.failure_hint()))?
        .with_context(|| format!("watcher closed before target event; {}", log.failure_hint()))?;

        insert_session("ses_same_workspace_concurrent")?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "late shared-store ambiguity did not fail closed; {}",
                log.failure_hint()
            )
        })?;

        insert_event("ses_target", "after_ambiguity", "POST_AMBIGUITY_SENTINEL")?;
        let leaked = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if event
                    .raw_json
                    .as_deref()
                    .is_some_and(|raw| raw.contains("POST_AMBIGUITY_SENTINEL"))
                {
                    return true;
                }
            }
            false
        })
        .await
        .with_context(|| {
            format!(
                "watcher did not close after ambiguity; {}",
                log.failure_hint()
            )
        })?;
        anyhow::ensure!(
            !leaked,
            "event crossed the fail-closed identity boundary; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn replaced_shared_sqlite_store_cannot_inherit_pre_spawn_trust() -> Result<()> {
        let log = RecorderIngestTestLog::new("replaced-shared-sqlite-store-is-rejected")?;
        let temp = tempfile::TempDir::new().context("create SQLite replacement fixture")?;
        let workspace = temp.path().join("workspace");
        let data_home = temp.path().join("data");
        let root = data_home.join("opencode");
        std::fs::create_dir_all(&workspace).context("create replacement workspace")?;
        std::fs::create_dir_all(&root).context("create OpenCode data root")?;
        let database = root.join("opencode.db");

        let initialize = |path: &Path, session_id: &str, sentinel: &str| -> Result<()> {
            let conn = rusqlite::Connection::open(path)
                .with_context(|| format!("create OpenCode database {}", path.display()))?;
            conn.execute_batch(
                "CREATE TABLE session (\
                    id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
                    time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL\
                 );\
                 CREATE TABLE message (\
                    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL, \
                    time_created INTEGER NOT NULL\
                 );\
                 CREATE TABLE part (\
                    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL, \
                    data TEXT NOT NULL, time_created INTEGER NOT NULL\
                 );",
            )?;
            let created_ms = chrono::Utc::now().timestamp_millis() + 30_000;
            let message_id = format!("msg_{session_id}");
            let part_id = format!("prt_{session_id}");
            conn.execute(
                "INSERT INTO session (id, directory, time_created, time_updated) \
                 VALUES (?1, ?2, ?3, ?3)",
                rusqlite::params![session_id, workspace.display().to_string(), created_ms],
            )?;
            conn.execute(
                "INSERT INTO message (id, session_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    session_id,
                    serde_json::json!({"role": "user"}).to_string(),
                    created_ms
                ],
            )?;
            conn.execute(
                "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    part_id,
                    session_id,
                    message_id,
                    serde_json::json!({"id": part_id, "type": "text", "text": sentinel})
                        .to_string(),
                    created_ms
                ],
            )?;
            Ok(())
        };

        initialize(&database, "ses_preexisting", "PREEXISTING_STORE")?;
        let watcher_env = env(&[(
            "XDG_DATA_HOME",
            data_home.to_str().context("UTF-8 data home")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::OpenCode, &watcher_env, &workspace)?;
        let displaced = root.join("opencode.pre-spawn.db");
        std::fs::rename(&database, &displaced).context("displace pre-spawn database")?;
        initialize(&database, "ses_replacement", "REPLACEMENT_STORE_SENTINEL")?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
            .context("OpenCode recorder watcher unavailable")?;
        let received = tokio::time::timeout(Duration::from_millis(900), events.recv()).await;
        log.append(format!(
            "database={} displaced={} received={received:?}",
            database.display(),
            displaced.display()
        ))?;
        anyhow::ensure!(
            !matches!(received, Ok(Some(_))),
            "a replacement SQLite store inherited baseline trust; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// The filesystem identity is the only thing standing between "the agent
    /// appended to its rollout" and "the rollout was rotated away and a new
    /// file took its name". It must therefore be *discriminating* (two distinct
    /// files never collide) and *stable* (the same file observed twice compares
    /// equal). This pins both halves on every platform, and in particular
    /// guards the Windows `GetFileInformationByHandle` path against silently
    /// degrading to a constant — which would disable rotation detection.
    #[test]
    #[serial_test::parallel(env)]
    fn native_file_identity_distinguishes_files_and_is_stable() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("native-file-identity-distinguishes-files-and-is-stable")?;
        let temp = tempfile::TempDir::new().context("create identity fixture directory")?;
        let first_path = temp.path().join("rollout-first.jsonl");
        let second_path = temp.path().join("rollout-second.jsonl");
        // Byte-identical contents, written back to back: `len` and `modified`
        // may well coincide, so only a real filesystem identity can tell these
        // two files apart.
        let contents = codex_user_message("identity fixture");
        std::fs::write(&first_path, &contents).context("write first identity fixture")?;
        std::fs::write(&second_path, &contents).context("write second identity fixture")?;

        let identity = |path: &Path| -> Result<NativeSessionFileIdentity> {
            let metadata =
                std::fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
            Ok(native_session_file_identity(path, &metadata))
        };

        let first = identity(&first_path)?;
        let first_again = identity(&first_path)?;
        let second = identity(&second_path)?;
        log.append(format!(
            "first={first:?} first_again={first_again:?} second={second:?}"
        ))?;

        anyhow::ensure!(
            first != NativeSessionFileIdentity::default(),
            "native file identity is unavailable (zeroed) for {}: {first:?}; {}",
            first_path.display(),
            log.failure_hint()
        );
        anyhow::ensure!(
            first == first_again,
            "the same file yielded two identities: {first:?} vs {first_again:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            first != second,
            "two distinct files share a filesystem identity, so a rotated \
             session file would be mistaken for an appended one: {first:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Atomic replacement is a new byte stream even when its metadata claims
    /// the same workspace and a launch-adjacent timestamp. A running forwarder
    /// must stop rather than cross into the replacement session.
    #[test]
    #[serial_test::parallel(env)]
    fn replaced_codex_rollout_invalidates_pinned_source() -> Result<()> {
        let log = RecorderIngestTestLog::new("replaced-codex-rollout-invalidates-pinned-source")?;
        let temp = tempfile::TempDir::new().context("create replacement fixture directory")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create replacement workspace")?;
        let baseline_path = temp.path().join("rollout.jsonl");
        let replacement_path = temp.path().join("replacement.jsonl");
        let launch_started_at = SystemTime::now();
        std::fs::write(&baseline_path, codex_session(&workspace, "target"))
            .context("write baseline rollout")?;
        let expected_metadata =
            native_session_file_declared_metadata(&baseline_path, &AgentType::Codex);
        let expected_session_id = expected_metadata.session_id.context("target session ID")?;
        let previous = native_session_file_identity(
            &baseline_path,
            &std::fs::metadata(&baseline_path).context("baseline metadata")?,
        );
        anyhow::ensure!(
            native_session_source_still_matches(
                &baseline_path,
                &AgentType::Codex,
                &workspace,
                launch_started_at,
                &expected_session_id,
                None,
                previous,
            ),
            "valid source did not satisfy its initial proof; {}",
            log.failure_hint()
        );

        std::fs::write(
            &replacement_path,
            codex_session(&workspace, "foreign replacement"),
        )
        .context("write replacement rollout")?;
        std::fs::remove_file(&baseline_path).context("remove original rollout")?;
        std::fs::rename(&replacement_path, &baseline_path).context("replace rollout path")?;
        let replacement = native_session_file_identity(
            &baseline_path,
            &std::fs::metadata(&baseline_path).context("replacement metadata")?,
        );
        anyhow::ensure!(
            previous != replacement,
            "fixture files unexpectedly share identity; {}",
            log.failure_hint()
        );
        let accepted = native_session_source_still_matches(
            &baseline_path,
            &AgentType::Codex,
            &workspace,
            launch_started_at,
            &expected_session_id,
            None,
            previous,
        );
        log.append(format!(
            "previous={previous:?} replacement={replacement:?} accepted={accepted}"
        ))?;
        anyhow::ensure!(
            !accepted,
            "replacement inherited the original source proof; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn same_size_copilot_replacement_cannot_inherit_recorder_source_proof() -> Result<()> {
        let log = RecorderIngestTestLog::new("copilot-same-size-replacement-source-proof")?;
        let temp = tempfile::TempDir::new().context("create Copilot replacement fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).context("create Copilot replacement workspace")?;
        let session_id = uuid::Uuid::new_v4().to_string();
        let session_dir = temp.path().join("session-state").join(&session_id);
        let events = session_dir.join("events.jsonl");
        let replacement = session_dir.join("events.replacement");
        std::fs::create_dir_all(&session_dir).context("create Copilot replacement session")?;
        let original = copilot_session(&workspace, &session_id, "TARGET_USER_A", "TARGET_REPLY_A");
        let rotated = copilot_session(&workspace, &session_id, "ALIEN__USER_B", "ALIEN__REPLY_B");
        anyhow::ensure!(
            original.len() == rotated.len(),
            "same-size replacement fixture diverged; {}",
            log.failure_hint()
        );
        std::fs::write(&events, original).context("write original Copilot events")?;
        let launch_started_at = SystemTime::now() - Duration::from_secs(1);
        let proof = native_session_file_source_proof(
            &events,
            &AgentType::Copilot,
            &workspace,
            launch_started_at,
        )
        .context("establish original Copilot source proof")?;
        std::fs::write(&replacement, rotated).context("write replacement Copilot events")?;
        std::fs::remove_file(&events).context("remove original Copilot events")?;
        std::fs::rename(&replacement, &events).context("replace Copilot events path")?;
        let still_matches =
            proof.still_matches(&events, &AgentType::Copilot, &workspace, launch_started_at);
        log.append(format!(
            "events={}\nsession_id={session_id}\nproof={proof:?}\nstill_matches={still_matches}",
            events.display()
        ))?;
        anyhow::ensure!(
            !still_matches,
            "same-size Copilot replacement inherited pinned recorder trust; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// An identity match against the pre-spawn baseline is a baseline file only
    /// when the creation times agree (or one is unknown). The inode-reuse case
    /// is simulated: the candidate carries a baseline `(dev, ino)` but was
    /// created later, as a new file given a deleted baseline file's number is.
    #[test]
    #[serial_test::parallel(env)]
    fn baseline_identity_match_with_a_later_creation_time_is_a_recycled_inode() -> Result<()> {
        let log = RecorderIngestTestLog::new("baseline-recycled-inode-identity")?;
        let reused = NativeSessionFileIdentity {
            primary: 7,
            secondary: 42,
        };
        let unknown_birth = NativeSessionFileIdentity {
            primary: 7,
            secondary: 43,
        };
        let before = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let after = before + Duration::from_millis(1);
        let mut baseline = NativeSessionWatchBaseline::default();
        baseline.identities.insert(reused, Some(before));
        baseline.identities.insert(unknown_birth, None);
        let cases = [
            ("recycled", reused, Some(after), false),
            ("renamed", reused, Some(before), true),
            ("candidate_birth_unknown", reused, None, true),
            ("baseline_birth_unknown", unknown_birth, Some(after), true),
            (
                "unrelated",
                NativeSessionFileIdentity {
                    primary: 7,
                    secondary: 44,
                },
                Some(after),
                false,
            ),
        ];
        for (case, identity, created, expected) in cases {
            let held = baseline.holds_object(identity, created);
            log.append(format!("{case}: held={held}"))?;
            anyhow::ensure!(
                held == expected,
                "{case}: holds_object={held}, expected {expected}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// A pre-spawn rollout renamed within the watched root keeps its identity
    /// and creation time, so it stays a baseline object.
    #[test]
    #[serial_test::parallel(env)]
    fn renamed_baseline_rollout_stays_a_baseline_object() -> Result<()> {
        let log = RecorderIngestTestLog::new("renamed-baseline-rollout-stays-baseline")?;
        let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/29");
        std::fs::create_dir_all(&sessions).context("create Codex sessions directory")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create expected workspace")?;
        let original = sessions.join("rollout-before.jsonl");
        std::fs::write(&original, codex_session(&workspace, "pre-spawn"))
            .context("write pre-spawn rollout")?;
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        let plan = prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)?;
        let renamed = sessions.join("rollout-after.jsonl");
        std::fs::rename(&original, &renamed).context("rename pre-spawn rollout")?;
        let metadata = std::fs::symlink_metadata(&renamed).context("stat renamed rollout")?;
        let identity = native_session_file_identity(&renamed, &metadata);
        let created = metadata.created().ok();
        let held = plan.baseline.holds_object(identity, created);
        log.append(format!(
            "identity={identity:?} created={created:?} held={held}"
        ))?;
        anyhow::ensure!(
            held,
            "a renamed pre-spawn rollout must stay ineligible; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// ext4 hands a deleted file's inode number to the next file it creates,
    /// so a session file created after a pre-spawn file is deleted can carry
    /// that file's `(dev, ino)`. The recorder must still record it. APFS does
    /// not reuse numbers that quickly, so the reuse is simulated in the
    /// baseline: the new rollout's identity is entered with the deleted
    /// file's creation time, exactly what a recycled number leaves behind.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn new_rollout_given_a_deleted_baseline_files_inode_is_recorded() -> Result<()> {
        let log = RecorderIngestTestLog::new("new-rollout-recycled-baseline-inode")?;
        let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/29");
        std::fs::create_dir_all(&sessions).context("create Codex sessions directory")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create expected workspace")?;
        let deleted = sessions.join("rollout-deleted.jsonl");
        std::fs::write(&deleted, codex_session(&workspace, "pre-spawn"))
            .context("write pre-spawn rollout")?;
        // The fix tells a recycled inode number apart by the creation (birth)
        // time, so the test needs a filesystem that reports one; without it
        // the recorder keeps its identity-only behaviour, which this test
        // cannot tell from the fix. Skip, visibly, rather than fail or pass.
        if let Err(error) =
            std::fs::symlink_metadata(&deleted).context("stat pre-spawn rollout")?.created()
        {
            let reason = format!(
                "the filesystem under {} reports no file creation (birth) time ({error}); the \
                 recycled-inode check needs one",
                temp.path().display()
            );
            log.append(format!("result=skipped reason={reason}"))?;
            {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "SKIP: new_rollout_given_a_deleted_baseline_files_inode_is_recorded: {reason}"
                );
            }
            ci_skip_tracker::skip!(reason.as_str());
        }
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        let mut plan =
            prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)?;
        let deleted_metadata = std::fs::symlink_metadata(&deleted).context("stat pre-spawn")?;
        let deleted_identity = native_session_file_identity(&deleted, &deleted_metadata);
        let deleted_created = plan
            .baseline
            .identities
            .remove(&deleted_identity)
            .context("the pre-spawn rollout is in the baseline")?;
        anyhow::ensure!(
            deleted_created.is_some(),
            "the filesystem reports a creation time, but the baseline did not record it; {}",
            log.failure_hint()
        );
        std::fs::remove_file(&deleted).context("delete pre-spawn rollout")?;

        // ext4 stamps birth times from the coarse kernel clock (one tick is
        // milliseconds) and recycles the deleted inode at once, so a file
        // written right after the delete can carry the deleted file's
        // identity AND birth time: that is indistinguishable from the deleted
        // file, not the recycled number this test is about. Recreate it until
        // the clock has moved past the deleted file's birth time. A launch
        // cannot hit that tie: every baseline file was born before the
        // pre-spawn baseline scan, and the agent creates its rollout only
        // after it has been spawned and started up, which takes far longer
        // than one tick. Were it to happen anyway, the rollout would be
        // skipped (not recorded), never a pre-spawn file adopted.
        //
        // Each attempt writes a file of a new name: NTFS "tunnels" a deleted
        // file's creation time to a file created under the same name in the
        // same directory within 15 seconds, so recreating one name would
        // hand every retry the tied birth time of the first attempt
        // (<https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/file-system-tunneling-capabilities>).
        // Codex names every rollout uniquely, so a launch never meets that.
        let mut attempts = 0;
        let (current, current_metadata) = loop {
            let current = sessions.join(format!("rollout-current-{attempts}.jsonl"));
            std::fs::write(&current, codex_session(&workspace, "current recording"))
                .context("write current rollout")?;
            let metadata = std::fs::symlink_metadata(&current).context("stat current")?;
            if metadata.created().ok() != deleted_created {
                break (current, metadata);
            }
            attempts += 1;
            anyhow::ensure!(
                attempts < 100,
                "the current rollout keeps the deleted file's birth time; {}",
                log.failure_hint()
            );
            std::fs::remove_file(&current).context("delete same-tick current rollout")?;
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let current_identity = native_session_file_identity(&current, &current_metadata);
        plan.baseline.identities.insert(current_identity, deleted_created);
        log.append(format!(
            "deleted={deleted_identity:?}@{deleted_created:?} current={current_identity:?}@{:?}",
            current_metadata.created().ok()
        ))?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        let event = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.recv().await {
                if matches!(event.entry_type, SessionEntryType::UserMessage { .. }) {
                    return Some(event);
                }
            }
            None
        })
        .await
        .with_context(|| {
            format!(
                "the new rollout was skipped as a baseline file; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("recorder watcher closed; {}", log.failure_hint()))?;
        stop.store(true, Ordering::Relaxed);
        log.append(format!("first_event={:?}", event.entry_type))?;
        anyhow::ensure!(
            matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content.contains("current recording")
            ),
            "unexpected first event {:?}; {}",
            event.entry_type,
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A recorder must not replay or retain one open descriptor per historical
    /// Codex rollout. Mutation after the baseline is not ownership proof, even
    /// when the old header has a launch-adjacent timestamp.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn codex_baseline_ignores_historical_rollouts_and_bounds_descriptors() -> Result<()> {
        const HISTORICAL_FILES: usize = 256;
        let log = RecorderIngestTestLog::new(
            "codex-baseline-ignores-historical-rollouts-and-bounds-descriptors",
        )?;
        let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/29");
        std::fs::create_dir_all(&sessions).context("create isolated Codex sessions directory")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create expected workspace")?;

        for index in 0..HISTORICAL_FILES {
            let path = sessions.join(format!("rollout-{index:04}-historical.jsonl"));
            std::fs::write(&path, codex_session(&workspace, "historical recording"))
                .with_context(|| format!("write historical rollout {}", path.display()))?;
        }
        let preexisting_path = sessions.join("rollout-preexisting-current-metadata.jsonl");
        std::fs::write(
            &preexisting_path,
            codex_session(&workspace, "preexisting initial payload"),
        )
        .context("write launch-adjacent pre-existing rollout")?;
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        let plan = prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)?;
        log.append(format!(
            "sessions={} historical_files={} baseline_files={}",
            sessions.display(),
            HISTORICAL_FILES,
            plan.baseline.files.len()
        ))?;
        anyhow::ensure!(
            plan.baseline.files.len() == HISTORICAL_FILES + 1,
            "pre-spawn baseline missed historical rollouts: expected {}, got {}; {}",
            HISTORICAL_FILES + 1,
            plan.baseline.files.len(),
            log.failure_hint()
        );

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        use std::io::Write as _;
        let mut preexisting = std::fs::OpenOptions::new()
            .append(true)
            .open(&preexisting_path)
            .context("open pre-existing rollout for mutation")?;
        preexisting
            .write_all(codex_user_message("PREEXISTING_MUTATION").as_bytes())
            .context("mutate pre-existing rollout after launch")?;
        preexisting.sync_all().context("sync pre-existing mutation")?;
        drop(preexisting);
        let current_path = sessions.join("rollout-zzzz-current.jsonl");
        std::fs::write(
            &current_path,
            codex_session(&workspace, "current recording"),
        )
        .with_context(|| format!("write current rollout {}", current_path.display()))?;

        let event = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if matches!(event.entry_type, SessionEntryType::UserMessage { .. }) {
                    return Some(event);
                }
            }
            None
        })
        .await
        .with_context(|| format!("wait for current rollout event; {}", log.failure_hint()))?
        .with_context(|| format!("recorder watcher closed; {}", log.failure_hint()))?;
        log.append(format!(
            "first_event_offset={} first_event={:?}",
            event.file_offset, event.entry_type
        ))?;
        anyhow::ensure!(
            matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content == "current recording"
            ),
            "historical or pre-existing rollout was replayed before the current recording: {:?}; {}",
            event.entry_type,
            log.failure_hint()
        );

        #[cfg(target_os = "linux")]
        {
            let descriptors = open_descriptors_below(&sessions)?;
            log.append(format!("open_session_descriptors={descriptors:?}"))?;
            anyhow::ensure!(
                descriptors.len() <= 2,
                "recorder retained descriptors for historical rollouts: {descriptors:?}; {}",
                log.failure_hint()
            );
        }

        stop.store(true, Ordering::Relaxed);
        drop(events);
        #[cfg(target_os = "linux")]
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if open_descriptors_below(&sessions)?.is_empty() {
                    return Result::<()>::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "watcher descriptors were not released; {}",
                log.failure_hint()
            )
        })??;
        log.append("result=ok")?;
        Ok(())
    }

    /// An isolated Codex home with two rollouts already there, one of them
    /// the session a launch resumes (Fleet-Session-Archive FSA7).
    struct ResumedRolloutFixture {
        temp: tempfile::TempDir,
        workspace: PathBuf,
        sessions: PathBuf,
        resumed: PathBuf,
        other: PathBuf,
    }

    impl ResumedRolloutFixture {
        fn new() -> Result<Self> {
            let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
            let sessions = temp.path().join(".codex/sessions/2026/10/25");
            std::fs::create_dir_all(&sessions).context("create Codex sessions directory")?;
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace).context("create workspace")?;
            let resumed = sessions.join("rollout-resumed.jsonl");
            std::fs::write(&resumed, codex_session(&workspace, "RESUMED-HISTORY"))
                .context("write the resumed rollout")?;
            let other = sessions.join("rollout-other.jsonl");
            std::fs::write(&other, codex_session(&workspace, "OTHER-HISTORY"))
                .context("write another rollout")?;
            Ok(Self {
                temp,
                workspace,
                sessions,
                resumed,
                other,
            })
        }

        fn env(&self) -> Result<Vec<(String, String)>> {
            Ok(env(&[(
                "CODEX_HOME",
                self.temp.path().join(".codex").to_str().context("UTF-8 Codex home")?,
            )]))
        }

        fn prepare(&self, resumed: &Path) -> io::Result<NativeSessionWatchPlan> {
            prepare_recorder_session_watcher_resuming(
                &AgentType::Codex,
                &self.env().map_err(io::Error::other)?,
                &self.workspace,
                Some(resumed),
            )
        }
    }

    fn append(path: &Path, text: &str) -> Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .with_context(|| format!("open {} for appending", path.display()))?;
        file.write_all(text.as_bytes()).context("append")?;
        file.sync_all().context("sync")
    }

    /// The transcript a launcher names as the resumed session is followed
    /// from the length it had when the launch was prepared: what the child
    /// appends is forwarded, byte-exactly from that offset, and neither the
    /// history it held nor anything appended to another pre-existing
    /// transcript is.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_resumed_transcript_is_followed_from_its_pre_spawn_length_only() -> Result<()> {
        let log = RecorderIngestTestLog::new("resumed-transcript-followed-from-its-length")?;
        let fixture = ResumedRolloutFixture::new()?;
        let start_offset = std::fs::metadata(&fixture.resumed).context("resumed length")?.len();
        let plan = fixture.prepare(&fixture.resumed)?;
        log.append(format!(
            "resumed={} start_offset={start_offset}",
            fixture.resumed.display()
        ))?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        append(&fixture.resumed, &codex_user_message("RESUMED-NEW-TURN"))?;
        append(&fixture.other, &codex_user_message("OTHER-MUTATION"))?;
        let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .with_context(|| format!("wait for the resumed turn; {}", log.failure_hint()))?
            .with_context(|| format!("the watcher closed; {}", log.failure_hint()))?;
        stop.store(true, Ordering::Relaxed);
        let mut forwarded = vec![first];
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_secs(15), events.recv()).await
        {
            forwarded.push(event);
        }
        let messages: Vec<(u64, String)> = forwarded
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => {
                    Some((event.file_offset, content.clone()))
                }
                _ => None,
            })
            .collect();
        log.append(format!("forwarded={messages:?}"))?;
        anyhow::ensure!(
            messages == vec![(start_offset, "RESUMED-NEW-TURN".to_string())],
            "only the appended turn, at the pre-spawn length, may be forwarded: {messages:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            forwarded.iter().all(|event| event.file_offset >= start_offset),
            "an event of the history was forwarded: {forwarded:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Decision 3 (operator, 2026-11-13; `specs/AHR-Event-Fusion.md` rule 3,
    /// "Each attribution decision is recorded in the AHR"): the transcript
    /// the launcher names as the session the launch resumes is logged as
    /// followed for that reason, once.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_a_resumed_transcript_is_attributed_as_resumed() -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-resumed-attribution")?;
        let fixture = ResumedRolloutFixture::new()?;
        let plan = fixture.prepare(&fixture.resumed)?;
        let attribution = plan.attribution_log();
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        append(&fixture.resumed, &codex_user_message("RESUMED-NEW-TURN"))?;
        let _ = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
        stop.store(true, Ordering::Relaxed);
        while let Ok(Some(_)) = tokio::time::timeout(Duration::from_secs(15), events.recv()).await {
        }
        let decisions: Vec<(Option<String>, AttributionReason, bool)> = attribution
            .drain()
            .into_iter()
            .map(|record| (record.transcript, record.reason, record.followed))
            .collect();
        log.append(format!("decisions={decisions:?}"))?;
        anyhow::ensure!(
            decisions
                == [(
                    Some(fixture.resumed.to_string_lossy().into_owned()),
                    AttributionReason::Resumed,
                    true
                )],
            "the resumed transcript is logged once, followed as resumed: {decisions:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Naming a transcript reaches that one file and no other: a file outside
    /// the launch's native homes, a symlink, a sub-agent's transcript, one
    /// declaring another workspace, one that does not end at a record
    /// boundary and an agent whose watcher cannot start at an offset are each
    /// refused before the child would start.
    #[test]
    #[serial_test::parallel(env)]
    fn naming_a_resumed_transcript_reaches_no_other_file() -> Result<()> {
        let log = RecorderIngestTestLog::new("resumed-transcript-reaches-no-other-file")?;
        let fixture = ResumedRolloutFixture::new()?;
        let outside = fixture.temp.path().join("rollout-outside.jsonl");
        std::fs::write(&outside, codex_session(&fixture.workspace, "OUTSIDE"))?;
        let link = fixture.sessions.join("rollout-link.jsonl");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&fixture.resumed, &link)?;
        let subagent = fixture.sessions.join("rollout-subagent.jsonl");
        std::fs::write(
            &subagent,
            codex_session_with_lineage(
                &fixture.workspace,
                &uuid::Uuid::new_v4().to_string(),
                Some(&uuid::Uuid::new_v4().to_string()),
                "SUBAGENT",
            ),
        )?;
        let elsewhere = fixture.temp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere)?;
        let foreign = fixture.sessions.join("rollout-foreign.jsonl");
        std::fs::write(&foreign, codex_session(&elsewhere, "FOREIGN"))?;
        let partial = fixture.sessions.join("rollout-partial.jsonl");
        let mut unterminated = codex_session(&fixture.workspace, "PARTIAL");
        unterminated.push_str(r#"{"type":"response_item""#);
        std::fs::write(&partial, unterminated)?;

        let mut cases = vec![
            (&outside, io::ErrorKind::PermissionDenied),
            (&subagent, io::ErrorKind::InvalidInput),
            (&foreign, io::ErrorKind::InvalidInput),
            (&partial, io::ErrorKind::InvalidData),
        ];
        if cfg!(unix) {
            cases.push((&link, io::ErrorKind::InvalidInput));
        }
        for (path, kind) in cases {
            let refused = fixture.prepare(path).err().with_context(|| {
                format!("{} was accepted; {}", path.display(), log.failure_hint())
            })?;
            log.append(format!("{} -> {refused}", path.display()))?;
            anyhow::ensure!(
                refused.kind() == kind,
                "{}: expected {kind:?}, got {refused}; {}",
                path.display(),
                log.failure_hint()
            );
        }
        let gemini = prepare_recorder_session_watcher_resuming(
            &AgentType::Gemini,
            &env(&[("HOME", fixture.temp.path().to_str().context("UTF-8 home")?)]),
            &fixture.workspace,
            Some(&fixture.resumed),
        )
        .err()
        .context("a Gemini follow was accepted")?;
        anyhow::ensure!(
            gemini.kind() == io::ErrorKind::Unsupported,
            "{gemini}; {}",
            log.failure_hint()
        );
        // The named file itself is accepted, and takes nothing else with it.
        let plan = fixture.prepare(&fixture.resumed)?;
        anyhow::ensure!(
            plan.resumed.as_ref().is_some_and(
                |resumed| resumed.path == fixture.resumed.canonicalize().expect("canonical")
            ),
            "the resumed source is the named file; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The forwarder's last gate: an event of a resumed transcript before the
    /// length it was followed from (a rewritten or truncated file read again
    /// from the start) is never forwarded, and fails the source closed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_event_before_the_resumed_offset_fails_the_source_closed() -> Result<()> {
        let fixture = ResumedRolloutFixture::new()?;
        let mut plan = fixture.prepare(&fixture.resumed)?;
        let resumed = plan.resumed.take().context("the resumed source")?;
        let start_offset = resumed.start_offset;
        let (tx, mut rx) = mpsc::channel(4);
        let context = NativeSessionForwardContext {
            stop: Arc::new(AtomicBool::new(false)),
            attention: ForwarderAttention::new().subscribe(),
            tail_nudger: None,
            wakeups: Arc::default(),
            failed_notice: Arc::default(),
            session_file: resumed.path.clone(),
            agent: AgentType::Codex,
            expected_cwd: plan.expected_cwd.clone(),
            launch_started_at: plan.launch_started_at,
            source_proof: NativeSessionSourceProof {
                session_id: resumed.session_id.clone(),
                parent_session_id: None,
                identity: resumed.identity,
                created: resumed.created,
                _inode_pin: resumed.inode_pin.clone(),
                resumed_from: Some(start_offset),
                resumed_store: false,
                forked: None,
            },
            ownership_locks: Arc::clone(&plan.ownership_locks),
            fail_closed: Arc::new(AtomicBool::new(false)),
            main_followed: None,
            fork_history: None,
        };
        let event = |offset: u64| {
            SessionFileEvent::new(
                format!("e{offset}"),
                SessionEntryType::UserMessage {
                    content: "x".to_string(),
                },
                offset,
                AgentType::Codex,
            )
        };
        anyhow::ensure!(
            forward_event(&tx, &context, event(start_offset)).await,
            "an event at the offset is forwarded"
        );
        anyhow::ensure!(rx.recv().await.is_some(), "it reached the recorder");
        anyhow::ensure!(
            !forward_event(&tx, &context, event(0)).await,
            "an event of the history is not forwarded"
        );
        anyhow::ensure!(
            context.fail_closed.load(Ordering::Relaxed) && context.stop.load(Ordering::Relaxed),
            "the source failed closed"
        );
        anyhow::ensure!(
            !forward_event(&tx, &context, event(start_offset + 1)).await,
            "nothing more is forwarded from a failed-closed source"
        );
        Ok(())
    }

    /// What a followed resumed transcript forwards in `window`: the
    /// user-message contents and every event's offset.
    async fn forwarded_within(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        window: Duration,
    ) -> Vec<(u64, Option<String>)> {
        let mut forwarded = Vec::new();
        let deadline = tokio::time::Instant::now() + window;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
            let content = match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(content.clone()),
                _ => None,
            };
            forwarded.push((event.file_offset, content));
        }
        forwarded
    }

    /// A named transcript that is a hard link is refused: the same object
    /// would also be reachable from a path the launch does not record (here a
    /// file outside its native homes), so naming it is not a claim on one
    /// transcript alone.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_hard_linked_resumed_transcript_is_refused() -> Result<()> {
        let log = RecorderIngestTestLog::new("resumed-transcript-hard-link")?;
        let fixture = ResumedRolloutFixture::new()?;
        let outside = fixture.temp.path().join("rollout-outside.jsonl");
        std::fs::write(&outside, codex_session(&fixture.workspace, "OUTSIDE"))?;
        let linked = fixture.sessions.join("rollout-hardlink.jsonl");
        std::fs::hard_link(&outside, &linked)?;
        let refused = fixture.prepare(&linked).err().with_context(|| {
            format!(
                "a hard-linked transcript was accepted; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!("{} -> {refused}", linked.display()))?;
        anyhow::ensure!(
            refused.kind() == io::ErrorKind::InvalidInput
                && refused.to_string().contains("hard link"),
            "expected the hard-link refusal, got {refused}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The named transcript replaced between the launch's preparation and the
    /// follow (renamed away, another file with the same content put at its
    /// path): neither the replacement nor the original, appended to under its
    /// new name, is forwarded.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_transcript_replaced_before_the_follow_forwards_nothing() -> Result<()> {
        let log = RecorderIngestTestLog::new("resumed-transcript-replaced")?;
        let fixture = ResumedRolloutFixture::new()?;
        let plan = fixture.prepare(&fixture.resumed)?;
        let moved = fixture.sessions.join("rollout-moved-away.jsonl");
        std::fs::rename(&fixture.resumed, &moved)?;
        std::fs::write(&fixture.resumed, std::fs::read(&moved)?)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        append(&fixture.resumed, &codex_user_message("REPLACEMENT-TURN"))?;
        append(&moved, &codex_user_message("MOVED-ORIGINAL-TURN"))?;
        let forwarded = forwarded_within(&mut events, Duration::from_secs(3)).await;
        stop.store(true, Ordering::Relaxed);
        log.append(format!("forwarded={forwarded:?}"))?;
        anyhow::ensure!(
            forwarded.is_empty(),
            "a replaced transcript forwarded events: {forwarded:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The named transcript truncated while it is followed and grown again
    /// past its start offset with other records: nothing of the rewrite is
    /// forwarded (the watcher reads it from below the start offset, which fails
    /// the source closed), and nothing after it either.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_transcript_truncated_and_regrown_forwards_nothing_more() -> Result<()> {
        let log = RecorderIngestTestLog::new("resumed-transcript-truncated")?;
        let fixture = ResumedRolloutFixture::new()?;
        let start_offset = std::fs::metadata(&fixture.resumed)?.len();
        let original = std::fs::read_to_string(&fixture.resumed)?;
        let plan = fixture.prepare(&fixture.resumed)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        append(&fixture.resumed, &codex_user_message("LEGITIMATE-TURN"))?;
        let first = forwarded_within(&mut events, Duration::from_secs(5)).await;
        anyhow::ensure!(
            first.iter().any(|(offset, content)| *offset == start_offset
                && content.as_deref() == Some("LEGITIMATE-TURN")),
            "the appended turn is forwarded first: {first:?}; {}",
            log.failure_hint()
        );
        // Truncate in place (the same filesystem object), let the watcher see
        // it, then grow it past the start offset with other records.
        std::fs::OpenOptions::new().write(true).open(&fixture.resumed)?.set_len(0)?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The same history (same session, same workspace), so only the
        // offsets tell the rewrite apart from the transcript that was named.
        let mut rewrite = original.clone();
        while (rewrite.len() as u64) <= start_offset + 256 {
            rewrite.push_str(&codex_user_message("REWRITTEN-TURN"));
        }
        append(&fixture.resumed, &rewrite)?;
        append(&fixture.resumed, &codex_user_message("AFTER-THE-REWRITE"))?;
        let after = forwarded_within(&mut events, Duration::from_secs(3)).await;
        stop.store(true, Ordering::Relaxed);
        log.append(format!("first={first:?} after={after:?}"))?;
        anyhow::ensure!(
            after.is_empty(),
            "a truncated and regrown transcript forwarded events: {after:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Production `ah codex` launches receive both a generic child `HOME` and
    /// an explicit `AH_HOME`; the wrapper writes rollouts below the latter.
    /// A delegated rollout has its own thread ID and must join the pinned
    /// recording only through Codex's declared `parent_thread_id` lineage.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn codex_wrapper_home_records_lineage_bound_subagents() -> Result<()> {
        let log = RecorderIngestTestLog::new("codex-wrapper-home-lineage-subagents")?;
        let temp = tempfile::TempDir::new().context("create Codex wrapper-home fixture")?;
        let workspace = temp.path().join("workspace");
        let ah_home = temp.path().join("ah-home");
        let child_home = temp.path().join("home");
        std::fs::create_dir_all(&workspace).context("create Codex workspace")?;
        let watcher_env = env(&[
            ("AH_HOME", ah_home.to_str().context("UTF-8 AH_HOME")?),
            ("HOME", child_home.to_str().context("UTF-8 child HOME")?),
        ]);
        let plan = prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)?;
        let managed_root = ah_home.join("agents/codex/.codex/sessions/2026/08/05");
        std::fs::create_dir_all(&managed_root).context("create managed Codex date directory")?;
        let root_id = uuid::Uuid::new_v4().to_string();
        let child_id = uuid::Uuid::new_v4().to_string();
        let root_path = managed_root.join(format!("rollout-root-{root_id}.jsonl"));
        let child_path = managed_root.join(format!("rollout-child-{child_id}.jsonl"));

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
            .context("Codex recorder watcher unavailable")?;
        std::fs::write(
            &root_path,
            codex_session_with_lineage(&workspace, &root_id, None, "CODEX_ROOT_BEFORE"),
        )
        .context("write Codex root rollout")?;

        let first = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if let SessionEntryType::UserMessage { content } = event.entry_type {
                    return Some(content);
                }
            }
            None
        })
        .await
        .with_context(|| format!("wait for Codex root event; {}", log.failure_hint()))?
        .with_context(|| {
            format!(
                "Codex watcher closed before root event; {}",
                log.failure_hint()
            )
        })?;
        anyhow::ensure!(
            first == "CODEX_ROOT_BEFORE",
            "unexpected first Codex payload {first:?}; {}",
            log.failure_hint()
        );

        std::fs::write(
            &child_path,
            codex_session_with_lineage(&workspace, &child_id, Some(&root_id), "CODEX_CHILD"),
        )
        .context("write Codex child rollout")?;
        use std::io::Write as _;
        let mut root = std::fs::OpenOptions::new()
            .append(true)
            .open(&root_path)
            .context("open Codex root rollout for append")?;
        root.write_all(codex_user_message("CODEX_ROOT_AFTER").as_bytes())
            .context("append Codex root payload")?;
        root.sync_all().context("sync Codex root append")?;

        let mut remaining =
            HashSet::from(["CODEX_CHILD".to_owned(), "CODEX_ROOT_AFTER".to_owned()]);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !remaining.is_empty() {
                let Some(event) = events.recv().await else {
                    break;
                };
                if let SessionEntryType::UserMessage { content } = event.entry_type {
                    remaining.remove(&content);
                }
            }
        })
        .await
        .with_context(|| format!("wait for Codex family events; {}", log.failure_hint()))?;
        log.append(format!(
            "root={} child={} remaining={remaining:?}",
            root_path.display(),
            child_path.display()
        ))?;
        anyhow::ensure!(
            remaining.is_empty(),
            "Codex family recording lost lineage-bound events {remaining:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// Claude sidechains share the main session ID but live in a canonical
    /// nested path. Both sources can be present before the first discovery
    /// poll, as happens for short delegated turns, and must be drained without
    /// admitting an arbitrary second same-workspace transcript.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_wrapper_home_records_canonical_sidechain_family() -> Result<()> {
        let log = RecorderIngestTestLog::new("claude-wrapper-home-canonical-sidechain-family")?;
        let temp = tempfile::TempDir::new().context("create Claude wrapper-home fixture")?;
        let workspace = temp.path().join("workspace");
        let ah_home = temp.path().join("ah-home");
        let child_home = temp.path().join("home");
        std::fs::create_dir_all(&workspace).context("create Claude workspace")?;
        let watcher_env = env(&[
            ("AH_HOME", ah_home.to_str().context("UTF-8 AH_HOME")?),
            ("HOME", child_home.to_str().context("UTF-8 child HOME")?),
        ]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let project = ah_home.join("agents/claude/.claude/projects/encoded-workspace");
        let session_id = uuid::Uuid::new_v4().to_string();
        let main_path = project.join(format!("{session_id}.jsonl"));
        let sidechain_dir = project.join(&session_id).join("subagents");
        let sidechain_path = sidechain_dir.join("agent-reviewer.jsonl");
        std::fs::create_dir_all(&sidechain_dir).context("create Claude sidechain directory")?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        std::fs::write(
            &main_path,
            claude_user_message_with_lineage(
                &workspace,
                &session_id,
                false,
                None,
                "CLAUDE_ROOT_BEFORE",
            ),
        )
        .context("write Claude main transcript")?;
        std::fs::write(
            &sidechain_path,
            claude_user_message_with_lineage(
                &workspace,
                &session_id,
                true,
                Some("reviewer"),
                "CLAUDE_SIDECHAIN",
            ),
        )
        .context("write Claude sidechain transcript")?;
        use std::io::Write as _;
        let mut main = std::fs::OpenOptions::new()
            .append(true)
            .open(&main_path)
            .context("open Claude main transcript for append")?;
        main.write_all(
            claude_user_message_with_lineage(
                &workspace,
                &session_id,
                false,
                None,
                "CLAUDE_ROOT_AFTER",
            )
            .as_bytes(),
        )
        .context("append Claude main payload")?;
        main.sync_all().context("sync Claude main append")?;

        let mut remaining = HashSet::from([
            "CLAUDE_ROOT_BEFORE".to_owned(),
            "CLAUDE_SIDECHAIN".to_owned(),
            "CLAUDE_ROOT_AFTER".to_owned(),
        ]);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !remaining.is_empty() {
                let Some(event) = events.recv().await else {
                    break;
                };
                if let SessionEntryType::UserMessage { content } = event.entry_type {
                    remaining.remove(&content);
                }
            }
        })
        .await
        .with_context(|| format!("wait for Claude family events; {}", log.failure_hint()))?;
        log.append(format!(
            "main={} sidechain={} remaining={remaining:?}",
            main_path.display(),
            sidechain_path.display()
        ))?;
        anyhow::ensure!(
            remaining.is_empty(),
            "Claude family recording lost canonical sidechain events {remaining:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// Regression for the production cross-session leak: a foreign Claude
    /// session may be created and appended concurrently under the same native
    /// home, but its declared workspace is not the recorder's workspace and no
    /// payload from it may cross the watcher channel.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_concurrent_foreign_workspace_never_enters_target_stream() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "claude-concurrent-foreign-workspace-never-enters-target-stream",
        )?;
        let temp = tempfile::TempDir::new().context("create isolated Claude home")?;
        let target_workspace = temp.path().join("target-workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        std::fs::create_dir_all(&target_workspace).context("create target workspace")?;
        std::fs::create_dir_all(&foreign_workspace).context("create foreign workspace")?;
        let claude_config = temp.path().join("claude-config");
        let projects = claude_config.join("projects");
        let target_dir = projects.join("target");
        let foreign_dir = projects.join("foreign");
        std::fs::create_dir_all(&target_dir).context("create target project directory")?;
        std::fs::create_dir_all(&foreign_dir).context("create foreign project directory")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            claude_config.to_str().context("UTF-8 Claude config path")?,
        )]);
        let plan = prepare_recorder_session_watcher(
            &AgentType::ClaudeCode,
            &watcher_env,
            &target_workspace,
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;

        let target_path = target_dir.join("target-session.jsonl");
        let foreign_path = foreign_dir.join("foreign-session.jsonl");
        std::fs::write(
            &target_path,
            claude_user_message(&target_workspace, "TARGET_PAYLOAD"),
        )
        .context("write target Claude session")?;
        std::fs::write(
            &foreign_path,
            claude_user_message(&foreign_workspace, "FOREIGN_PAYLOAD_INITIAL"),
        )
        .context("write foreign Claude session")?;

        let target_event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .with_context(|| format!("wait for target event; {}", log.failure_hint()))?
            .with_context(|| {
                format!("watcher closed before target event; {}", log.failure_hint())
            })?;
        anyhow::ensure!(
            matches!(
                &target_event.entry_type,
                SessionEntryType::UserMessage { content } if content == "TARGET_PAYLOAD"
            ),
            "first accepted event was not the target payload: {:?}; {}",
            target_event.entry_type,
            log.failure_hint()
        );

        use std::io::Write as _;
        let mut foreign = std::fs::OpenOptions::new()
            .append(true)
            .open(&foreign_path)
            .context("open foreign Claude session for concurrent append")?;
        foreign
            .write_all(
                claude_user_message(&foreign_workspace, "FOREIGN_PAYLOAD_MUTATED").as_bytes(),
            )
            .context("append foreign Claude payload")?;
        foreign.sync_all().context("sync foreign Claude payload")?;

        let mut accepted_after_mutation = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(750);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
                Ok(Some(event)) => accepted_after_mutation.push(event),
                Ok(None) => break,
                Err(_) => {}
            }
        }
        log.append(format!(
            "target={} foreign={} accepted_after_mutation={accepted_after_mutation:?}",
            target_path.display(),
            foreign_path.display()
        ))?;
        anyhow::ensure!(
            accepted_after_mutation.iter().all(|event| {
                !event.raw_json.as_deref().is_some_and(|raw| raw.contains("FOREIGN_PAYLOAD"))
            }),
            "foreign Claude payload crossed the target recorder boundary: {accepted_after_mutation:?}; {}",
            log.failure_hint()
        );

        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_same_workspace_session_ids_are_ambiguous_and_emit_nothing() -> Result<()> {
        let log = RecorderIngestTestLog::new("claude-same-workspace-session-id-ambiguity")?;
        let temp = tempfile::TempDir::new().context("create same-workspace Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let claude_config = temp.path().join("claude-config");
        let project = claude_config.join("projects/target");
        std::fs::create_dir_all(&workspace).context("create target workspace")?;
        std::fs::create_dir_all(&project).context("create Claude project")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            claude_config.to_str().context("UTF-8 Claude config path")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;

        let first = project.join("first.jsonl");
        let second = project.join("second.jsonl");
        std::fs::write(&first, claude_user_message(&workspace, "FIRST_SAME_CWD"))?;
        std::fs::write(&second, claude_user_message(&workspace, "SECOND_SAME_CWD"))?;
        let received = tokio::time::timeout(Duration::from_millis(750), events.recv()).await;
        log.append(format!(
            "first={} second={} received={received:?}",
            first.display(),
            second.display()
        ))?;
        anyhow::ensure!(
            received.is_err(),
            "ambiguous same-workspace native sessions emitted an event; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// The user messages `events` forwards within `window`, and whether its
    /// channel closed (native ingestion ended) meanwhile. Only the Unix NI-M8
    /// cases use it.
    #[cfg(unix)]
    async fn forwarded_messages(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        window: Duration,
    ) -> (Vec<String>, bool) {
        let deadline = tokio::time::Instant::now() + window;
        let mut seen = Vec::new();
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Some(event)) => {
                    if let SessionEntryType::UserMessage { content } = &event.entry_type {
                        seen.push(content.clone());
                    }
                }
                Ok(None) => return (seen, true),
                Err(_) => return (seen, false),
            }
        }
    }

    /// A stand-in for a recorded agent: a live process of its own, which the
    /// test kills when it is dropped (a `sleep`; only the Unix NI-M8 cases use
    /// it).
    #[cfg(unix)]
    struct StandInAgent(std::process::Child);

    #[cfg(unix)]
    impl StandInAgent {
        fn start() -> Result<Self> {
            Ok(Self(
                std::process::Command::new("sleep")
                    .arg("120")
                    .spawn()
                    .context("start a stand-in agent")?,
            ))
        }

        /// One that holds `file` open while it runs, as Codex holds its
        /// rollout.
        #[cfg(target_os = "linux")]
        fn holding_open(file: &Path) -> Result<Self> {
            Ok(Self(
                std::process::Command::new("sh")
                    .args(["-c", "exec 3<\"$1\"; exec sleep 120", "stand-in"])
                    .arg(file)
                    .spawn()
                    .context("start a stand-in agent holding its session file open")?,
            ))
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[cfg(unix)]
    impl Drop for StandInAgent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// NI-M8 (operator decision, 2026-11-12; `specs/AHR-Event-Fusion.md`
    /// § "Native Session Ownership Invariant", rule 3): two recordings of
    /// Claude Code in one config directory and workspace run at once. The
    /// second joins the first's tuple instead of losing native ingestion, and
    /// each forwards the one session its agent's registry entry names, never
    /// the other's; neither stops forwarding because the other's session
    /// appeared.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_concurrent_watchers_follow_only_their_childs_session() -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-concurrent-claude-watchers")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("claude-config");
        let project = config.join("projects/project");
        let registry = config.join("sessions");
        for dir in [&workspace, &project, &registry] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        let (first_agent, second_agent) = (StandInAgent::start()?, StandInAgent::start()?);
        let first =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(first_agent.pid()));
        let second =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)
                .context("a second recording of the same home and workspace joins the first")?
                .with_agent_pid(Some(second_agent.pid()));
        let (first_log, second_log) = (first.attribution_log(), second.attribution_log());
        let stop = Arc::new(AtomicBool::new(false));
        let mut first_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, first, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        let mut second_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, second, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        // Each agent registers as Claude Code does when it starts, then
        // writes its transcript.
        let mut session_ids = Vec::new();
        for (agent, content) in [
            (&first_agent, "FIRST-AGENT"),
            (&second_agent, "SECOND-AGENT"),
        ] {
            let session_id = uuid::Uuid::new_v4().to_string();
            session_ids.push(session_id.clone());
            std::fs::write(
                registry.join(format!("{}.json", agent.pid())),
                serde_json::json!({ "pid": agent.pid(), "sessionId": session_id }).to_string(),
            )
            .context("write a registry entry")?;
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, content),
            )
            .context("write a transcript")?;
        }
        let window = Duration::from_secs(5);
        let ((first_seen, first_closed), (second_seen, second_closed)) = tokio::join!(
            forwarded_messages(&mut first_events, window),
            forwarded_messages(&mut second_events, window)
        );
        stop.store(true, Ordering::Relaxed);
        log.append(format!(
            "first={first_seen:?} closed={first_closed} second={second_seen:?} \
             closed={second_closed}"
        ))?;
        anyhow::ensure!(
            first_seen == ["FIRST-AGENT"] && second_seen == ["SECOND-AGENT"],
            "each recording must forward its own agent's session and only it: first \
             {first_seen:?}, second {second_seen:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !first_closed && !second_closed,
            "another recording's session must not end native ingestion; {}",
            log.failure_hint()
        );
        // Decision 3 (operator, 2026-11-13): each recording logs its own
        // session (the first's own, the companion's joined) and the other's
        // as another's, once each.
        let decisions = |log: &AttributionLog| {
            let mut decisions: Vec<(String, AttributionReason, bool)> = log
                .drain()
                .into_iter()
                .map(|record| {
                    (
                        record.native_session_id.unwrap_or_default(),
                        record.reason,
                        record.followed,
                    )
                })
                .collect();
            decisions.sort_by_key(|(id, _, _)| session_ids.iter().position(|s| s == id));
            decisions
        };
        let (first_decisions, second_decisions) = (decisions(&first_log), decisions(&second_log));
        log.append(format!(
            "first={first_decisions:?} second={second_decisions:?}"
        ))?;
        let (ours, theirs) = (session_ids[0].clone(), session_ids[1].clone());
        anyhow::ensure!(
            first_decisions
                == [
                    (ours.clone(), AttributionReason::Own, true),
                    (theirs.clone(), AttributionReason::Another, false)
                ]
                && second_decisions
                    == [
                        (ours, AttributionReason::Another, false),
                        (theirs, AttributionReason::Joined, true)
                    ],
            "each attribution decision is logged once: first {first_decisions:?}, second \
             {second_decisions:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// NI-M8, an agent other than Claude Code: two Codex recordings of one
    /// home and workspace each forward the rollout their own agent holds
    /// open (Codex's session map, Linux).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_concurrent_codex_watchers_follow_only_their_childs_rollout() -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-concurrent-codex-watchers")?;
        let temp = tempfile::TempDir::new().context("create Codex fixture")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/11/12");
        let workspace = temp.path().join("workspace");
        for dir in [&sessions, &workspace] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        let first = prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)?;
        let second = prepare_recorder_session_watcher(&AgentType::Codex, &watcher_env, &workspace)
            .context("a second recording of the same home and workspace joins the first")?;
        // Each agent writes its rollout and keeps it open while it runs.
        let mut agents = Vec::new();
        for (index, content) in ["FIRST-CODEX", "SECOND-CODEX"].iter().enumerate() {
            let rollout = sessions.join(format!(
                "rollout-2026-11-12T00-00-0{index}-{}.jsonl",
                uuid::Uuid::new_v4()
            ));
            let staging = temp.path().join(format!("staging-{index}.jsonl"));
            std::fs::write(&staging, codex_session(&workspace, content))
                .context("write a rollout")?;
            agents.push((StandInAgent::holding_open(&staging)?, staging, rollout));
        }
        // The rollouts appear in the store only once their agents hold them.
        for (_, staging, _) in &agents {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while crate::native_session_owner::open_descriptor_holders(staging).is_empty() {
                anyhow::ensure!(
                    std::time::Instant::now() < deadline,
                    "the stand-in never opened its rollout"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let first = first.with_agent_pid(Some(agents[0].0.pid()));
        let second = second.with_agent_pid(Some(agents[1].0.pid()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut first_events =
            spawn_recorder_session_watcher(AgentType::Codex, first, stop.clone())
                .context("Codex recorder watcher unavailable")?;
        let mut second_events =
            spawn_recorder_session_watcher(AgentType::Codex, second, stop.clone())
                .context("Codex recorder watcher unavailable")?;
        for (_, staging, rollout) in &agents {
            std::fs::rename(staging, rollout).context("move a rollout into the store")?;
        }
        let window = Duration::from_secs(5);
        let ((first_seen, first_closed), (second_seen, second_closed)) = tokio::join!(
            forwarded_messages(&mut first_events, window),
            forwarded_messages(&mut second_events, window)
        );
        stop.store(true, Ordering::Relaxed);
        log.append(format!(
            "first={first_seen:?} closed={first_closed} second={second_seen:?} \
             closed={second_closed}"
        ))?;
        anyhow::ensure!(
            first_seen == ["FIRST-CODEX"] && second_seen == ["SECOND-CODEX"],
            "each recording must forward its own agent's rollout and only it: first \
             {first_seen:?}, second {second_seen:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !first_closed && !second_closed,
            "another recording's rollout must not end native ingestion; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// NI-M8 (review): a recording run inside another recording's agent (an
    /// agent that runs `ah review` itself) has an agent that descends from
    /// the outer one's. Each session goes to the nearest recording: the outer
    /// recording forwards its own agent's session and not the inner one's,
    /// though the inner agent is its descendant, and the inner recording
    /// forwards its own.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_a_recording_inside_another_recordings_agent_keeps_its_sessions()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-nested-recordings")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("claude-config");
        let project = config.join("projects/project");
        let registry = config.join("sessions");
        for dir in [&workspace, &project, &registry] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        // The outer agent starts the inner one: the inner agent is the outer
        // agent's child.
        let pid_file = temp.path().join("inner.pid");
        let outer_agent = StandInAgent(
            std::process::Command::new("sh")
                .args(["-c", "sleep 120 & echo $! > \"$1\"; wait", "stand-in"])
                .arg(&pid_file)
                .spawn()
                .context("start the outer stand-in agent")?,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let inner_pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "the inner agent never started"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let outer =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(outer_agent.pid()));
        let inner =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(inner_pid));
        let stop = Arc::new(AtomicBool::new(false));
        let mut outer_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, outer, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        let mut inner_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, inner, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        for (pid, content) in [
            (outer_agent.pid(), "OUTER-AGENT"),
            (inner_pid, "INNER-AGENT"),
        ] {
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                registry.join(format!("{pid}.json")),
                serde_json::json!({ "pid": pid, "sessionId": session_id }).to_string(),
            )
            .context("write a registry entry")?;
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, content),
            )
            .context("write a transcript")?;
        }
        let window = Duration::from_secs(5);
        let ((outer_seen, _), (inner_seen, _)) = tokio::join!(
            forwarded_messages(&mut outer_events, window),
            forwarded_messages(&mut inner_events, window)
        );
        stop.store(true, Ordering::Relaxed);
        log.append(format!("outer={outer_seen:?} inner={inner_seen:?}"))?;
        anyhow::ensure!(
            outer_seen == ["OUTER-AGENT"] && inner_seen == ["INNER-AGENT"],
            "each session goes to the nearest recording: outer {outer_seen:?}, inner \
             {inner_seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The fixture of the unnamed-lease tests: a Claude config directory and
    /// workspace, and the registry directory and project directory in it.
    /// Like the rest below, only the Unix unnamed-lease tests use it.
    #[cfg(unix)]
    struct UnnamedLeaseFixture {
        _temp: tempfile::TempDir,
        workspace: PathBuf,
        project: PathBuf,
        registry: PathBuf,
        watcher_env: Vec<(String, String)>,
    }

    #[cfg(unix)]
    impl UnnamedLeaseFixture {
        fn new() -> Result<Self> {
            let temp = tempfile::TempDir::new().context("create Claude fixture")?;
            let workspace = temp.path().join("workspace");
            let config = temp.path().join("claude-config");
            let project = config.join("projects/project");
            let registry = config.join("sessions");
            for dir in [&workspace, &project, &registry] {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("create {}", dir.display()))?;
            }
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 Claude config path")?,
            )]);
            Ok(Self {
                _temp: temp,
                workspace,
                project,
                registry,
                watcher_env,
            })
        }

        fn plan(&self) -> Result<NativeSessionWatchPlan> {
            Ok(prepare_recorder_session_watcher(
                &AgentType::ClaudeCode,
                &self.watcher_env,
                &self.workspace,
            )?)
        }

        /// A session of `agent_pid`, registered and with a transcript.
        fn session_of(&self, agent_pid: u32, content: &str) -> Result<()> {
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                self.registry.join(format!("{agent_pid}.json")),
                serde_json::json!({ "pid": agent_pid, "sessionId": session_id }).to_string(),
            )
            .context("write a registry entry")?;
            std::fs::write(
                self.project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(
                    &self.workspace,
                    &session_id,
                    false,
                    None,
                    content,
                ),
            )
            .context("write a transcript")
        }
    }

    /// Make the lease `plan` holds read as a lease of an older recorder,
    /// which names neither a recorder nor an agent.
    #[cfg(unix)]
    fn blank_lease(plan: &NativeSessionWatchPlan) -> Result<()> {
        for lease in plan.ownership_locks.iter() {
            lease.write_text("").context("blank a held lease")?;
        }
        Ok(())
    }

    /// Run a watcher of `agent_pid` under `grace` against `fixture`, with
    /// `silent` (an unnamed lease) held, and return what it forwarded of its
    /// own session in `window`.
    #[cfg(unix)]
    async fn own_session_followed_beside(
        fixture: &UnnamedLeaseFixture,
        agent_pid: u32,
        grace: Duration,
        window: Duration,
        extra_sessions: &[(u32, &str)],
    ) -> Result<Vec<String>> {
        let plan = fixture
            .plan()?
            .with_agentless_lease_grace(grace)
            .with_agent_pid(Some(agent_pid));
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        fixture.session_of(agent_pid, "OWN-AGENT")?;
        for (pid, content) in extra_sessions {
            fixture.session_of(*pid, content)?;
        }
        let (seen, _) = forwarded_messages(&mut events, window).await;
        stop.store(true, Ordering::Relaxed);
        Ok(seen)
    }

    /// A recording of the workspace holds a lease of an older recorder, which
    /// names neither a recorder nor an agent. It does not leave every other
    /// recording without its own sessions: once the lease has read so for
    /// the grace, the other recording places its session by the registry and
    /// follows it. Before, the unnamed lease counted as "a recording starting
    /// its agent" for as long as it lived (m1, 2026-11-14: no transcript
    /// usage, `$0.00` and `0% ctx` on the status row).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_lease_that_never_names_its_agent_stops_blocking_others_after_the_grace()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("agentless-lease-grace")?;
        let fixture = UnnamedLeaseFixture::new()?;
        let silent = fixture.plan()?;
        blank_lease(&silent)?;
        let agent = StandInAgent::start()?;
        let seen = own_session_followed_beside(
            &fixture,
            agent.pid(),
            Duration::from_secs(1),
            Duration::from_secs(7),
            &[],
        )
        .await?;
        drop(silent);
        log.append(format!("seen={seen:?}"))?;
        anyhow::ensure!(
            seen == ["OWN-AGENT"],
            "a recording must follow its own registered session once an unnamed lease \
             has outlived the grace: saw {seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The other side of the grace: before it has passed, an unnamed lease is
    /// still a recording that may be starting its agent, and no session is
    /// taken as this recording's.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_an_unnamed_lease_blocks_others_until_the_grace_passes() -> Result<()> {
        let log = RecorderIngestTestLog::new("agentless-lease-before-grace")?;
        let fixture = UnnamedLeaseFixture::new()?;
        let silent = fixture.plan()?;
        blank_lease(&silent)?;
        let agent = StandInAgent::start()?;
        let seen = own_session_followed_beside(
            &fixture,
            agent.pid(),
            Duration::from_secs(600),
            Duration::from_secs(4),
            &[],
        )
        .await?;
        drop(silent);
        log.append(format!("seen={seen:?}"))?;
        anyhow::ensure!(
            seen.is_empty(),
            "no session may be followed while an unnamed lease is within its grace: saw \
             {seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A lease that names its recorder, not an agent yet, belongs to a
    /// recording that is not nested in this one's agent (the stand-in is not
    /// a descendant of anything the test started): its sessions cannot be
    /// ours, so this recording places its own at once, with no grace to wait
    /// out. A recorder of this build writes its pid into the lease when it
    /// takes it, so this is every lease of a current recorder.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_lease_naming_an_unrelated_recorder_blocks_no_one() -> Result<()> {
        let log = RecorderIngestTestLog::new("lease-naming-unrelated-recorder")?;
        let fixture = UnnamedLeaseFixture::new()?;
        // `fixture.plan()` names this test process as the recorder in its
        // lease, and the stand-in agent started below is not its ancestor.
        let other = fixture.plan()?;
        let agent = StandInAgent::start()?;
        let seen = own_session_followed_beside(
            &fixture,
            agent.pid(),
            Duration::from_secs(600),
            Duration::from_secs(5),
            &[],
        )
        .await?;
        drop(other);
        log.append(format!("seen={seen:?}"))?;
        anyhow::ensure!(
            seen == ["OWN-AGENT"],
            "an unnamed lease of an unrelated recorder must not hold back this \
             recording's session: saw {seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The negative case: a recording started inside this recording's agent
    /// holds a lease that names its recorder (a descendant of this agent) and
    /// never an agent. After the grace this recording must still not take the
    /// nested recording's session: it stays unplaceable, as before the grace
    /// existed.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_an_outer_recording_never_takes_a_nested_recordings_session() -> Result<()> {
        let log = RecorderIngestTestLog::new("outer-never-takes-nested")?;
        let fixture = UnnamedLeaseFixture::new()?;
        // The outer agent starts the nested recorder and the nested agent.
        let pid_file = fixture.workspace.join("pids");
        let outer_agent = StandInAgent(
            std::process::Command::new("sh")
                .args(["-c", "sleep 120 & echo $! > \"$1\"; wait", "stand-in"])
                .arg(&pid_file)
                .spawn()
                .context("start the outer stand-in agent")?,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let nested_pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            anyhow::ensure!(std::time::Instant::now() < deadline, "no nested process");
            std::thread::sleep(Duration::from_millis(20));
        };
        // The nested recorder holds the tuple's lease, names itself (a
        // descendant of the outer agent) and never an agent.
        let nested = fixture.plan()?;
        for lease in nested.ownership_locks.iter() {
            lease
                .write_text(&lease_text(Some(nested_pid), None))
                .context("name the nested recorder")?;
        }
        let seen = own_session_followed_beside(
            &fixture,
            outer_agent.pid(),
            Duration::from_secs(1),
            Duration::from_secs(6),
            &[(nested_pid, "NESTED-AGENT")],
        )
        .await?;
        drop(nested);
        log.append(format!("seen={seen:?}"))?;
        anyhow::ensure!(
            !seen.iter().any(|message| message == "NESTED-AGENT"),
            "an outer recording must not take a nested recording's session after the \
             grace: saw {seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The first-seen time lasts only while the lease keeps reading unnamed:
    /// a lease that reads unheld or named in between starts over, so a later
    /// recording at the same path (or the blank instant of a rewrite) gets a
    /// grace of its own instead of being passed over at once.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_later_unnamed_lease_at_the_same_path_gets_a_fresh_grace() -> Result<()> {
        let fixture = UnnamedLeaseFixture::new()?;
        let silent = fixture.plan()?;
        blank_lease(&silent)?;
        let agent = StandInAgent::start()?;
        let grace = Duration::from_millis(600);
        let plan = fixture
            .plan()?
            .with_agentless_lease_grace(grace)
            .with_agent_pid(Some(agent.pid()));
        anyhow::ensure!(plan.other_recordings().unknown, "within the grace");
        std::thread::sleep(grace + Duration::from_millis(300));
        anyhow::ensure!(!plan.other_recordings().unknown, "past the grace");

        // The recording ends: the lease reads unheld, and a new recording
        // takes it and is unnamed in its turn.
        drop(silent);
        anyhow::ensure!(!plan.other_recordings().unknown, "unheld lease");
        let later = fixture.plan()?;
        blank_lease(&later)?;
        anyhow::ensure!(
            plan.other_recordings().unknown,
            "a later recording of the same lease path must get a grace of its own"
        );

        // A lease that names its agent in between starts over as well.
        std::thread::sleep(grace + Duration::from_millis(300));
        anyhow::ensure!(!plan.other_recordings().unknown, "past the second grace");
        for lease in later.ownership_locks.iter() {
            lease.record_agent(agent.pid()).context("name an agent")?;
        }
        let _ = plan.other_recordings();
        for lease in later.ownership_locks.iter() {
            lease.write_text("").context("blank again")?;
        }
        anyhow::ensure!(
            plan.other_recordings().unknown,
            "a lease that was named and is blank again gets a fresh grace"
        );
        Ok(())
    }

    /// A shorter text written over a longer one leaves nothing of the longer
    /// one for a reader to find, even before the file is cut.
    #[cfg(unix)]
    #[test]
    fn test_a_shorter_lease_text_leaves_no_stale_agent_behind() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let lease = NativeSessionOwnershipLease::acquire(&temp.path().join("lease"))?;
        lease.write_text(&lease_text(Some(12345), Some(67890)))?;
        lease.write_text(&lease_text(Some(9), None))?;
        let text = std::fs::read_to_string(&lease.path)?;
        anyhow::ensure!(
            parse_lease_text(&text)
                == HeldLease {
                    recorder: Some(9),
                    agent: None
                },
            "stale text after a shorter write: {text:?}"
        );
        Ok(())
    }

    /// A lease file is read back as written, an older recorder's bare agent
    /// pid is still an agent, and garbage names nothing.
    #[test]
    fn test_lease_text_round_trips_and_reads_the_older_format() {
        for (recorder, agent) in [
            (None, None),
            (Some(7), None),
            (Some(7), Some(9)),
            (None, Some(9)),
        ] {
            assert_eq!(
                parse_lease_text(&lease_text(recorder, agent)),
                HeldLease { recorder, agent }
            );
        }
        assert_eq!(
            parse_lease_text("4242\n"),
            HeldLease {
                recorder: None,
                agent: Some(4242)
            }
        );
        assert_eq!(
            parse_lease_text("recorder=x agent=\nnoise"),
            HeldLease {
                recorder: None,
                agent: None
            }
        );
    }

    /// NI-M8: a session no session map names (no registry entry) is followed
    /// by a first recording that is alone on its tuple, as before; once a
    /// second recording has joined the tuple, neither follows one, so no
    /// session is forwarded twice. An agent whose store declares no session
    /// map gets no companion lease: its second recording runs without native
    /// ingestion, as before.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_an_unmapped_session_is_followed_only_alone() -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-unmapped-only-alone")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("claude-config");
        let project = config.join("projects/project");
        for dir in [&workspace, &project] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        let agent = StandInAgent::start()?;
        let transcript = |content: &str| -> Result<()> {
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, content),
            )
            .context("write a transcript")
        };
        let window = Duration::from_secs(4);

        // Alone: followed.
        let alone =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(agent.pid()));
        let alone_log = alone.attribution_log();
        anyhow::ensure!(
            alone.tuples.iter().all(|tuple| tuple.first.is_some()),
            "the recording is its tuple's first; {}",
            log.failure_hint()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let mut alone_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, alone, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        transcript("UNMAPPED-ALONE")?;
        let (alone_seen, _) = forwarded_messages(&mut alone_events, window).await;
        stop.store(true, Ordering::Relaxed);
        drop(alone_events);
        // The watcher keeps its lease until its forwarders stop.
        tokio::time::sleep(Duration::from_secs(1)).await;

        // Joined: followed by neither.
        let first =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(agent.pid()));
        let second =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)
                .context("a second recording joins the first")?
                .with_agent_pid(Some(agent.pid()));
        anyhow::ensure!(
            first.tuples.iter().all(|tuple| tuple.first.is_some())
                && second.tuples.iter().all(|tuple| tuple.first.is_none()),
            "the first plan is its tuple's first recording and the second its companion; {}",
            log.failure_hint()
        );
        let (first_log, second_log) = (first.attribution_log(), second.attribution_log());
        let stop = Arc::new(AtomicBool::new(false));
        let mut first_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, first, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        let mut second_events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, second, stop.clone())
                .context("Claude recorder watcher unavailable")?;
        transcript("UNMAPPED-JOINED")?;
        let ((first_seen, _), (second_seen, _)) = tokio::join!(
            forwarded_messages(&mut first_events, window),
            forwarded_messages(&mut second_events, window)
        );
        stop.store(true, Ordering::Relaxed);

        // No session map: the second recording is refused native ingestion.
        let gemini_env = env(&[("HOME", temp.path().to_str().context("UTF-8 home")?)]);
        let gemini_first =
            prepare_recorder_session_watcher(&AgentType::Gemini, &gemini_env, &workspace);
        let gemini_second =
            prepare_recorder_session_watcher(&AgentType::Gemini, &gemini_env, &workspace);
        let gemini_refused = gemini_second.as_ref().err().map(io::Error::kind);
        log.append(format!(
            "alone={alone_seen:?} first={first_seen:?} second={second_seen:?} \
             gemini_first_ok={} gemini_second={gemini_refused:?}",
            gemini_first.is_ok()
        ))?;
        anyhow::ensure!(
            alone_seen == ["UNMAPPED-ALONE"],
            "a recording alone on its tuple follows an unmapped session: {alone_seen:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            first_seen.is_empty() && second_seen.is_empty(),
            "once a second recording has joined, neither follows an unmapped session: first \
             {first_seen:?}, second {second_seen:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            gemini_first.is_ok() && gemini_refused == Some(io::ErrorKind::WouldBlock),
            "an agent without a session map keeps one recording per tuple; {}",
            log.failure_hint()
        );
        // Decision 3: the decisions logged, one per session and recording.
        let reasons = |log: &AttributionLog| -> Vec<(AttributionReason, bool)> {
            log.drain().into_iter().map(|record| (record.reason, record.followed)).collect()
        };
        let (alone_reasons, first_reasons, second_reasons) = (
            reasons(&alone_log),
            reasons(&first_log),
            reasons(&second_log),
        );
        log.append(format!(
            "alone={alone_reasons:?} first={first_reasons:?} second={second_reasons:?}"
        ))?;
        anyhow::ensure!(
            alone_reasons == [(AttributionReason::UnmappedAlone, true)]
                && first_reasons == [(AttributionReason::Unknown, false)]
                && second_reasons == [(AttributionReason::Unknown, false)],
            "alone, an unmapped session is followed as unmapped-alone; joined, it is unknown \
             to both; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// After `/clear` a Claude Code process runs a new session in a new
    /// top-level transcript, and its registry entry names that session (Claude
    /// Code 2.1.312): the watcher follows it as the session the agent goes on
    /// in. A new top-level transcript the agent's registration does not name
    /// is another session, and native ingestion still fails closed (#682).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_clear_goes_on_in_the_session_its_registration_names() -> Result<()> {
        let log = RecorderIngestTestLog::new("claude-clear-successor")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("claude-config");
        // Claude Code's project directory of the workspace: the only one
        // discovery watches between passes.
        let project =
            config
                .join("projects")
                .join(crate::claude_code::session_store::claude_project_slug(
                    &workspace,
                ));
        let registry = config.join("sessions");
        for dir in [&workspace, &project, &registry] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        // This test's process stands in for the recorded agent: a live pid.
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(std::process::id()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        let register = |session_id: &str| -> Result<()> {
            std::fs::write(
                registry.join(format!("{}.json", std::process::id())),
                serde_json::json!({ "pid": std::process::id(), "sessionId": session_id })
                    .to_string(),
            )
            .context("write the registry entry")
        };
        let transcript = |session_id: &str, content: &str| -> Result<()> {
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, session_id, false, None, content),
            )
            .context("write a transcript")
        };
        // Until `content` has been forwarded, or nothing more comes for 10 s.
        async fn wait_for(
            events: &mut mpsc::Receiver<SessionFileEvent>,
            seen: &mut Vec<String>,
            content: &str,
        ) -> bool {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !seen.iter().any(|message| message == content) {
                match tokio::time::timeout_at(deadline, events.recv()).await {
                    Ok(Some(event)) => {
                        if let SessionEntryType::UserMessage { content } = &event.entry_type {
                            seen.push(content.clone());
                        }
                    }
                    _ => return false,
                }
            }
            true
        }
        let mut seen = Vec::new();

        // Claude Code registers when it starts, before it writes, and runs a
        // while before anyone types `/clear`.
        let first = uuid::Uuid::new_v4().to_string();
        register(&first)?;
        transcript(&first, "BEFORE-CLEAR")?;
        let before = wait_for(&mut events, &mut seen, "BEFORE-CLEAR").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        // `/clear`: the same process now runs a new session.
        let second = uuid::Uuid::new_v4().to_string();
        register(&second)?;
        transcript(&second, "AFTER-CLEAR")?;
        let after = wait_for(&mut events, &mut seen, "AFTER-CLEAR").await;
        // A session the agent's registration does not name: never forwarded,
        // and native ingestion ends.
        transcript(&uuid::Uuid::new_v4().to_string(), "ANOTHER-SESSION")?;
        let another = wait_for(&mut events, &mut seen, "ANOTHER-SESSION").await;
        let closed = matches!(
            tokio::time::timeout(Duration::from_secs(10), events.recv()).await,
            Ok(None)
        );
        stop.store(true, Ordering::Relaxed);
        log.append(format!(
            "before={before} after={after} another={another} closed={closed} seen={seen:?}"
        ))?;
        anyhow::ensure!(
            before && after,
            "the session the agent's registration names after /clear must be followed: {seen:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !another && closed,
            "a session the agent's registration does not name must end native ingestion \
             unforwarded (forwarded: {another}, ended: {closed}): {seen:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A Claude Code process outside the recorded agent's process tree that
    /// names the pinned session (a `claude --resume` started by hand), and
    /// then a new one, is not the agent: its new session is not followed
    /// (#682). It is that process's session, so it does not end the
    /// recording's native ingestion either (NI-M8; `specs/AHR-Event-Fusion.md`
    /// § "Native Session Ownership Invariant", rule 3).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_clear_follows_only_the_recorded_agents_registration() -> Result<()> {
        let log = RecorderIngestTestLog::new("claude-clear-foreign-registration")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("claude-config");
        let project = config.join("projects/project");
        let registry = config.join("sessions");
        for dir in [&workspace, &project, &registry] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        // The recorded agent and a foreign Claude Code process: two live
        // siblings, neither started by the other.
        let mut agent = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .context("start the stand-in for the recorded agent")?;
        let mut foreign = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .context("start a process outside the agent's tree")?;
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                .with_agent_pid(Some(agent.id()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        let register = |pid: u32, session_id: &str| -> Result<()> {
            std::fs::write(
                registry.join(format!("{pid}.json")),
                serde_json::json!({ "pid": pid, "sessionId": session_id }).to_string(),
            )
            .context("write a registry entry")
        };
        let transcript = |session_id: &str, content: &str| -> Result<()> {
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, session_id, false, None, content),
            )
            .context("write a transcript")
        };
        // The recorded agent runs the pinned session.
        let first = uuid::Uuid::new_v4().to_string();
        register(agent.id(), &first)?;
        transcript(&first, "PINNED")?;
        let mut forwarded = Vec::new();
        let mut closed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut switched = false;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
                Ok(Some(event)) => {
                    if let SessionEntryType::UserMessage { content } = &event.entry_type {
                        forwarded.push(content.clone());
                    }
                }
                Ok(None) => {
                    closed = true;
                    break;
                }
                Err(_) => {}
            }
            if !switched && forwarded.iter().any(|message| message == "PINNED") {
                // A process started by hand resumes it, then clears.
                register(foreign.id(), &first)?;
                tokio::time::sleep(Duration::from_millis(500)).await;
                let second = uuid::Uuid::new_v4().to_string();
                register(foreign.id(), &second)?;
                transcript(&second, "FOREIGN-CLEAR")?;
                switched = true;
            }
        }
        stop.store(true, Ordering::Relaxed);
        for child in [&mut agent, &mut foreign] {
            let _ = child.kill();
            let _ = child.wait();
        }
        log.append(format!(
            "switched={switched} closed={closed} forwarded={forwarded:?}"
        ))?;
        anyhow::ensure!(
            switched && !closed && !forwarded.iter().any(|message| message == "FOREIGN-CLEAR"),
            "a registration outside the agent's process tree must not be followed, nor end \
             native ingestion: switched={switched} closed={closed} forwarded={forwarded:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A launch that resumes a Claude Code session by its id
    /// ([`prepare_recorder_session_watcher_resuming_id`]) follows that
    /// session's one transcript from its length, and only when it may: a
    /// session with no transcript here, one whose transcript declares another
    /// session, and one a live process owns are not followed, and the launch
    /// is prepared all the same.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_resumed_by_id_is_followed_only_when_it_may_be() -> Result<()> {
        let log = RecorderIngestTestLog::new("session-resumed-by-id")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create workspace")?;
        let config = temp.path().join("claude-config");
        let project = config.join("projects/project");
        std::fs::create_dir_all(&project).context("create Claude project")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            config.to_str().context("UTF-8 Claude config path")?,
        )]);
        let resumed = "11111111-2222-4333-8444-555555555555";
        let mislabeled = "66666666-7777-4888-8999-aaaaaaaaaaaa";
        let owned = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
        let absent = "00000000-1111-4222-8333-444444444444";
        let transcript = |id: &str, declared: &str, content: &str| -> Result<PathBuf> {
            let path = project.join(format!("{id}.jsonl"));
            std::fs::write(
                &path,
                claude_user_message_with_lineage(&workspace, declared, false, None, content),
            )
            .with_context(|| format!("write {}", path.display()))?;
            Ok(path)
        };
        let resumed_path = transcript(resumed, resumed, "EARLIER")?;
        transcript(mislabeled, resumed, "COPY")?;
        transcript(owned, owned, "LIVE")?;
        // This test's own process is the live one Claude Code registered.
        let registry = config.join("sessions");
        std::fs::create_dir_all(&registry).context("create the session registry")?;
        std::fs::write(
            registry.join(format!("{}.json", std::process::id())),
            serde_json::json!({ "pid": std::process::id(), "sessionId": owned }).to_string(),
        )
        .context("register the live owner")?;

        let prepare = |id: &str| {
            prepare_recorder_session_watcher_resuming_id(
                &AgentType::ClaudeCode,
                &watcher_env,
                &workspace,
                id,
            )
        };
        let expected = (
            resumed_path.canonicalize().context("canonical transcript")?,
            std::fs::metadata(&resumed_path).context("transcript length")?.len(),
        );
        // Each plan holds the lease on this home and workspace: one at a time.
        let followed = prepare(resumed)?.resumed.map(|source| (source.path, source.start_offset));
        log.append(format!("followed={followed:?} expected={expected:?}"))?;
        anyhow::ensure!(
            followed.as_ref() == Some(&expected),
            "the resumed session's transcript must be followed from its length; {}",
            log.failure_hint()
        );
        for (id, what) in [
            (absent, "has no transcript"),
            (mislabeled, "has a transcript declaring another session"),
            (owned, "a live process owns"),
        ] {
            let plan = prepare(id)?;
            log.append(format!("id={id} resumed={}", plan.resumed.is_some()))?;
            anyhow::ensure!(
                plan.resumed.is_none(),
                "a session that {what} must not be followed; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Session-Activity-States.md T0: the plan's
    /// [`NativeSessionWatchPlan::main_transcript_followed`] is set once the
    /// watcher has taken the agent's main transcript and read it to its end,
    /// and only then:
    /// - a resumed transcript handed over by its id is followed at once, with
    ///   nothing written to it (an idle resumed agent);
    /// - a new transcript is followed once it has been found and read;
    /// - a resumed transcript the launch does not take (it declares another
    ///   session) stays in the pre-spawn baseline and is never followed,
    ///   however much the agent appends to it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_main_transcript_is_followed_once_taken_and_read_to_its_end() -> Result<()> {
        let log = RecorderIngestTestLog::new("main-transcript-followed")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create workspace")?;
        // One home per case: each plan holds the lease on its home and workspace.
        let home = |name: &str| -> Result<(PathBuf, Vec<(String, String)>)> {
            let config = temp.path().join(name);
            // Claude Code's project directory of the workspace: the only
            // one discovery watches between passes.
            let project = config.join("projects").join(
                crate::claude_code::session_store::claude_project_slug(&workspace),
            );
            std::fs::create_dir_all(&project).context("create Claude project")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 Claude config path")?,
            )]);
            Ok((project, watcher_env))
        };
        let write = |path: &Path, declared: &str, content: &str| -> Result<()> {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("open {}", path.display()))?;
            file.write_all(
                claude_user_message_with_lineage(&workspace, declared, false, None, content)
                    .as_bytes(),
            )
            .with_context(|| format!("write {}", path.display()))
        };
        // Starts the plan's watcher with a reader that receives everything it
        // forwards, as the recorder does, and returns its follow flag.
        let start = |plan: NativeSessionWatchPlan,
                     stop: Arc<AtomicBool>|
         -> Result<Arc<AtomicBool>> {
            let followed = plan.main_transcript_followed();
            let mut receiver = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop)
                .context("Claude Code has a recorder watcher")?;
            tokio::spawn(async move { while receiver.recv().await.is_some() {} });
            Ok(followed)
        };
        let becomes_set = |flag: Arc<AtomicBool>| async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !flag.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .is_ok()
        };

        let resumed = "11111111-2222-4333-8444-555555555555";
        let (project, watcher_env) = home("claude-resumed")?;
        write(
            &project.join(format!("{resumed}.jsonl")),
            resumed,
            "EARLIER",
        )?;
        let plan = prepare_recorder_session_watcher_resuming_id(
            &AgentType::ClaudeCode,
            &watcher_env,
            &workspace,
            resumed,
        )?;
        anyhow::ensure!(plan.resumed.is_some(), "the resumed transcript is taken");
        let stop_resumed = Arc::new(AtomicBool::new(false));
        let followed = becomes_set(start(plan, Arc::clone(&stop_resumed))?).await;
        log.append(format!("resumed followed={followed}"))?;
        anyhow::ensure!(
            followed,
            "a resumed transcript handed over is followed with nothing written to it; {}",
            log.failure_hint()
        );

        let (project, watcher_env) = home("claude-fresh")?;
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let stop_fresh = Arc::new(AtomicBool::new(false));
        let flag = start(plan, Arc::clone(&stop_fresh))?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = flag.load(Ordering::Relaxed);
        let fresh = "22222222-3333-4444-8555-666666666666";
        write(&project.join(format!("{fresh}.jsonl")), fresh, "NEW")?;
        let followed = becomes_set(flag).await;
        log.append(format!("fresh before={before} followed={followed}"))?;
        anyhow::ensure!(
            !before && followed,
            "a new transcript is followed once found and read, not before; {}",
            log.failure_hint()
        );

        let refused = "33333333-4444-4555-8666-777777777777";
        let (project, watcher_env) = home("claude-refused")?;
        let path = project.join(format!("{refused}.jsonl"));
        write(&path, "44444444-5555-4666-8777-888888888888", "EARLIER")?;
        let plan = prepare_recorder_session_watcher_resuming_id(
            &AgentType::ClaudeCode,
            &watcher_env,
            &workspace,
            refused,
        )?;
        anyhow::ensure!(
            plan.resumed.is_none(),
            "a mislabeled transcript is not taken"
        );
        let stop_refused = Arc::new(AtomicBool::new(false));
        let flag = start(plan, Arc::clone(&stop_refused))?;
        write(&path, refused, "APPENDED")?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let followed = flag.load(Ordering::Relaxed);
        log.append(format!("refused followed={followed}"))?;
        anyhow::ensure!(
            !followed,
            "a transcript left in the pre-spawn baseline is never followed; {}",
            log.failure_hint()
        );

        for stop in [stop_resumed, stop_fresh, stop_refused] {
            stop.store(true, Ordering::Relaxed);
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Session-Activity-States.md T0: the plan's
    /// [`NativeSessionWatchPlan::main_transcript_followed`] is cleared again
    /// when the watcher fails closed after following the main transcript (here
    /// a second launch-valid session appears that no registration names), so
    /// the recorder's state feed stops reporting the ledger's last counts
    /// (issue 2026-11-11, ledger-sourced sessions report no background work
    /// their screens show). A watcher stopped at the end of the session keeps
    /// it set: it drained the transcript.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_main_transcript_is_no_longer_followed_once_the_watcher_fails_closed() -> Result<()>
    {
        let log = RecorderIngestTestLog::new("main-transcript-unfollowed-on-fail-closed")?;
        let temp = tempfile::TempDir::new().context("create Claude fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create workspace")?;
        // One home per case: each plan holds the lease on its home and workspace.
        let home = |name: &str| -> Result<(PathBuf, Vec<(String, String)>)> {
            let config = temp.path().join(name);
            let project = config.join("projects").join(
                crate::claude_code::session_store::claude_project_slug(&workspace),
            );
            std::fs::create_dir_all(&project).context("create Claude project")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 Claude config path")?,
            )]);
            Ok((project, watcher_env))
        };
        let write = |path: &Path, declared: &str, content: &str| -> Result<()> {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("open {}", path.display()))?;
            file.write_all(
                claude_user_message_with_lineage(&workspace, declared, false, None, content)
                    .as_bytes(),
            )
            .with_context(|| format!("write {}", path.display()))
        };
        // Starts the plan's watcher with a reader that receives everything it
        // forwards, as the recorder does, and returns its follow flag.
        let start = |plan: NativeSessionWatchPlan,
                     stop: Arc<AtomicBool>|
         -> Result<Arc<AtomicBool>> {
            let followed = plan.main_transcript_followed();
            let mut receiver = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop)
                .context("Claude Code has a recorder watcher")?;
            tokio::spawn(async move { while receiver.recv().await.is_some() {} });
            Ok(followed)
        };
        let becomes = |flag: Arc<AtomicBool>, wanted: bool| async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while flag.load(Ordering::Relaxed) != wanted {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .is_ok()
        };

        let (project, watcher_env) = home("claude-fails-closed")?;
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = start(plan, Arc::clone(&stop))?;
        let first = "55555555-6666-4777-8888-999999999999";
        write(&project.join(format!("{first}.jsonl")), first, "FIRST")?;
        let followed = becomes(Arc::clone(&flag), true).await;
        let second = "66666666-7777-4888-8999-aaaaaaaaaaaa";
        write(&project.join(format!("{second}.jsonl")), second, "SECOND")?;
        let unfollowed = becomes(Arc::clone(&flag), false).await;
        log.append(format!(
            "failed-closed followed={followed} unfollowed={unfollowed}"
        ))?;
        anyhow::ensure!(
            followed && unfollowed,
            "a watcher that fails closed no longer follows the main transcript; {}",
            log.failure_hint()
        );

        let (project, watcher_env) = home("claude-stopped")?;
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let stop_drained = Arc::new(AtomicBool::new(false));
        let flag = start(plan, Arc::clone(&stop_drained))?;
        let only = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        write(&project.join(format!("{only}.jsonl")), only, "ONLY")?;
        let followed = becomes(Arc::clone(&flag), true).await;
        stop_drained.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let still = flag.load(Ordering::Relaxed);
        log.append(format!("drained followed={followed} still={still}"))?;
        anyhow::ensure!(
            followed && still,
            "a watcher stopped at the session's end keeps the transcript followed; {}",
            log.failure_hint()
        );

        stop.store(true, Ordering::Relaxed);
        log.append("result=ok")?;
        Ok(())
    }

    /// One recording is a tuple's first; a second recording of the same home
    /// and workspace joins it as a companion (Claude Code declares a session
    /// map; rule 3), and another workspace or an isolated home is a tuple of
    /// its own.
    #[test]
    #[serial_test::parallel(env)]
    fn same_workspace_shared_home_is_joined_but_isolated_homes_are_independent() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "same-workspace-shared-home-is-joined-but-isolated-homes-are-independent",
        )?;
        let temp = tempfile::TempDir::new().context("create ownership fixture")?;
        let workspace = temp.path().join("workspace");
        let other_workspace = temp.path().join("other-workspace");
        std::fs::create_dir_all(&workspace).context("create ownership workspace")?;
        std::fs::create_dir_all(&other_workspace).context("create other ownership workspace")?;
        let first_home = temp.path().join("claude-first");
        let second_home = temp.path().join("claude-second");
        let first_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            first_home.to_str().context("UTF-8 first home")?,
        )]);
        let second_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            second_home.to_str().context("UTF-8 second home")?,
        )]);

        let first =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &first_env, &workspace)?;
        let different_workspace =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &first_env, &other_workspace)?;
        let joined =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &first_env, &workspace)
                .context("a second recording of the same home and workspace joins the first")?;
        let isolated =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &second_env, &workspace)?;
        let first_recordings = |plan: &NativeSessionWatchPlan| {
            plan.tuples.iter().map(|tuple| tuple.first.is_some()).collect::<Vec<_>>()
        };
        log.append(format!(
            "shared_root={:?} different_workspace_root={:?} isolated_root={:?} first={:?} \
             different_workspace={:?} joined={:?} isolated={:?}",
            first.roots,
            different_workspace.roots,
            isolated.roots,
            first_recordings(&first),
            first_recordings(&different_workspace),
            first_recordings(&joined),
            first_recordings(&isolated)
        ))?;
        anyhow::ensure!(
            first_recordings(&first) == [true]
                && first_recordings(&different_workspace) == [true]
                && first_recordings(&isolated) == [true]
                && first_recordings(&joined) == [false],
            "only the second recording of one home and workspace is a companion; {}",
            log.failure_hint()
        );
        drop((first, different_workspace, joined, isolated));
        log.append("result=ok")?;
        Ok(())
    }

    /// Every entry below `dir`, recursively.
    fn tree_entries(dir: &Path) -> Result<Vec<PathBuf>> {
        let mut entries = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path.clone());
                }
                entries.push(path);
            }
        }
        entries.sort();
        Ok(entries)
    }

    /// Preparing a watcher writes nothing into the agent's native home: a
    /// host-home launch's native home is the caller's own `~/.claude`, under
    /// which Agent Harbor writes nothing (`specs/Credentials-Management.md`
    /// § "Stored accounts with the host HOME"). The missing `projects` root is
    /// not created, and the ownership lease is a file in the per-user lease
    /// directory, held for the plan's lifetime and keyed by the root, the
    /// agent and the workspace (`specs/AHR-Event-Fusion.md`, "Native Session
    /// Ownership Invariant", rule 3).
    #[test]
    #[serial_test::parallel(env)]
    fn preparing_a_watcher_writes_nothing_into_the_native_home() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("preparing-a-watcher-writes-nothing-into-the-native-home")?;
        let temp = tempfile::TempDir::new().context("create lease location fixture")?;
        let workspace = temp.path().join("workspace");
        let other_workspace = temp.path().join("other-workspace");
        std::fs::create_dir_all(&workspace).context("create lease workspace")?;
        std::fs::create_dir_all(&other_workspace).context("create other lease workspace")?;
        let home = temp.path().join("claude-home");
        std::fs::create_dir_all(&home).context("create Claude home")?;
        std::fs::write(home.join("settings.json"), "{}").context("write Claude settings")?;
        let claude_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            home.to_str().context("UTF-8 Claude home")?,
        )]);
        let before = tree_entries(&home)?;

        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &claude_env, &workspace)?;
        let after = tree_entries(&home)?;
        let lease_dir = native_session_lease_dir()?;
        let root = plan.roots.first().context("plan has a native root")?.clone();
        let lease = ownership_lease_path(
            &lease_dir,
            &root,
            &AgentType::ClaudeCode,
            &plan.expected_cwd,
        );
        let other_lease = ownership_lease_path(
            &lease_dir,
            &root,
            &AgentType::ClaudeCode,
            &other_workspace.canonicalize()?,
        );
        log.append(format!(
            "root={} lease={} other_lease={} before={before:?} after={after:?}",
            root.display(),
            lease.display(),
            other_lease.display()
        ))?;
        anyhow::ensure!(
            before == after,
            "preparing the watcher wrote into the native home: {before:?} -> {after:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            root == home.canonicalize()?.join("projects"),
            "the missing root {} is not watched at its canonical path; {}",
            root.display(),
            log.failure_hint()
        );
        anyhow::ensure!(
            lease.starts_with(&lease_dir) && !lease.starts_with(temp.path()),
            "lease {} is not in the lease directory {}; {}",
            lease.display(),
            lease_dir.display(),
            log.failure_hint()
        );
        anyhow::ensure!(
            lease != other_lease,
            "two workspaces share one lease; {}",
            log.failure_hint()
        );
        let probe = open_ownership_lock(&lease)?;
        let contended = probe.try_lock_exclusive().expect_err("the plan holds its lease");
        anyhow::ensure!(
            is_lock_contention(&contended),
            "the lease is not held by the plan: {contended}; {}",
            log.failure_hint()
        );
        drop(plan);
        probe.try_lock_exclusive().context("the lease is released with the plan")?;
        log.append("result=ok")?;
        Ok(())
    }

    /// A launch before the agent creates its native root and a launch after
    /// contend on one lease: the lease is keyed by the root's canonical path,
    /// which the root has before it exists. So the second launch is the
    /// first's companion on that one tuple, and the first knows it has been
    /// joined: neither follows a session no session map names, so no session
    /// is attributed to both (rule 3; before NI-M8 the second launch was
    /// refused instead).
    #[test]
    #[serial_test::parallel(env)]
    fn a_root_created_after_one_launch_still_excludes_the_next() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("a-root-created-after-one-launch-still-excludes-the-next")?;
        let temp = tempfile::TempDir::new().context("create late-root lease fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create late-root workspace")?;
        let home = temp.path().join("claude-home");
        let claude_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            home.to_str().context("UTF-8 Claude home")?,
        )]);

        let mut first =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &claude_env, &workspace)?;
        anyhow::ensure!(
            !home.exists(),
            "preparing the watcher created the native home; {}",
            log.failure_hint()
        );
        std::fs::create_dir_all(home.join("projects")).context("create Claude projects root")?;
        let second =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &claude_env, &workspace)
                .context("a second launch of the same home and workspace joins the first")?;
        let same_tuple = first.tuples.len() == 1
            && second.tuples.len() == 1
            && first.tuples[0].lease == second.tuples[0].lease;
        let second_is_companion = second.tuples.iter().all(|tuple| tuple.first.is_none());
        let first_joined = first
            .tuples
            .iter_mut()
            .all(|tuple| tuple.first.as_mut().is_some_and(CompanionLeases::joined));
        log.append(format!(
            "roots={:?} same_tuple={same_tuple} second_is_companion={second_is_companion} \
             first_joined={first_joined}",
            first.roots
        ))?;
        anyhow::ensure!(
            same_tuple && second_is_companion && first_joined,
            "the created root must not escape the first launch's lease: the second launch \
             must be the first's companion on one tuple, and the first must see it; {}",
            log.failure_hint()
        );
        drop((first, second));
        log.append("result=ok")?;
        Ok(())
    }

    /// A root the agent creates after launch is pinned when it first appears,
    /// and its new session is recorded.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_root_created_after_launch_is_discovered() -> Result<()> {
        let log = RecorderIngestTestLog::new("a-root-created-after-launch-is-discovered")?;
        let temp = tempfile::TempDir::new().context("create late-root discovery fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create late-root workspace")?;
        let home = temp.path().join("claude-home");
        let claude_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            home.to_str().context("UTF-8 Claude home")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &claude_env, &workspace)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;

        // Polls see the root missing first, then present.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let project = home.join("projects").join("late");
        std::fs::create_dir_all(&project).context("create late Claude project")?;
        let session = project.join("late-session.jsonl");
        std::fs::write(
            &session,
            claude_user_message(&workspace, "LATE_ROOT_PAYLOAD"),
        )
        .context("write late Claude session")?;

        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .with_context(|| format!("wait for the late root's event; {}", log.failure_hint()))?
            .with_context(|| {
                format!(
                    "watcher closed before the late root's event; {}",
                    log.failure_hint()
                )
            })?;
        log.append(format!(
            "session={} event={:?}",
            session.display(),
            event.entry_type
        ))?;
        anyhow::ensure!(
            matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content == "LATE_ROOT_PAYLOAD"
            ),
            "the late root's session was not recorded: {:?}; {}",
            event.entry_type,
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// A held lease's times are refreshed, so an age-based temporary-directory
    /// cleaner keeps it, and a lease file removed while held is reported as
    /// lost rather than trusted: a second recorder could lock a new file at
    /// the same path (`OWNERSHIP_LEASE_REFRESH_INTERVAL`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_held_lease_is_kept_fresh_and_its_removal_is_detected() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("a-held-lease-is-kept-fresh-and-its-removal-is-detected")?;
        let temp = tempfile::TempDir::new().context("create lease refresh fixture")?;
        let lease_dir = temp.path().join("leases");
        ensure_native_session_lease_dir(&lease_dir)?;
        let path = lease_dir.join("recorder-workspace-refresh.lock");
        let lease = NativeSessionOwnershipLease::acquire(&path)?;

        let month_ago = SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_times(std::fs::FileTimes::new().set_accessed(month_ago).set_modified(month_ago))?;
        refresh_ownership_leases(std::slice::from_ref(&lease))?;
        let modified = std::fs::metadata(&path)?.modified()?;
        let age = SystemTime::now().duration_since(modified).unwrap_or(Duration::ZERO);
        log.append(format!("age_after_refresh={age:?}"))?;
        anyhow::ensure!(
            age < Duration::from_secs(60),
            "refresh left the lease {age:?} old; {}",
            log.failure_hint()
        );

        std::fs::remove_file(&path).context("remove the held lease file")?;
        let lost = lease.refresh().expect_err("a removed lease file is not still held");
        let second = NativeSessionOwnershipLease::acquire(&path)
            .context("a removed lease file lets a second recorder lock the path")?;
        log.append(format!("lost={lost}"))?;
        anyhow::ensure!(
            lost.kind() == io::ErrorKind::NotFound,
            "a removed lease was not reported lost: {lost}; {}",
            log.failure_hint()
        );
        drop(second);
        log.append("result=ok")?;
        Ok(())
    }

    /// A lease directory that is a symlink, as one planted in a shared
    /// temporary directory would be, is refused wherever it points, and a
    /// directory of this user's that others can enter is made private.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_lease_directory_this_user_does_not_control_is_refused() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let log =
            RecorderIngestTestLog::new("a-lease-directory-this-user-does-not-control-is-refused")?;
        let temp = tempfile::TempDir::new().context("create lease directory fixture")?;
        let target = temp.path().join("target");
        std::fs::create_dir(&target)?;
        let planted = temp.path().join("planted");
        symlink(&target, &planted)?;
        let refused = ensure_native_session_lease_dir(&planted)
            .expect_err("a symlinked lease directory is refused");

        let open = temp.path().join("open");
        std::fs::create_dir(&open)?;
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755))?;
        ensure_native_session_lease_dir(&open)?;
        let mode = std::fs::metadata(&open)?.permissions().mode() & 0o777;
        log.append(format!("refused={refused} mode={mode:o}"))?;
        anyhow::ensure!(
            refused.kind() == io::ErrorKind::PermissionDenied,
            "a symlinked lease directory was not refused as foreign: {refused}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            mode == 0o700,
            "the lease directory was left mode {mode:o}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// On macOS the lease directory is in the per-user temporary directory
    /// the system reports, which `TMPDIR` does not move: recorders started
    /// with different `TMPDIR`s still contend on one lease.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_macos_lease_directory_ignores_tmpdir() -> Result<()> {
        use ah_process_output::ReliableOutput;
        let log = RecorderIngestTestLog::new("the-macos-lease-directory-ignores-tmpdir")?;
        let lease_dir = native_session_lease_dir()?;
        let elsewhere = tempfile::TempDir::new().context("create alternative TMPDIR")?;
        let output = std::process::Command::new("/usr/bin/getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .env("TMPDIR", elsewhere.path())
            .reliable_output()
            .context("run getconf DARWIN_USER_TEMP_DIR")?;
        anyhow::ensure!(output.status.success(), "getconf failed: {output:?}");
        let reported = PathBuf::from(String::from_utf8(output.stdout)?.trim_end());
        log.append(format!(
            "lease_dir={} reported={}",
            lease_dir.display(),
            reported.display()
        ))?;
        anyhow::ensure!(
            lease_dir == reported.join("ah-native-session-leases")
                && !lease_dir.starts_with(elsewhere.path()),
            "the lease directory {} is not in the system's per-user temporary directory {}; {}",
            lease_dir.display(),
            reported.display(),
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn canonical_roots_share_one_lease_and_session_symlinks_are_rejected() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log = RecorderIngestTestLog::new(
            "canonical-roots-share-one-lease-and-session-symlinks-are-rejected",
        )?;
        let temp = tempfile::TempDir::new().context("create symlink ownership fixture")?;
        let workspace = temp.path().join("workspace");
        let real_home = temp.path().join("real-claude-home");
        let alias_home = temp.path().join("alias-claude-home");
        std::fs::create_dir_all(&workspace).context("create symlink test workspace")?;
        // The native root exists, as in a home Claude Code has used: the
        // recorder never creates it.
        std::fs::create_dir_all(real_home.join("projects")).context("create real Claude home")?;
        symlink(&real_home, &alias_home).context("create Claude home alias")?;
        let real_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            real_home.to_str().context("UTF-8 real Claude home")?,
        )]);
        let alias_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            alias_home.to_str().context("UTF-8 alias Claude home")?,
        )]);

        let plan = prepare_recorder_session_watcher(&AgentType::ClaudeCode, &real_env, &workspace)?;
        // The alias names the same tuple, so its recording joins the first
        // one's rather than take a lease of its own.
        let alias =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &alias_env, &workspace)?;
        let conflict = alias.tuples.iter().map(|tuple| tuple.first.is_some()).collect::<Vec<_>>();
        anyhow::ensure!(
            conflict == [false],
            "root alias did not contend on the canonical lease (first recording: {conflict:?}); {}",
            log.failure_hint()
        );

        let outside = temp.path().join("outside-session.jsonl");
        std::fs::write(
            &outside,
            claude_user_message(&workspace, "SYMLINK_SENTINEL"),
        )
        .context("write outside Claude session")?;
        let linked = plan.roots[0].join("linked-session.jsonl");
        symlink(&outside, &linked).context("link foreign session into watched root")?;
        let mut found = Vec::new();
        collect_native_session_files(&plan.roots[0], &AgentType::ClaudeCode, &mut found)
            .context("scan canonical Claude root")?;
        let accepted = native_session_file_matches_launch_filters(
            &linked,
            &AgentType::ClaudeCode,
            &workspace,
            SystemTime::now(),
        );
        log.append(format!(
            "canonical_root={} alias_first={conflict:?} found={found:?} linked_accepted={accepted}",
            plan.roots[0].display()
        ))?;
        anyhow::ensure!(
            !found.contains(&linked) && !accepted,
            "session symlink escaped the canonical watch root; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn replaced_native_root_stops_discovery_before_forwarding() -> Result<()> {
        let log = RecorderIngestTestLog::new("replaced-native-root-stops-discovery")?;
        let temp = tempfile::TempDir::new().context("create root replacement fixture")?;
        let workspace = temp.path().join("workspace");
        let claude_config = temp.path().join("claude-config");
        std::fs::create_dir_all(&workspace).context("create root replacement workspace")?;
        // The leased root must exist to be pinned and then displaced.
        std::fs::create_dir_all(claude_config.join("projects"))
            .context("create leased native root")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            claude_config.to_str().context("UTF-8 Claude config")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let root = plan.roots[0].clone();
        let displaced = temp.path().join("displaced-projects-root");
        std::fs::rename(&root, &displaced).context("displace leased native root")?;
        std::fs::create_dir_all(root.join("target")).context("create replacement native root")?;
        std::fs::write(
            root.join("target/replacement-session.jsonl"),
            claude_user_message(&workspace, "REPLACEMENT_ROOT_SENTINEL"),
        )
        .context("write replacement-root Claude session")?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        let received = tokio::time::timeout(Duration::from_millis(900), events.recv()).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !stop.load(Ordering::Relaxed) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "watcher did not reject replaced root; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!(
            "root={} displaced={} received={received:?} stop={}",
            root.display(),
            displaced.display(),
            stop.load(Ordering::Relaxed)
        ))?;
        anyhow::ensure!(
            !matches!(received, Ok(Some(_))),
            "a replacement native root emitted an event; {}",
            log.failure_hint()
        );
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stop_request_performs_final_discovery_and_drains_events() -> Result<()> {
        let log = RecorderIngestTestLog::new("stop-request-final-discovery-and-drain")?;
        let temp = tempfile::TempDir::new().context("create final-drain fixture")?;
        let workspace = temp.path().join("workspace");
        let claude_config = temp.path().join("claude-config");
        std::fs::create_dir_all(&workspace).context("create final-drain workspace")?;
        // The recorder never creates the native root; a used home has it.
        std::fs::create_dir_all(claude_config.join("projects"))
            .context("create final-drain native root")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            claude_config.to_str().context("UTF-8 Claude config")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let session_path = plan.roots[0].join("final-session.jsonl");
        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, Arc::clone(&stop))
                .context("Claude recorder watcher unavailable")?;

        std::fs::write(
            &session_path,
            format!(
                "{}{}",
                claude_user_message(&workspace, "FINAL_DRAIN_FIRST"),
                claude_user_message(&workspace, "FINAL_DRAIN_SECOND")
            ),
        )
        .context("write final Claude transcript")?;
        // Request shutdown immediately, before the 150 ms discovery poll can
        // observe the source. The watcher must still scan once and drain it.
        stop.store(true, Ordering::Relaxed);

        let mut payloads = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                payloads.push(format!("{:?}", event.entry_type));
            }
        })
        .await
        .with_context(|| format!("final drain did not close; {}", log.failure_hint()))?;
        let rendered = payloads.join("\n");
        log.append(format!("events={rendered}"))?;
        anyhow::ensure!(
            rendered.contains("FINAL_DRAIN_FIRST") && rendered.contains("FINAL_DRAIN_SECOND"),
            "final discovery lost post-exit native events; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// FSA2 round A2: a record the Claude Code causal gate still holds when
    /// the session ends reaches the recording.
    ///
    /// The transcript's last record names a `parentUuid` the file does not
    /// hold, as the root of a resumed, forked or compacted chain does, so the
    /// live gate holds it for [`super::super::CAUSAL_HOLD_LIMIT`] of wall-clock
    /// time. The recorder is stopped right after the write. Only stopping the
    /// watcher releases the record before that clock runs out, and it is
    /// released into the watcher's channel, after `stop`.
    ///
    /// Tokio's clock is paused, so the forwarder's drain deadline (tokio time)
    /// passes as soon as the runtime is idle, while the gate's hold (the
    /// system clock) does not expire during the test. That is the slow host
    /// on which the drain deadline wins the race, made deterministic: a
    /// forwarder that stops reading when it stops the watcher loses the
    /// record every time, and one that drains the channel until it closes
    /// keeps it.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn stop_delivers_records_the_causal_gate_still_holds() -> Result<()> {
        let log = RecorderIngestTestLog::new("stop-delivers-records-the-causal-gate-still-holds")?;
        let temp = tempfile::TempDir::new().context("create held-record fixture")?;
        let workspace = temp.path().join("workspace");
        let claude_config = temp.path().join("claude-config");
        std::fs::create_dir_all(&workspace).context("create held-record workspace")?;
        // The recorder never creates the native root; a used home has it.
        std::fs::create_dir_all(claude_config.join("projects"))
            .context("create held-record native root")?;
        let watcher_env = env(&[(
            "CLAUDE_CONFIG_DIR",
            claude_config.to_str().context("UTF-8 Claude config")?,
        )]);
        let plan =
            prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?;
        let session_path = plan.roots[0].join("held-session.jsonl");
        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, Arc::clone(&stop))
                .context("Claude recorder watcher unavailable")?;

        let session_id = uuid::Uuid::new_v4().to_string();
        let record = |uuid: &str, parent: Option<&str>, content: &str| {
            serde_json::json!({
                "parentUuid": parent,
                "isSidechain": false,
                "userType": "external",
                "cwd": workspace,
                "sessionId": session_id,
                "version": "test",
                "type": "user",
                "message": { "role": "user", "content": content },
                "uuid": uuid,
                "timestamp": chrono::Utc::now().to_rfc3339(),
            })
            .to_string()
                + "\n"
        };
        std::fs::write(
            &session_path,
            format!(
                "{}{}",
                record("00000000-0000-4000-8000-0000000000a1", None, "HELD_ROOT"),
                // The parent is in another file: the gate holds this record.
                record(
                    "00000000-0000-4000-8000-0000000000a2",
                    Some("00000000-0000-4000-8000-0000000000ff"),
                    "HELD_UNDER_MISSING_PARENT"
                ),
            ),
        )
        .context("write held-record Claude transcript")?;
        stop.store(true, Ordering::Relaxed);

        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(120), async {
            while let Some(event) = events.recv().await {
                seen.push(format!("{:?}", event.entry_type));
            }
        })
        .await
        .with_context(|| format!("recorder did not close its stream; {}", log.failure_hint()))?;
        log.append(format!("events={seen:?}"))?;
        let position = |marker: &str| seen.iter().position(|event| event.contains(marker));
        let root = position("HELD_ROOT");
        let held = position("HELD_UNDER_MISSING_PARENT");
        anyhow::ensure!(
            root.is_some() && held.is_some(),
            "the recording lost a record released at stop (root={root:?}, held={held:?}); {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            root < held,
            "the released record was not delivered after its predecessor in the file; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// OpenCode records a Windows working directory with forward slashes
    /// (`C:/w/p`), the recorder launches in the native spelling (`C:\w\p`).
    /// Where the directory cannot be canonicalized (an AgentHarborFS WinFsp
    /// volume answers `GetFinalPathNameByHandleW` with
    /// `ERROR_UNRECOGNIZED_VOLUME`, `specs/Test-Filesystem.md` "Windows-specific
    /// caveats"), the two spellings must still name one directory, as long as
    /// the expected one exists. The decision is pure, so it is checked for the
    /// Windows forms on every host.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_forward_slash_cwd_matches_the_native_windows_recorder_cwd() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "opencode-forward-slash-cwd-matches-the-native-windows-recorder-cwd",
        )?;
        let uncanonicalizable = NativeCwdProbe {
            declared_canonical: None,
            expected_canonical: None,
            expected_is_dir: true,
        };
        for (declared, expected) in [
            ("C:/w/p", r"C:\w\p"),
            ("c:/w/p/", r"C:\w\p"),
            (r"\\?\C:\w\p", r"C:\w\p"),
            (
                "T:/branches/0123456789abcdef/p",
                r"T:\branches\0123456789abcdef\p",
            ),
        ] {
            log.append(format!("declared={declared} expected={expected}"))?;
            anyhow::ensure!(
                native_session_cwds_agree(
                    Path::new(declared),
                    Path::new(expected),
                    &uncanonicalizable
                ),
                "{declared} and {expected} name one directory; {}",
                log.failure_hint()
            );
        }
        for (declared, expected, probe) in [
            // A different directory never matches.
            ("C:/w/q", r"C:\w\p", uncanonicalizable.clone()),
            // A missing expected workspace never matches, however it is spelled.
            (
                "C:/w/p",
                r"C:\w\p",
                NativeCwdProbe {
                    expected_is_dir: false,
                    ..uncanonicalizable.clone()
                },
            ),
            // Where both canonicalize, their canonical forms decide.
            (
                "C:/w/p",
                r"C:\w\p",
                NativeCwdProbe {
                    declared_canonical: Some(PathBuf::from(r"C:\elsewhere")),
                    expected_canonical: Some(PathBuf::from(r"C:\w\p")),
                    expected_is_dir: true,
                },
            ),
        ] {
            log.append(format!(
                "declared={declared} expected={expected} probe={probe:?}"
            ))?;
            anyhow::ensure!(
                !native_session_cwds_agree(Path::new(declared), Path::new(expected), &probe),
                "{declared} must not match {expected} with {probe:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ownership_filter_handles_time_bounds_partial_metadata_and_aliases() -> Result<()> {
        let log = RecorderIngestTestLog::new(
            "ownership-filter-handles-time-bounds-partial-metadata-and-aliases",
        )?;
        let temp = tempfile::TempDir::new().context("create ownership metadata fixture")?;
        let expected = temp.path().join("expected");
        let foreign = temp.path().join("foreign");
        let missing_workspace = temp.path().join("missing-workspace");
        std::fs::create_dir_all(&expected).context("create expected workspace")?;
        std::fs::create_dir_all(&foreign).context("create foreign workspace")?;
        std::fs::create_dir_all(expected.join("alias-segment"))
            .context("create workspace path-alias segment")?;
        anyhow::ensure!(
            !native_session_cwd_matches(&missing_workspace, &missing_workspace),
            "textually equal but non-canonical workspaces were accepted; {}",
            log.failure_hint()
        );
        let cutoff = SystemTime::now();
        let missing = temp.path().join("missing.jsonl");
        let missing_session_id = temp.path().join("missing-session-id.jsonl");
        let split_partial = temp.path().join("split-partial.jsonl");
        let stale = temp.path().join("stale.jsonl");
        let wrong_workspace = temp.path().join("foreign.jsonl");
        let near_past = temp.path().join("near-past.jsonl");
        let bounded_future = temp.path().join("bounded-future.jsonl");
        let aliased_workspace = temp.path().join("aliased-workspace.jsonl");
        let unbounded_future = temp.path().join("unbounded-future.jsonl");
        let overflowing = temp.path().join("overflowing.jsonl");
        std::fs::write(&missing, codex_user_message("metadata absent"))?;
        std::fs::write(
            &missing_session_id,
            serde_json::json!({
                "timestamp": chrono::DateTime::<chrono::Utc>::from(cutoff).to_rfc3339(),
                "type": "session_meta",
                "payload": { "cwd": expected }
            })
            .to_string()
                + "\n",
        )?;
        std::fs::write(
            &split_partial,
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "split", "cwd": expected }
            })
            .to_string()
                + "\n"
                + &serde_json::json!({
                    "timestamp": chrono::DateTime::<chrono::Utc>::from(cutoff).to_rfc3339(),
                    "type": "response_item"
                })
                .to_string()
                + "\n",
        )?;
        std::fs::write(
            &stale,
            codex_metadata(
                &expected,
                "stale",
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800),
            ),
        )?;
        std::fs::write(&wrong_workspace, codex_session(&foreign, "foreign"))?;
        std::fs::write(
            &near_past,
            codex_metadata(
                &expected,
                "near-past",
                cutoff.checked_sub(Duration::from_secs(1)).context("near-past timestamp")?,
            ),
        )?;
        std::fs::write(
            &bounded_future,
            codex_metadata(
                &expected,
                "bounded-future",
                cutoff.checked_add(Duration::from_secs(4 * 60)).context("future timestamp")?,
            ),
        )?;
        std::fs::write(
            &aliased_workspace,
            codex_metadata(
                &expected.join("alias-segment").join(".."),
                "aliased-workspace",
                cutoff,
            ),
        )?;
        std::fs::write(
            &unbounded_future,
            codex_metadata(
                &expected,
                "unbounded-future",
                cutoff.checked_add(Duration::from_secs(6 * 60)).context("future timestamp")?,
            ),
        )?;
        std::fs::write(
            &overflowing,
            format!(
                "{{\"timestamp\":1e300,\"type\":\"session_meta\",\"payload\":{{\"id\":\"overflow\",\"cwd\":{}}}}}\n",
                serde_json::to_string(&expected)?
            ),
        )?;
        let cases = [
            (&missing, false),
            (&missing_session_id, false),
            (&split_partial, false),
            (&stale, false),
            (&wrong_workspace, false),
            (&near_past, true),
            (&bounded_future, true),
            (&aliased_workspace, true),
            (&unbounded_future, false),
            (&overflowing, false),
        ];
        for (path, expected_result) in cases {
            let actual = native_session_file_matches_launch_filters(
                path,
                &AgentType::Codex,
                &expected,
                cutoff,
            );
            log.append(format!("path={} accepted={actual}", path.display()))?;
            anyhow::ensure!(
                actual == expected_result,
                "ownership filter unexpectedly accepted {}: {actual}; {}",
                path.display(),
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn grok_uuid_v7_path_proves_session_time_without_filesystem_timestamps() -> Result<()> {
        let log = RecorderIngestTestLog::new("grok-uuid-v7-path-proves-session-time")?;
        let temp = tempfile::TempDir::new().context("create Grok ownership fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create Grok workspace")?;
        let cutoff = SystemTime::now();
        let encoded_cwd = workspace.display().to_string().replace('/', "%2F");
        let valid = temp
            .path()
            .join(&encoded_cwd)
            .join(uuid::Uuid::now_v7().to_string())
            .join("chat_history.jsonl");
        std::fs::create_dir_all(valid.parent().context("valid Grok parent")?)?;
        std::fs::write(&valid, "{}\n")?;
        let invalid = temp
            .path()
            .join(encoded_cwd)
            .join("not-a-time-bearing-session-id")
            .join("chat_history.jsonl");
        std::fs::create_dir_all(invalid.parent().context("invalid Grok parent")?)?;
        std::fs::write(&invalid, "{}\n")?;
        let wrong_uuid_version = invalid
            .parent()
            .and_then(Path::parent)
            .context("encoded Grok cwd parent")?
            .join("f47ac10b-58cc-11cf-a447-001122334455")
            .join("chat_history.jsonl");
        std::fs::create_dir_all(wrong_uuid_version.parent().context("wrong-version Grok parent")?)?;
        std::fs::write(&wrong_uuid_version, "{}\n")?;

        let valid_metadata =
            native_session_file_matching_metadata(&valid, &AgentType::Grok, &workspace, cutoff);
        let invalid_metadata =
            native_session_file_matching_metadata(&invalid, &AgentType::Grok, &workspace, cutoff);
        let wrong_version_metadata = native_session_file_matching_metadata(
            &wrong_uuid_version,
            &AgentType::Grok,
            &workspace,
            cutoff,
        );
        log.append(format!(
            "valid={valid_metadata:?} invalid={invalid_metadata:?} wrong_version={wrong_version_metadata:?}"
        ))?;
        anyhow::ensure!(
            valid_metadata.is_some(),
            "a production UUIDv7 Grok session was not attributable; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            invalid_metadata.is_none() && wrong_version_metadata.is_none(),
            "a Grok path without a production UUIDv7 session ID was accepted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Grok may atomically replace the placeholder `chat_history.jsonl` it
    /// creates at startup. The discovery loop must wait for the replacement to
    /// remain stable instead of pinning the placeholder and then dropping all
    /// structured events when the expected replacement arrives.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn grok_initial_atomic_replacement_requires_consecutive_source_proof() -> Result<()> {
        let log = RecorderIngestTestLog::new("grok-initial-atomic-replacement-stability")?;
        let temp = tempfile::TempDir::new().context("create Grok replacement fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).context("create Grok replacement workspace")?;
        let launch_started_at = SystemTime::now();
        let encoded_cwd = workspace.display().to_string().replace('/', "%2F");
        let session_path = temp
            .path()
            .join(encoded_cwd)
            .join(uuid::Uuid::now_v7().to_string())
            .join("chat_history.jsonl");
        let session_dir = session_path.parent().context("Grok session directory")?;
        std::fs::create_dir_all(session_dir).context("create Grok session directory")?;
        std::fs::write(&session_path, "{\"type\":\"system\"}\n")
            .context("write Grok placeholder history")?;

        let placeholder = native_session_file_source_proof(
            &session_path,
            &AgentType::Grok,
            &workspace,
            launch_started_at,
        )
        .context("prove Grok placeholder source")?;
        let mut pending_sources = HashMap::new();
        anyhow::ensure!(
            !native_session_candidate_is_stable(&mut pending_sources, &session_path, &placeholder,),
            "a source was accepted on its first observation; {}",
            log.failure_hint()
        );

        let replacement_path = session_dir.join("chat_history.replacement.jsonl");
        std::fs::write(
            &replacement_path,
            "{\"type\":\"assistant\",\"content\":\"replacement\"}\n",
        )
        .context("write Grok replacement history")?;
        std::fs::rename(&replacement_path, &session_path)
            .context("atomically replace Grok history")?;
        let replacement = native_session_file_source_proof(
            &session_path,
            &AgentType::Grok,
            &workspace,
            launch_started_at,
        )
        .context("prove Grok replacement source")?;
        log.append(format!(
            "placeholder={placeholder:?} replacement={replacement:?}"
        ))?;
        anyhow::ensure!(
            placeholder.identity != replacement.identity,
            "replacement fixture reused the placeholder identity; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !native_session_candidate_is_stable(&mut pending_sources, &session_path, &replacement,),
            "the first observation of a replacement inherited placeholder stability; {}",
            log.failure_hint()
        );

        let replacement_again = native_session_file_source_proof(
            &session_path,
            &AgentType::Grok,
            &workspace,
            launch_started_at,
        )
        .context("re-prove stable Grok replacement source")?;
        anyhow::ensure!(
            replacement == replacement_again
                && native_session_candidate_is_stable(
                    &mut pending_sources,
                    &session_path,
                    &replacement_again,
                ),
            "an unchanged replacement was not accepted on its consecutive observation; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// FSA2 round D, FSA1 class 9: the recorder must not take Claude Code's
    /// workflow journal for the session it records. It sits in the projects
    /// store beside the workflow's sub-agent transcripts, which are sessions.
    #[test]
    #[serial_test::parallel(env)]
    fn class9_claude_workflow_journal_is_not_a_native_session_file() -> Result<()> {
        let log = RecorderIngestTestLog::new("class9-claude-workflow-journal")?;
        let workflow = Path::new(
            "/home/user/.claude/projects/-home-user-project/\
             0b0e2f8e-0000-4000-8000-000000000001/subagents/workflows/wf_0b0e2f8e-001",
        );
        let transcript = workflow.join("agent-a0b0e2f8e.jsonl");
        let journal = workflow.join("journal.jsonl");
        log.append(format!(
            "transcript={} journal={}",
            transcript.display(),
            journal.display()
        ))?;
        anyhow::ensure!(
            is_native_session_file(&transcript, &AgentType::ClaudeCode),
            "a workflow's sub-agent transcript was not recognized; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !is_native_session_file(&journal, &AgentType::ClaudeCode),
            "the workflow journal was taken for a Claude Code session; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    // ========================================================================
    // A launch that continues an earlier session (`LaunchResume`): the
    // session's file or row predates the launch, as it does when a user runs
    // `codex resume` or `opencode --session` (specs/LLM-Request-Capture.md
    // LRC-AREQ2, the lineage of a resumed conversation).
    // ========================================================================

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// The forms of Codex's and OpenCode's CLIs that continue a session.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_resume_reads_codex_and_opencode_arguments() {
        let id = "019a3f2e-1111-7222-8333-444455556666";
        let codex = |list: &[&str]| launch_resume(&AgentType::Codex, &strings(list));
        let opencode = |list: &[&str]| launch_resume(&AgentType::OpenCode, &strings(list));
        let named = |id: &str| Some(LaunchResume::Named(id.to_owned()));
        let latest = |sessions| Some(LaunchResume::MostRecent(sessions));
        assert_eq!(codex(&["resume", id]), named(id));
        assert_eq!(codex(&["exec", "resume", id, "go on"]), named(id));
        assert_eq!(
            codex(&["resume", "--last"]),
            latest(MostRecentSessions::CodexInteractive)
        );
        assert_eq!(
            codex(&["resume", "--last", "--include-non-interactive"]),
            latest(MostRecentSessions::CodexInteractiveAndNonInteractive)
        );
        // `codex exec resume --last` lists every source; its positional is
        // the prompt.
        assert_eq!(
            codex(&["exec", "resume", "--last", "go on"]),
            latest(MostRecentSessions::CodexAnySource)
        );
        // `--all` lifts the working-directory filter: not the workspace's.
        assert_eq!(codex(&["resume", "--last", "--all"]), None);
        assert_eq!(codex(&["exec", "resume", "--all", "--last"]), None);
        // A session name is not what the rollout records; no id and no
        // `--last` opens the picker.
        assert_eq!(codex(&["resume", "my-name"]), None);
        assert_eq!(codex(&["resume"]), None);
        assert_eq!(codex(&["exec", "resume"]), None);
        assert_eq!(codex(&["exec", "hi"]), None);
        assert_eq!(opencode(&["--session", "ses_1"]), named("ses_1"));
        assert_eq!(opencode(&["run", "-s", "ses_1"]), named("ses_1"));
        assert_eq!(opencode(&["--session=ses_1"]), named("ses_1"));
        assert_eq!(opencode(&["--session="]), None);
        assert_eq!(opencode(&["--session", "--continue"]), None);
        assert_eq!(
            opencode(&["--continue"]),
            latest(MostRecentSessions::OpenCodeTopLevel)
        );
        assert_eq!(
            opencode(&["run", "-c", "hi"]),
            latest(MostRecentSessions::OpenCodeTopLevel)
        );
        assert_eq!(
            opencode(&["--continue", "--fork"]),
            None,
            "a fork continues into a new session"
        );
        assert_eq!(opencode(&["-s", "ses_1", "--fork"]), None);
        // The TUI and `opencode run` resolve both together differently.
        assert_eq!(opencode(&["-c", "-s", "ses_1"]), None);
        assert_eq!(opencode(&["run", "hi"]), None);
        assert_eq!(
            launch_resume(&AgentType::ClaudeCode, &strings(&["--resume", "x"])),
            None
        );
    }

    /// Drain a recorder watcher's events until it closes after `stop`.
    async fn drain_after_stop(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        stop: &AtomicBool,
        first: SessionFileEvent,
    ) -> Vec<SessionFileEvent> {
        stop.store(true, Ordering::Relaxed);
        let mut forwarded = vec![first];
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_secs(15), events.recv()).await
        {
            forwarded.push(event);
        }
        forwarded
    }

    /// The header and user messages among `events`, in order.
    fn headers_and_messages(events: &[SessionFileEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::SessionHeader { session_id, .. } => {
                    Some(format!("header:{session_id}"))
                }
                SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
                _ => None,
            })
            .collect()
    }

    /// `codex resume <id>` and `codex resume --last` append to the session's
    /// existing rollout (`RolloutRecorderParams::Resume`, which opens it for
    /// append and writes no new `session_meta`). The recorder follows it from
    /// its pre-launch length, sends its header first (the session's id, for
    /// the lineage), forwards only what the resumed agent appends, and
    /// leaves another rollout of the same workspace alone. A launch that does
    /// not continue a session still forwards nothing of a pre-launch rollout.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_continued_codex_rollout_is_followed_from_its_pre_launch_length_with_its_header()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("continued-codex-rollout")?;
        let session_id = "019a3f2e-1111-7222-8333-444455556666";
        for args in [vec!["resume", session_id], vec!["resume", "--last"], vec![]] {
            let fixture = ResumedRolloutFixture::new()?;
            // An interactive session (`source: cli`), the kind `--last`
            // continues.
            std::fs::write(
                &fixture.resumed,
                codex_session_with_lineage(&fixture.workspace, session_id, None, "HISTORY")
                    .replace("\"source\":\"exec\"", "\"source\":\"cli\""),
            )
            .context("write the continued rollout")?;
            let start_offset = std::fs::metadata(&fixture.resumed)?.len();
            let plan = prepare_recorder_session_watcher(
                &AgentType::Codex,
                &fixture.env()?,
                &fixture.workspace,
            )?
            .continuing_launch(launch_resume(&AgentType::Codex, &strings(&args)));
            let stop = Arc::new(AtomicBool::new(false));
            let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
                .context("Codex recorder watcher unavailable")?;
            append(&fixture.resumed, &codex_user_message("RESUMED-NEW-TURN"))?;
            if args.len() == 2 && args[1] == session_id {
                // Another session of the workspace written meanwhile is not
                // the one the arguments name.
                append(&fixture.other, &codex_user_message("OTHER-MUTATION"))?;
            }
            let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
            if args.is_empty() {
                stop.store(true, Ordering::Relaxed);
                anyhow::ensure!(
                    !matches!(first, Ok(Some(_))),
                    "a launch that continues no session forwarded a pre-launch rollout: \
                     {first:?}; {}",
                    log.failure_hint()
                );
                continue;
            }
            let first = first
                .with_context(|| format!("{args:?}: wait for the header; {}", log.failure_hint()))?
                .with_context(|| format!("{args:?}: the watcher closed; {}", log.failure_hint()))?;
            let forwarded = drain_after_stop(&mut events, &stop, first).await;
            let seen = headers_and_messages(&forwarded);
            log.append(format!("args={args:?} forwarded={seen:?}"))?;
            anyhow::ensure!(
                seen == vec![
                    format!("header:{session_id}"),
                    "user:RESUMED-NEW-TURN".to_string()
                ],
                "{args:?}: the header, then the appended turn only: {seen:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                forwarded
                    .iter()
                    .filter(|event| !matches!(
                        event.entry_type,
                        SessionEntryType::SessionHeader { .. }
                    ))
                    .all(|event| event.file_offset >= start_offset),
                "{args:?}: an event of the history was forwarded; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// NI-M8 (review): a companion recording whose launch continues the most
    /// recent session (`codex resume --last`) does not follow a rollout
    /// another recording's agent is running, though that agent writes to it
    /// after the companion's launch; it follows one its own agent runs. Rule 3
    /// holds for the continued session as for a new one.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m8_a_companion_continues_only_its_own_agents_session() -> Result<()> {
        let log = RecorderIngestTestLog::new("ni-m8-companion-continuation")?;
        let session_id = "019a3f2e-2222-7333-8444-555566667777";
        let mut outcomes = Vec::new();
        for own in [false, true] {
            let fixture = ResumedRolloutFixture::new()?;
            std::fs::write(
                &fixture.resumed,
                codex_session_with_lineage(&fixture.workspace, session_id, None, "HISTORY")
                    .replace("\"source\":\"exec\"", "\"source\":\"cli\""),
            )
            .context("write the rollout")?;
            // The rollout's writer: the first recording's agent, or the
            // companion's own.
            let writer = StandInAgent::holding_open(&fixture.resumed)?;
            let bystander = StandInAgent::start()?;
            let (first_agent, companion_agent) = if own {
                (&bystander, &writer)
            } else {
                (&writer, &bystander)
            };
            let first = prepare_recorder_session_watcher(
                &AgentType::Codex,
                &fixture.env()?,
                &fixture.workspace,
            )?
            .with_agent_pid(Some(first_agent.pid()));
            let companion = prepare_recorder_session_watcher(
                &AgentType::Codex,
                &fixture.env()?,
                &fixture.workspace,
            )?
            .continuing_launch(launch_resume(
                &AgentType::Codex,
                &strings(&["resume", "--last"]),
            ))
            .with_agent_pid(Some(companion_agent.pid()));
            anyhow::ensure!(
                companion.continued_session_id() == Some(session_id),
                "the companion's launch continues the rollout; {}",
                log.failure_hint()
            );
            let stop = Arc::new(AtomicBool::new(false));
            let _first_events =
                spawn_recorder_session_watcher(AgentType::Codex, first, stop.clone())
                    .context("Codex recorder watcher unavailable")?;
            let mut events =
                spawn_recorder_session_watcher(AgentType::Codex, companion, stop.clone())
                    .context("Codex recorder watcher unavailable")?;
            append(
                &fixture.resumed,
                &codex_user_message("WRITTEN-AFTER-LAUNCH"),
            )?;
            let (seen, _) = forwarded_messages(&mut events, Duration::from_secs(4)).await;
            stop.store(true, Ordering::Relaxed);
            outcomes.push((own, seen));
        }
        log.append(format!("outcomes={outcomes:?}"))?;
        anyhow::ensure!(
            outcomes
                == [
                    (false, Vec::<String>::new()),
                    (true, vec!["WRITTEN-AFTER-LAUNCH".to_string()])
                ],
            "a companion continues only the session its own agent runs: {outcomes:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// An OpenCode JSON store as OpenCode 1.1.x writes it: the session file,
    /// one message and its text part.
    fn write_opencode_json_turn(
        storage: &Path,
        session_id: &str,
        workspace: &Path,
        message_id: &str,
        text: &str,
        created_ms: i64,
    ) -> Result<()> {
        let session_dir = storage.join("session").join("global");
        std::fs::create_dir_all(&session_dir)?;
        std::fs::write(
            session_dir.join(format!("{session_id}.json")),
            serde_json::json!({
                "id": session_id, "slug": "quick-canyon", "version": "1.1.23",
                "projectID": "global", "directory": workspace, "title": "Session",
                "time": {"created": created_ms, "updated": created_ms},
            })
            .to_string(),
        )?;
        let message_dir = storage.join("message").join(session_id);
        std::fs::create_dir_all(&message_dir)?;
        std::fs::write(
            message_dir.join(format!("{message_id}.json")),
            serde_json::json!({
                "id": message_id, "sessionID": session_id, "role": "user",
                "time": {"created": created_ms},
            })
            .to_string(),
        )?;
        let part_dir = storage.join("part").join(message_id);
        std::fs::create_dir_all(&part_dir)?;
        std::fs::write(
            part_dir.join(format!("prt_{message_id}.json")),
            serde_json::json!({
                "id": format!("prt_{message_id}"), "sessionID": session_id,
                "messageID": message_id, "type": "text", "text": text,
            })
            .to_string(),
        )?;
        Ok(())
    }

    /// `opencode --session <id>` and `opencode --continue` on OpenCode's JSON
    /// store: the session file and its earlier messages exist before the
    /// launch; OpenCode writes the new turn's message and rewrites the
    /// session file. The recorder follows that session: its header, then
    /// only the messages created since the launch started.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_continued_opencode_json_session_forwards_its_header_and_new_messages_only()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("continued-opencode-json")?;
        for args in [vec!["--session", "ses_old"], vec!["--continue"]] {
            let temp = tempfile::TempDir::new()?;
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace)?;
            let workspace = workspace.canonicalize()?;
            let data_home = temp.path().join("data");
            let storage = data_home.join("opencode").join("storage");
            let before = chrono::Utc::now().timestamp_millis() - 60_000;
            write_opencode_json_turn(&storage, "ses_old", &workspace, "msg_1", "HISTORY", before)?;
            let plan = prepare_recorder_session_watcher(
                &AgentType::OpenCode,
                &env(&[("XDG_DATA_HOME", data_home.to_str().context("UTF-8")?)]),
                &workspace,
            )?
            .continuing_launch(launch_resume(&AgentType::OpenCode, &strings(&args)));
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
                    .context("OpenCode recorder watcher unavailable")?;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let now = chrono::Utc::now().timestamp_millis() + 1;
            write_opencode_json_turn(&storage, "ses_old", &workspace, "msg_2", "NEW-TURN", now)?;
            let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .with_context(|| format!("{args:?}: wait; {}", log.failure_hint()))?
                .with_context(|| format!("{args:?}: closed; {}", log.failure_hint()))?;
            let forwarded = drain_after_stop(&mut events, &stop, first).await;
            let seen = headers_and_messages(&forwarded);
            log.append(format!("args={args:?} forwarded={seen:?}"))?;
            anyhow::ensure!(
                seen == vec!["header:ses_old".to_string(), "user:NEW-TURN".to_string()],
                "{args:?}: the header, then the new turn only: {seen:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// An OpenCode SQLite store laid out as OpenCode 1.14.31's `session`,
    /// `message` and `part` tables, in a temporary `XDG_DATA_HOME`, with the
    /// launch's workspace beside it.
    struct OpenCodeSqliteFixture {
        temp: tempfile::TempDir,
        workspace: PathBuf,
        conn: rusqlite::Connection,
    }

    impl OpenCodeSqliteFixture {
        fn new() -> Result<Self> {
            let temp = tempfile::TempDir::new()?;
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace)?;
            let workspace = workspace.canonicalize()?;
            let root = temp.path().join("data").join("opencode");
            std::fs::create_dir_all(&root)?;
            let conn = rusqlite::Connection::open(root.join("opencode.db"))?;
            conn.execute_batch(
                "CREATE TABLE session (\
                    id TEXT PRIMARY KEY, directory TEXT NOT NULL, version TEXT, \
                    parent_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL\
                 );\
                 CREATE TABLE message (\
                    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL, \
                    time_created INTEGER NOT NULL\
                 );\
                 CREATE TABLE part (\
                    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL, \
                    data TEXT NOT NULL, time_created INTEGER NOT NULL\
                 );",
            )?;
            Ok(Self {
                temp,
                workspace,
                conn,
            })
        }

        fn env(&self) -> Result<Vec<(String, String)>> {
            let data_home = self.temp.path().join("data");
            Ok(env(&[(
                "XDG_DATA_HOME",
                data_home.to_str().context("UTF-8")?,
            )]))
        }

        /// A session of `directory` (the workspace when `None`), last
        /// updated at `updated` ms.
        fn session(
            &self,
            id: &str,
            directory: Option<&Path>,
            parent: Option<&str>,
            updated: i64,
        ) -> Result<()> {
            let directory = directory.unwrap_or(&self.workspace);
            self.conn.execute(
                "INSERT INTO session (id, directory, version, parent_id, time_created, \
                 time_updated) VALUES (?1, ?2, '1.14.31', ?3, ?4, ?4)",
                rusqlite::params![id, directory.display().to_string(), parent, updated],
            )?;
            Ok(())
        }

        /// One user turn of `session` created at `at` ms, as OpenCode writes
        /// it: the message, its text part, and the session's `time_updated`.
        fn turn(&self, session: &str, message_id: &str, text: &str, at: i64) -> Result<()> {
            self.conn.execute(
                "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    session,
                    serde_json::json!({"id": message_id, "role": "user"}).to_string(),
                    at
                ],
            )?;
            self.conn.execute(
                "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    format!("prt_{message_id}"),
                    session,
                    message_id,
                    serde_json::json!({"id": format!("prt_{message_id}"), "type": "text",
                                       "text": text, "time": {"start": at, "end": at}})
                    .to_string(),
                    at
                ],
            )?;
            self.conn.execute(
                "UPDATE session SET time_updated = ?1 WHERE id = ?2",
                rusqlite::params![at, session],
            )?;
            Ok(())
        }

        fn plan(&self, args: &[&str]) -> Result<NativeSessionWatchPlan> {
            Ok(prepare_recorder_session_watcher(
                &AgentType::OpenCode,
                &self.env()?,
                &self.workspace,
            )?
            .continuing_launch(launch_resume(&AgentType::OpenCode, &strings(args))))
        }
    }

    /// The same on OpenCode's SQLite store (OpenCode 1.14.31's `session`,
    /// `message` and `part` tables): the session's row and earlier messages
    /// exist before the launch; the new turn's rows are created after it and
    /// the session's `time_updated` moves. Sessions the launch does not
    /// continue are written meanwhile by other processes and are not
    /// followed: another directory's session and a sub-agent's (`parent_id`)
    /// session, both more recent than the continued one before the launch,
    /// which `--continue` therefore must not pick either.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_continued_opencode_sqlite_session_forwards_its_header_and_new_messages_only()
    -> Result<()> {
        let log = RecorderIngestTestLog::new("continued-opencode-sqlite")?;
        for args in [vec!["--session", "ses_old"], vec!["--continue"], vec!["-c"]] {
            let fixture = OpenCodeSqliteFixture::new()?;
            let elsewhere = fixture.temp.path().join("elsewhere");
            std::fs::create_dir_all(&elsewhere)?;
            let before = chrono::Utc::now().timestamp_millis() - 60_000;
            fixture.session("ses_old", None, None, before)?;
            fixture.session("ses_idle", None, None, before - 60_000)?;
            fixture.session("ses_child", None, Some("ses_old"), before + 1_000)?;
            fixture.session("ses_elsewhere", Some(&elsewhere), None, before + 2_000)?;
            fixture.turn("ses_old", "msg_1", "HISTORY", before)?;
            let plan = fixture.plan(&args)?;
            anyhow::ensure!(
                plan.continued_session_id() == Some("ses_old"),
                "{args:?}: named {:?}",
                plan.continued_session_id()
            );
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
                    .context("OpenCode recorder watcher unavailable")?;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let now = chrono::Utc::now().timestamp_millis() + 1;
            fixture.turn("ses_elsewhere", "msg_e", "ELSEWHERE-MUTATION", now)?;
            fixture.turn("ses_idle", "msg_i", "IDLE-MUTATION", now)?;
            // Nothing is forwarded until the agent writes to the named
            // session, not even its header.
            let early = tokio::time::timeout(Duration::from_secs(3), events.recv()).await;
            anyhow::ensure!(
                early.is_err(),
                "{args:?}: forwarded before the agent wrote to the named session: {early:?}; {}",
                log.failure_hint()
            );
            fixture.turn("ses_old", "msg_2", "NEW-TURN", now + 1)?;
            let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .with_context(|| format!("{args:?}: wait; {}", log.failure_hint()))?
                .with_context(|| format!("{args:?}: closed; {}", log.failure_hint()))?;
            let forwarded = drain_after_stop(&mut events, &stop, first).await;
            let seen = headers_and_messages(&forwarded);
            log.append(format!("args={args:?} forwarded={seen:?}"))?;
            anyhow::ensure!(
                seen == vec!["header:ses_old".to_string(), "user:NEW-TURN".to_string()],
                "{args:?}: the header, then the new turn only: {seen:?}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Wait `window` for any event a watcher forwards.
    async fn nothing_forwarded_within(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        stop: &AtomicBool,
        window: Duration,
    ) -> Result<()> {
        let first = tokio::time::timeout(window, events.recv()).await;
        stop.store(true, Ordering::Relaxed);
        match first {
            Ok(Some(event)) => anyhow::bail!("an event was forwarded: {event:?}"),
            _ => Ok(()),
        }
    }

    /// `opencode --continue` with two top-level sessions of the workspace
    /// updated at the same time: which one OpenCode takes is unknown, so the
    /// recorder names none and forwards nothing, even when the agent then
    /// writes to one of them.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_opencode_continue_with_tied_sessions_names_and_forwards_nothing() -> Result<()> {
        let fixture = OpenCodeSqliteFixture::new()?;
        let before = chrono::Utc::now().timestamp_millis() - 60_000;
        fixture.session("ses_a", None, None, before)?;
        fixture.session("ses_b", None, None, before)?;
        let plan = fixture.plan(&["--continue"])?;
        anyhow::ensure!(
            plan.continued_session_id().is_none(),
            "a tie named {:?}",
            plan.continued_session_id()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
            .context("OpenCode recorder watcher unavailable")?;
        tokio::time::sleep(Duration::from_millis(50)).await;
        fixture.turn(
            "ses_a",
            "msg_1",
            "NEW-TURN",
            chrono::Utc::now().timestamp_millis() + 1,
        )?;
        nothing_forwarded_within(&mut events, &stop, Duration::from_secs(5)).await
    }

    /// A Codex rollout of `cwd` named `name` in `sessions`, its
    /// `session_meta` declaring `session_id` and `source`, modified at
    /// `modified` (Codex's thread `updated_at`, by which `--last` picks).
    fn codex_rollout_at(
        sessions: &Path,
        name: &str,
        cwd: &Path,
        session_id: &str,
        source: serde_json::Value,
        modified: SystemTime,
    ) -> Result<PathBuf> {
        let path = sessions.join(format!("rollout-{name}.jsonl"));
        let header = serde_json::json!({
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "type": "session_meta",
            "payload": {"id": session_id, "cwd": cwd, "originator": "codex_cli_rs",
                        "source": source},
        });
        std::fs::write(
            &path,
            format!("{header}\n{}", codex_user_message("HISTORY")),
        )?;
        std::fs::File::options().write(true).open(&path)?.set_modified(modified)?;
        Ok(path)
    }

    /// Which session each `codex resume --last` form names, as Codex picks
    /// it: the most recently updated rollout of the workspace among the
    /// sources the form lists (`cli` and `vscode`; with
    /// `--include-non-interactive` also `exec` and `mcp`; every source for
    /// `codex exec resume --last`). Another workspace's more recent session
    /// is never named; a pick that is a sub-agent's thread, or a tie, names
    /// none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_codex_last_launch_names_the_session_codex_picks() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/11/10");
        std::fs::create_dir_all(&sessions)?;
        let workspace = temp.path().join("workspace");
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&elsewhere)?;
        let codex_env = env(&[("CODEX_HOME", codex_home.to_str().context("UTF-8")?)]);
        let at =
            |seconds: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_000_000 + seconds);
        let cli = serde_json::json!("cli");
        let (interactive, exec, other_workspace, child, tied) = (
            "019a0000-0000-7000-8000-00000000000a",
            "019a0000-0000-7000-8000-00000000000b",
            "019a0000-0000-7000-8000-00000000000c",
            "019a0000-0000-7000-8000-00000000000d",
            "019a0000-0000-7000-8000-00000000000e",
        );
        codex_rollout_at(
            &sessions,
            "a",
            &workspace,
            interactive,
            cli.clone(),
            at(100),
        )?;
        codex_rollout_at(&sessions, "b", &workspace, exec, "exec".into(), at(200))?;
        codex_rollout_at(
            &sessions,
            "c",
            &elsewhere,
            other_workspace,
            cli.clone(),
            at(300),
        )?;
        let child_path = codex_rollout_at(
            &sessions,
            "d",
            &workspace,
            child,
            serde_json::json!({"subagent": {"thread_spawn":
                {"parent_thread_id": interactive, "depth": 1}}}),
            at(400),
        )?;
        let named = |args: &[&str]| -> Result<Option<String>> {
            let plan = prepare_recorder_session_watcher(&AgentType::Codex, &codex_env, &workspace)?
                .continuing_launch(launch_resume(&AgentType::Codex, &strings(args)));
            Ok(plan.continued_session_id().map(str::to_owned))
        };
        assert_eq!(named(&["resume", "--last"])?.as_deref(), Some(interactive));
        assert_eq!(
            named(&["resume", "--last", "--include-non-interactive"])?.as_deref(),
            Some(exec)
        );
        // `codex exec resume --last` picks the sub-agent's thread: not a
        // session the recorder follows, so none is named in its place.
        assert_eq!(named(&["exec", "resume", "--last"])?, None);
        std::fs::remove_file(child_path)?;
        assert_eq!(named(&["exec", "resume", "--last"])?.as_deref(), Some(exec));
        // An explicit id is named as given.
        assert_eq!(
            named(&["resume", other_workspace])?.as_deref(),
            Some(other_workspace)
        );
        // Two interactive sessions updated at the same time.
        codex_rollout_at(&sessions, "e", &workspace, tied, cli, at(100))?;
        assert_eq!(named(&["resume", "--last"])?, None);
        Ok(())
    }

    /// `codex resume --last` follows only the session it named, once Codex
    /// appends to it: a more recent non-interactive (`exec`) session of the
    /// workspace and a more recent session of another workspace, both
    /// appended to by other processes during the launch, are not forwarded.
    /// With two tied candidates nothing is named, and nothing is forwarded
    /// when one of them is appended to.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_codex_last_launch_follows_only_the_session_it_named() -> Result<()> {
        let log = RecorderIngestTestLog::new("codex-last-follows-its-session")?;
        for tie in [false, true] {
            let temp = tempfile::TempDir::new()?;
            let codex_home = temp.path().join(".codex");
            let sessions = codex_home.join("sessions/2026/11/10");
            std::fs::create_dir_all(&sessions)?;
            let workspace = temp.path().join("workspace");
            let elsewhere = temp.path().join("elsewhere");
            std::fs::create_dir_all(&workspace)?;
            std::fs::create_dir_all(&elsewhere)?;
            let hour_ago = SystemTime::now() - Duration::from_secs(3_600);
            let continued = "019a0000-0000-7000-8000-0000000000a1";
            let path = codex_rollout_at(
                &sessions,
                "continued",
                &workspace,
                continued,
                "cli".into(),
                hour_ago,
            )?;
            let exec = codex_rollout_at(
                &sessions,
                "exec",
                &workspace,
                "019a0000-0000-7000-8000-0000000000a2",
                "exec".into(),
                hour_ago + Duration::from_secs(60),
            )?;
            let other = codex_rollout_at(
                &sessions,
                "elsewhere",
                &elsewhere,
                "019a0000-0000-7000-8000-0000000000a3",
                "cli".into(),
                hour_ago + Duration::from_secs(120),
            )?;
            if tie {
                codex_rollout_at(
                    &sessions,
                    "tied",
                    &workspace,
                    "019a0000-0000-7000-8000-0000000000a4",
                    "cli".into(),
                    hour_ago,
                )?;
            }
            let start_offset = std::fs::metadata(&path)?.len();
            let plan = prepare_recorder_session_watcher(
                &AgentType::Codex,
                &env(&[("CODEX_HOME", codex_home.to_str().context("UTF-8")?)]),
                &workspace,
            )?
            .continuing_launch(launch_resume(
                &AgentType::Codex,
                &strings(&["resume", "--last"]),
            ));
            anyhow::ensure!(
                plan.continued_session_id() == (!tie).then_some(continued),
                "tie={tie}: named {:?}",
                plan.continued_session_id()
            );
            let stop = Arc::new(AtomicBool::new(false));
            let mut events = spawn_recorder_session_watcher(AgentType::Codex, plan, stop.clone())
                .context("Codex recorder watcher unavailable")?;
            append(&exec, &codex_user_message("EXEC-MUTATION"))?;
            append(&other, &codex_user_message("ELSEWHERE-MUTATION"))?;
            if !tie {
                // The named session is followed only once the agent writes
                // to it: until then nothing is forwarded, not even its
                // header, so a pick the agent did not continue is never
                // reported.
                let early = tokio::time::timeout(Duration::from_secs(3), events.recv()).await;
                anyhow::ensure!(
                    early.is_err(),
                    "forwarded before the agent wrote to the named session: {early:?}; {}",
                    log.failure_hint()
                );
            }
            append(&path, &codex_user_message("RESUMED-NEW-TURN"))?;
            if tie {
                nothing_forwarded_within(&mut events, &stop, Duration::from_secs(5)).await?;
                log.append("tie=true forwarded=[]")?;
                continue;
            }
            let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .with_context(|| format!("wait; {}", log.failure_hint()))?
                .with_context(|| format!("closed; {}", log.failure_hint()))?;
            let forwarded = drain_after_stop(&mut events, &stop, first).await;
            let seen = headers_and_messages(&forwarded);
            log.append(format!("tie=false forwarded={seen:?}"))?;
            anyhow::ensure!(
                seen == vec![
                    format!("header:{continued}"),
                    "user:RESUMED-NEW-TURN".to_string()
                ],
                "the header, then the appended turn only: {seen:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                forwarded
                    .iter()
                    .filter(|event| !matches!(
                        event.entry_type,
                        SessionEntryType::SessionHeader { .. }
                    ))
                    .all(|event| event.file_offset >= start_offset),
                "an event of the history was forwarded; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Which session `opencode --continue` names on OpenCode's JSON store
    /// (OpenCode 1.1.x, `storage/session/<projectID>/<id>.json`): the
    /// workspace's most recently updated (`time.updated`) session without a
    /// `parentID`; another directory's or a sub-agent's more recent session
    /// is not it, and a tie names none.
    #[test]
    #[serial_test::parallel(env)]
    fn an_opencode_continue_on_the_json_store_names_the_session_opencode_picks() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let workspace = temp.path().join("workspace");
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&elsewhere)?;
        let workspace = workspace.canonicalize()?;
        let data_home = temp.path().join("data");
        let sessions = data_home.join("opencode/storage/session/global");
        std::fs::create_dir_all(&sessions)?;
        let session = |id: &str, directory: &Path, parent: Option<&str>, updated: i64| {
            std::fs::write(
                sessions.join(format!("{id}.json")),
                serde_json::json!({
                    "id": id, "version": "1.1.23", "projectID": "global",
                    "directory": directory, "parentID": parent, "title": "Session",
                    "time": {"created": updated, "updated": updated},
                })
                .to_string(),
            )
        };
        session("ses_main", &workspace, None, 1_000)?;
        session("ses_child", &workspace, Some("ses_main"), 3_000)?;
        session("ses_elsewhere", &elsewhere, None, 4_000)?;
        let opencode_env = env(&[("XDG_DATA_HOME", data_home.to_str().context("UTF-8")?)]);
        let named = || -> Result<Option<String>> {
            let plan =
                prepare_recorder_session_watcher(&AgentType::OpenCode, &opencode_env, &workspace)?
                    .continuing_launch(launch_resume(
                        &AgentType::OpenCode,
                        &strings(&["--continue"]),
                    ));
            Ok(plan.continued_session_id().map(str::to_owned))
        };
        assert_eq!(named()?.as_deref(), Some("ses_main"));
        session("ses_tied", &workspace, None, 1_000)?;
        assert_eq!(named()?, None);
        Ok(())
    }

    /// Discovery wakeups (`specs/AHR-Event-Fusion.md` § "Discovery
    /// wakeups"): an idle discovery rescans nothing on a timer, and every
    /// change it must see still wakes it.
    ///
    /// The counters these tests read ([`DiscoveryStats`]) are the watcher's
    /// own; the file system, its change notifications and the registry
    /// files are real. The one injected condition is
    /// [`NativeSessionWatchPlan::with_discovery_polling`], which takes the
    /// fallback a recorder takes when its roots cannot be watched (the
    /// per-user inotify limits): exhausting a host-wide kernel limit from a
    /// test would break every other process of the user.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    mod discovery_wakeups {
        use super::*;

        /// A Claude Code config directory with a history: `projects` project
        /// directories of `files` transcripts each, all of another workspace
        /// and older than any launch, and `entries` live registry entries
        /// (this process's pid, as every Claude Code process of a busy host
        /// has one).
        fn claude_home(
            temp: &Path,
            projects: usize,
            files: usize,
            entries: usize,
        ) -> Result<PathBuf> {
            let config = temp.join("claude-config");
            let elsewhere = temp.join("elsewhere");
            std::fs::create_dir_all(&elsewhere).context("create the other workspace")?;
            for project in 0..projects {
                let dir = config.join("projects").join(format!("project-{project}"));
                std::fs::create_dir_all(&dir).context("create a history project")?;
                for file in 0..files {
                    std::fs::write(
                        dir.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
                        claude_user_message(&elsewhere, &format!("HISTORY_{project}_{file}")),
                    )
                    .context("write a history transcript")?;
                }
            }
            let sessions = config.join("sessions");
            std::fs::create_dir_all(&sessions).context("create the registry")?;
            for entry in 0..entries {
                std::fs::write(
                    sessions.join(format!("{}.json", 4_000_000 + entry)),
                    serde_json::json!({
                        "pid": std::process::id(),
                        "sessionId": uuid::Uuid::new_v4().to_string(),
                    })
                    .to_string(),
                )
                .context("write a registry entry")?;
            }
            Ok(config)
        }

        struct Started {
            stats: Arc<DiscoveryStats>,
            events: mpsc::Receiver<SessionFileEvent>,
            stop: Arc<AtomicBool>,
        }

        fn start(config: &Path, workspace: &Path, polling: Option<&str>) -> Result<Started> {
            std::fs::create_dir_all(workspace).context("create the workspace")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let mut plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, workspace)?
                    .with_agent_pid(Some(std::process::id()));
            if let Some(reason) = polling {
                plan = plan.with_discovery_polling(reason);
            }
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                .context("Claude Code has a recorder watcher")?;
            Ok(Started {
                stats,
                events,
                stop,
            })
        }

        /// Wait until the first pass has run.
        async fn first_pass(stats: &DiscoveryStats) -> Result<()> {
            tokio::time::timeout(Duration::from_secs(10), async {
                while stats.passes() == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .context("the first discovery pass did not run")
        }

        /// The next user message forwarded within `within`.
        async fn next_message(
            events: &mut mpsc::Receiver<SessionFileEvent>,
            within: Duration,
        ) -> Option<String> {
            tokio::time::timeout(within, async {
                loop {
                    let event = events.recv().await?;
                    if let SessionEntryType::UserMessage { content } = event.entry_type {
                        return Some(content);
                    }
                }
            })
            .await
            .ok()
            .flatten()
        }

        /// This process's user plus system CPU time.
        fn process_cpu() -> Duration {
            // SAFETY: `getrusage` only writes the zeroed struct it is given.
            let usage = unsafe {
                let mut usage: libc::rusage = std::mem::zeroed();
                libc::getrusage(libc::RUSAGE_SELF, &mut usage);
                usage
            };
            let time = |tv: libc::timeval| {
                Duration::from_secs(u64::try_from(tv.tv_sec).unwrap_or(0))
                    + Duration::from_micros(u64::try_from(tv.tv_usec).unwrap_or(0))
            };
            time(usage.ru_utime) + time(usage.ru_stime)
        }

        /// The operator's requirement: idle recorders do not rescan their
        /// session directories on a timer. Several idle recorders over a
        /// populated home must, together, stay within a budget of passes,
        /// directory listings, registry-entry reads and CPU that a timer
        /// rescan exceeds many times over.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn idle_discovery_does_not_rescan_its_roots_on_a_timer() -> Result<()> {
            const WATCHERS: usize = 4;
            const IDLE: Duration = Duration::from_secs(4);
            let log = RecorderIngestTestLog::new("idle-discovery-budget")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 40, 25, 30)?;
            let mut started = Vec::new();
            for index in 0..WATCHERS {
                started.push(start(
                    &config,
                    &temp.path().join(format!("ws-{index}")),
                    None,
                )?);
            }
            for watcher in &started {
                first_pass(&watcher.stats).await?;
            }
            // Let the start settle (a lease refresh, a first registry read).
            tokio::time::sleep(Duration::from_millis(500)).await;
            let before = started
                .iter()
                .map(|watcher| {
                    (
                        watcher.stats.passes(),
                        watcher.stats.directories_read(),
                        watcher.stats.registry_entries_read(),
                    )
                })
                .collect::<Vec<_>>();
            let cpu_before = process_cpu();
            tokio::time::sleep(IDLE).await;
            let cpu = process_cpu().saturating_sub(cpu_before);
            let mut over = Vec::new();
            for (index, (watcher, (passes, directories, entries))) in
                started.iter().zip(before).enumerate()
            {
                let passes = watcher.stats.passes() - passes;
                let directories = watcher.stats.directories_read() - directories;
                let entries = watcher.stats.registry_entries_read() - entries;
                log.append(format!(
                    "watcher={index} polling={} passes={passes} directories_read={directories} \
                     registry_entries_read={entries}",
                    watcher.stats.polling()
                ))?;
                // One pass at most (a change the fixture's own writes
                // reported late), and no registry entry parsed again.
                if watcher.stats.polling() || passes > 1 || directories > 41 || entries > 0 {
                    over.push(index);
                }
            }
            log.append(format!("idle={IDLE:?} cpu_ms={}", cpu.as_millis()))?;
            for watcher in &started {
                watcher.stop.store(true, Ordering::Relaxed);
            }
            anyhow::ensure!(
                over.is_empty(),
                "idle recorders {over:?} rescanned their roots while nothing changed; {}",
                log.failure_hint()
            );
            // Four idle recorders for four seconds: well under a tenth of a
            // core between them (a timer rescan of this home takes several
            // times that).
            anyhow::ensure!(
                cpu < IDLE / 10,
                "idle recorders used {cpu:?} of CPU in {IDLE:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A transcript created while discovery idles is found by its change,
        /// long before the safety rescan, and its records are forwarded once
        /// each, in order. Stopping releases the watcher's inotify instance.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_new_transcript_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-new-transcript")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 3, 3, 3)?;
            #[cfg(target_os = "linux")]
            let inotify_before = inotify_instances()?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let session_id = uuid::Uuid::new_v4().to_string();
            let project = own_project(&config, &workspace);
            std::fs::create_dir_all(&project).context("create the new project")?;
            let transcript = project.join(format!("{session_id}.jsonl"));
            let records = ["FIRST", "SECOND", "THIRD"]
                .iter()
                .map(|content| {
                    claude_user_message_with_lineage(&workspace, &session_id, false, None, content)
                })
                .collect::<String>();
            std::fs::write(&transcript, records).context("write the transcript")?;
            let mut seen = Vec::new();
            while seen.len() < 3 {
                match next_message(&mut started.events, Duration::from_secs(5)).await {
                    Some(content) => seen.push(content),
                    None => break,
                }
            }
            log.append(format!("seen={seen:?} passes={}", started.stats.passes()))?;
            anyhow::ensure!(
                seen == ["FIRST", "SECOND", "THIRD"],
                "the new transcript was not forwarded once, in order: {seen:?}; {}",
                log.failure_hint()
            );
            // No duplicate follows.
            anyhow::ensure!(
                next_message(&mut started.events, Duration::from_millis(500)).await.is_none(),
                "a record was forwarded twice; {}",
                log.failure_hint()
            );
            started.stop.store(true, Ordering::Relaxed);
            tokio::time::timeout(Duration::from_secs(20), async {
                while started.events.recv().await.is_some() {}
            })
            .await
            .context("the watcher did not stop")?;
            #[cfg(target_os = "linux")]
            {
                let inotify_after = inotify_instances()?;
                log.append(format!(
                    "inotify before={inotify_before} after={inotify_after}"
                ))?;
                anyhow::ensure!(
                    inotify_after <= inotify_before,
                    "the stopped watcher kept its inotify instance ({inotify_before} -> \
                     {inotify_after}); {}",
                    log.failure_hint()
                );
            }
            log.append("result=ok")?;
            Ok(())
        }

        /// This process's open inotify instances.
        #[cfg(target_os = "linux")]
        fn inotify_instances() -> Result<usize> {
            let mut count = 0;
            for entry in std::fs::read_dir("/proc/self/fd").context("read /proc/self/fd")? {
                let entry = entry.context("read a descriptor")?;
                if std::fs::read_link(entry.path())
                    .is_ok_and(|target| target.as_os_str() == "anon_inode:inotify")
                {
                    count += 1;
                }
            }
            Ok(count)
        }

        /// A transcript created empty and given its first record only after
        /// the follow-up window: the append alone wakes discovery.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_append_to_an_unproven_transcript_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-append")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(&transcript, "").context("create the empty transcript")?;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;
            let passes = started.stats.passes();
            tokio::time::sleep(Duration::from_secs(1)).await;
            anyhow::ensure!(
                started.stats.passes() == passes,
                "discovery kept passing after the follow-up window; {}",
                log.failure_hint()
            );
            append(
                &transcript,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "LATE"),
            )?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            log.append(format!("seen={seen:?}"))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                seen.as_deref() == Some("LATE"),
                "the first record appended to an empty transcript was not found; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A transcript renamed into a root (written elsewhere first) wakes
        /// discovery.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_transcript_renamed_into_a_root_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-rename")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let session_id = uuid::Uuid::new_v4().to_string();
            let staged = temp.path().join("staged.jsonl");
            std::fs::write(
                &staged,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "RENAMED"),
            )
            .context("stage the transcript")?;
            std::fs::rename(
                &staged,
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
            )
            .context("rename the transcript into the root")?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            log.append(format!("seen={seen:?}"))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                seen.as_deref() == Some("RENAMED"),
                "a transcript renamed into the root was not found; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A root removed while discovery idles (moved away: its identity is
        /// gone) stops the watcher at once, fail-closed, rather than at the
        /// safety rescan.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_removed_root_stops_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-removed-root")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            std::fs::rename(config.join("projects"), config.join("projects-moved"))
                .context("move the root away")?;
            let closed = tokio::time::timeout(Duration::from_secs(5), async {
                while started.events.recv().await.is_some() {}
            })
            .await
            .is_ok();
            log.append(format!("closed={closed} passes={}", started.stats.passes()))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                closed,
                "the watcher did not stop when its root was moved away; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A sub-agent transcript in a directory created after the main
        /// transcript was pinned (a new directory under the recursive watch)
        /// wakes discovery.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_transcript_in_a_new_directory_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-new-directory")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let project = own_project(&config, &workspace);
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "MAIN"),
            )
            .context("write the main transcript")?;
            let main = next_message(&mut started.events, Duration::from_secs(5)).await;
            anyhow::ensure!(
                main.as_deref() == Some("MAIN"),
                "the main transcript was not followed: {main:?}; {}",
                log.failure_hint()
            );
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;
            let sidechains = project.join(&session_id).join("subagents");
            std::fs::create_dir_all(&sidechains).context("create the sub-agent directory")?;
            std::fs::write(
                sidechains.join("agent-reviewer.jsonl"),
                claude_user_message_with_lineage(
                    &workspace,
                    &session_id,
                    true,
                    Some("reviewer"),
                    "SIDECHAIN",
                ),
            )
            .context("write the sub-agent transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            log.append(format!("seen={seen:?}"))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                seen.as_deref() == Some("SIDECHAIN"),
                "a sub-agent transcript in a new directory was not found; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A root that does not exist at launch is watched through its
        /// deepest existing ancestor; once created, its transcripts are found.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_root_created_after_launch_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-late-root")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = temp.path().join("fresh-config");
            std::fs::create_dir_all(&config).context("create the config dir")?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let session_id = uuid::Uuid::new_v4().to_string();
            let project = own_project(&config, &workspace);
            std::fs::create_dir_all(&project).context("create the root")?;
            std::fs::write(
                project.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "LATE_ROOT"),
            )
            .context("write the transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            log.append(format!("seen={seen:?}"))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                seen.as_deref() == Some("LATE_ROOT"),
                "a transcript under a root created after launch was not found; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// Another workspace's session, started after the launch and written
        /// to all the time, is rejected once: its appends wake nothing.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn appends_to_another_workspaces_session_do_not_wake_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-foreign-appends")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let elsewhere = temp.path().join("elsewhere");
            let foreign_id = uuid::Uuid::new_v4().to_string();
            let foreign = config.join(format!("projects/project-1/{foreign_id}.jsonl"));
            std::fs::write(
                &foreign,
                claude_user_message_with_lineage(&elsewhere, &foreign_id, false, None, "F0"),
            )
            .context("write the foreign transcript")?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let passes = started.stats.passes();
            for index in 0..20 {
                append(
                    &foreign,
                    &claude_user_message_with_lineage(
                        &elsewhere,
                        &foreign_id,
                        false,
                        None,
                        &format!("F{index}"),
                    ),
                )?;
                tokio::time::sleep(Duration::from_millis(75)).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let woken = started.stats.passes() - passes;
            log.append(format!("passes_during_foreign_appends={woken}"))?;
            // Our own session is still found.
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "OURS"),
            )
            .context("write our transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                woken == 0,
                "appends to another workspace's session woke discovery {woken} times; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                seen.as_deref() == Some("OURS"),
                "our transcript was not found after the foreign appends: {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// The project directory Claude Code keeps `workspace`'s sessions in.
        fn own_project(config: &Path, workspace: &Path) -> PathBuf {
            config
                .join("projects")
                .join(crate::claude_code::session_store::claude_project_dir_for_cwd(workspace))
        }

        /// `name` in `workspace`'s project directory, which is created.
        fn own_file(config: &Path, workspace: &Path, name: &str) -> Result<PathBuf> {
            let project = own_project(config, workspace);
            std::fs::create_dir_all(&project).context("create the workspace's project")?;
            Ok(project.join(name))
        }

        /// Other sessions of the home write all the time, each in its own
        /// workspace's project directory: appends, new transcripts, a
        /// sub-agent's transcript in a new directory. A recorder receives
        /// none of it, not as a pass and not as a file-system event: on a host
        /// of a hundred sessions, a watch that received every session's writes
        /// cost every recorder (and macOS's fseventsd, once per watcher) a
        /// hundred deliveries per write. A new project directory of another
        /// workspace is an entry of `projects` the recorder may receive, and
        /// it wakes no pass. The recorder's own session, written afterwards in
        /// its own project directory, is still found.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn other_sessions_writes_do_not_reach_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-other-sessions-writes")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 6, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            // FSEvents delivers a second after a change: let the start's own
            // reads and the first lease refresh go by.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let (events, passes) = (started.stats.watch_events(), started.stats.passes());
            let elsewhere = temp.path().join("elsewhere");
            for round in 0..10 {
                for project in 0..6 {
                    let dir = config.join(format!("projects/project-{project}"));
                    let session_id = uuid::Uuid::new_v4().to_string();
                    let line = claude_user_message_with_lineage(
                        &elsewhere,
                        &session_id,
                        false,
                        None,
                        &format!("OTHER_{round}_{project}"),
                    );
                    let existing = std::fs::read_dir(&dir)
                        .context("list another project")?
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
                        .context("another project has a transcript")?;
                    append(&existing, &line)?;
                    if round % 3 == 0 {
                        std::fs::write(dir.join(format!("{session_id}.jsonl")), &line)
                            .context("write another session's transcript")?;
                        let subagents = dir.join(&session_id).join("subagents");
                        std::fs::create_dir_all(&subagents)
                            .context("create another session's sub-agent directory")?;
                        std::fs::write(subagents.join("agent-a.jsonl"), &line)
                            .context("write another session's sub-agent transcript")?;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let received = started.stats.watch_events() - events;
            let woken = started.stats.passes() - passes;
            log.append(format!("events_received={received} passes={woken}"))?;
            anyhow::ensure!(
                received == 0 && woken == 0,
                "other sessions' writes reached idle discovery: {received} file-system events, \
                 {woken} passes; {}",
                log.failure_hint()
            );
            // A new project directory of another workspace wakes no pass.
            let other = config.join("projects/-another-workspace");
            std::fs::create_dir_all(&other).context("create another project directory")?;
            std::fs::write(
                other.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
                claude_user_message(&elsewhere, "ELSEWHERE"),
            )
            .context("write in another project directory")?;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let woken = started.stats.passes() - passes;
            log.append(format!("passes_after_another_project={woken}"))?;
            anyhow::ensure!(
                woken == 0,
                "another workspace's new project directory woke {woken} passes; {}",
                log.failure_hint()
            );
            let session_id = uuid::Uuid::new_v4().to_string();
            let own = own_project(&config, &workspace);
            std::fs::create_dir_all(&own).context("create our project directory")?;
            std::fs::write(
                own.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "OURS"),
            )
            .context("write our transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(5)).await;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                seen.as_deref() == Some("OURS"),
                "our transcript was not found: {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// The recorder's own project directory does not exist at launch (a
        /// workspace Claude Code has not run in): its creation wakes
        /// discovery, which watches it from then on, and the session in it,
        /// and a sub-agent transcript the session starts later in a new
        /// directory below it, are forwarded.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_project_directory_created_after_launch_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-late-project-directory")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let own = own_project(&config, &workspace);
            anyhow::ensure!(
                !own.exists(),
                "the fixture has no project directory of ours"
            );
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::create_dir_all(&own).context("create our project directory")?;
            std::fs::write(
                own.join(format!("{session_id}.jsonl")),
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "MAIN"),
            )
            .context("write our transcript")?;
            let main = next_message(&mut started.events, Duration::from_secs(5)).await;
            log.append(format!("main={main:?} passes={}", started.stats.passes()))?;
            anyhow::ensure!(
                main.as_deref() == Some("MAIN"),
                "the session in the new project directory was not found: {main:?}; {}",
                log.failure_hint()
            );
            let subagents = own.join(&session_id).join("subagents");
            std::fs::create_dir_all(&subagents).context("create the sub-agent directory")?;
            std::fs::write(
                subagents.join("agent-a1.jsonl"),
                claude_user_message_with_lineage(
                    &workspace,
                    &session_id,
                    true,
                    Some("a1"),
                    "SUBAGENT",
                ),
            )
            .context("write the sub-agent transcript")?;
            let sub = next_message(&mut started.events, Duration::from_secs(5)).await;
            started.stop.store(true, Ordering::Relaxed);
            log.append(format!("sub={sub:?}"))?;
            anyhow::ensure!(
                sub.as_deref() == Some("SUBAGENT"),
                "the sub-agent transcript was not found: {sub:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A daemon's task-manager socket serving only native-watch
        /// subscribers through one hub, as the daemon does
        /// (`ah_server::recorder::RecordingAggregator`); the test stands in
        /// for the daemon's other connections, which these tests do not
        /// make. Dropping the returned task stops it.
        struct TestDaemon {
            socket: PathBuf,
            hub: crate::session_watchers::native_watch_hub::NativeWatchHub,
            accept: tokio::task::JoinHandle<()>,
            served: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
        }

        impl TestDaemon {
            fn start(dir: &Path) -> Result<Self> {
                use crate::session_watchers::native_watch_hub::{
                    NativeWatchHub, serve_native_watch_subscriber,
                };
                let socket = dir.join("task-manager.sock");
                let mut listener = ah_ipc::IpcListener::bind(&socket).context("bind the socket")?;
                let hub = NativeWatchHub::spawn();
                let served = Arc::new(std::sync::Mutex::new(Vec::new()));
                let accept = {
                    let hub = hub.clone();
                    let served = Arc::clone(&served);
                    tokio::spawn(async move {
                        while let Ok(mut stream) = listener.accept().await {
                            let hub = hub.clone();
                            let task = tokio::spawn(async move {
                                if let Ok(ah_core::task_manager_wire::TaskManagerMessage::RegisterNativeWatchSubscriber(first)) =
                                    ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut stream).await
                                {
                                    let _ = serve_native_watch_subscriber(&hub, stream, &first).await;
                                }
                            });
                            if let Ok(mut served) = served.lock() {
                                served.push(task);
                            }
                        }
                    })
                };
                Ok(Self {
                    socket,
                    hub,
                    accept,
                    served,
                })
            }

            /// The daemon goes away: its listener and every subscriber
            /// connection close.
            fn stop(&self) {
                self.accept.abort();
                if let Ok(served) = self.served.lock() {
                    for task in served.iter() {
                        task.abort();
                    }
                }
            }
        }

        fn start_with_daemon(config: &Path, workspace: &Path, socket: &Path) -> Result<Started> {
            start_with_daemons(config, workspace, &[socket.to_path_buf()])
        }

        fn start_with_daemons(
            config: &Path,
            workspace: &Path,
            sockets: &[PathBuf],
        ) -> Result<Started> {
            std::fs::create_dir_all(workspace).context("create the workspace")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    .with_native_watch_sockets(sockets.to_vec());
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                .context("Claude Code has a recorder watcher")?;
            Ok(Started {
                stats,
                events,
                stop,
            })
        }

        /// The operator's decision (2026-11-25): the daemon watches once per
        /// host. Three recordings of one home subscribe to the daemon: the
        /// host holds the hub's one watcher and none of the recordings
        /// watches for itself; another session's writes reach none of them
        /// (not as a nudge, not as a pass); a recording's own new session
        /// and a later write to it are still found, through the daemon.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn recordings_subscribed_to_the_daemon_share_its_one_watch() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-daemon-watch")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 4, 2, 2)?;
            let daemon = TestDaemon::start(&base)?;
            let mut started = Vec::new();
            for index in 0..3 {
                started.push(start_with_daemon(
                    &config,
                    &base.join(format!("ws-{index}")),
                    &daemon.socket,
                )?);
            }
            for watcher in &started {
                first_pass(&watcher.stats).await?;
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let subscribed = started.iter().filter(|watcher| watcher.stats.daemon_watch()).count();
            log.append(format!(
                "subscribed={subscribed} hub_watchers={}",
                daemon.hub.stats().watchers()
            ))?;
            anyhow::ensure!(
                subscribed == 3 && daemon.hub.stats().watchers() == 1,
                "every recording subscribes and the host holds one watcher: {subscribed} \
                 subscribed, {} watchers; {}",
                daemon.hub.stats().watchers(),
                log.failure_hint()
            );
            let before = started
                .iter()
                .map(|watcher| (watcher.stats.watch_events(), watcher.stats.passes()))
                .collect::<Vec<_>>();
            // Another workspace's session writes all the time.
            let elsewhere = base.join("elsewhere");
            let other = config.join("projects/project-0");
            std::fs::write(
                other.join("busy.jsonl"),
                claude_user_message(&elsewhere, "OTHER"),
            )
            .context("start another session's transcript")?;
            for index in 0..10 {
                append(
                    &other.join("busy.jsonl"),
                    &claude_user_message(&elsewhere, &format!("OTHER_{index}")),
                )?;
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            for (watcher, (events, passes)) in started.iter().zip(&before) {
                let received = watcher.stats.watch_events() - events;
                let woken = watcher.stats.passes() - passes;
                anyhow::ensure!(
                    received == 0 && woken == 0,
                    "another session's writes reached a subscribed recording: {received} \
                     nudges, {woken} passes; {}",
                    log.failure_hint()
                );
            }
            // Recording 0's own session, in its own project directory.
            let workspace = base.join("ws-0");
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(
                &transcript,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "FIRST"),
            )
            .context("write our transcript")?;
            let first = next_message(&mut started[0].events, Duration::from_secs(8)).await;
            append(
                &transcript,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "SECOND"),
            )?;
            let second = next_message(&mut started[0].events, Duration::from_secs(8)).await;
            log.append(format!("first={first:?} second={second:?}"))?;
            for watcher in &started {
                watcher.stop.store(true, Ordering::Relaxed);
            }
            daemon.stop();
            anyhow::ensure!(
                first.as_deref() == Some("FIRST") && second.as_deref() == Some("SECOND"),
                "the recording's own session was not followed through the daemon: \
                 {first:?} {second:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// The daemon goes away while a recording idles: the recording
        /// watches for itself again (one full pass), and a session written
        /// afterwards is found by its own watch.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_recording_watches_for_itself_when_the_daemon_goes_away() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-daemon-gone")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let daemon = TestDaemon::start(&base)?;
            let workspace = base.join("ws");
            let mut started = start_with_daemon(&config, &workspace, &daemon.socket)?;
            first_pass(&started.stats).await?;
            anyhow::ensure!(
                started.stats.daemon_watch(),
                "the daemon watches; {}",
                log.failure_hint()
            );
            daemon.stop();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while started.stats.daemon_watch() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            anyhow::ensure!(
                !started.stats.daemon_watch(),
                "the recording did not notice the daemon go; {}",
                log.failure_hint()
            );
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "AFTER"),
            )
            .context("write our transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(8)).await;
            started.stop.store(true, Ordering::Relaxed);
            log.append(format!(
                "seen={seen:?} watch_events={}",
                started.stats.watch_events()
            ))?;
            anyhow::ensure!(
                seen.as_deref() == Some("AFTER"),
                "the session written after the daemon went was not found: {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A fleet session: `claude --resume <id>` recorded while the
        /// daemon watches for the recording (`specs/AHR-Event-Fusion.md`
        /// § "Discovery wakeups through the daemon"), its `subagents/`
        /// directory there from earlier sub-agents. A sub-agent the agent
        /// starts after the recording has gone idle writes its own
        /// transcript, and its lines are forwarded with the main
        /// transcript's (Session-Activity-States.md § Where the state is
        /// computed: the ledger reads "the main and the sub-agent
        /// transcripts").
        ///
        /// `sub_agent` says how the sub-agent's first line differs from the
        /// launch's: started `started_after` the launch (a sub-agent of a
        /// session that has run for hours, past the launch boundary's clock
        /// skew), in the subdirectory `in_subdir` of the workspace (the agent
        /// moved into a checkout there before starting it). Neither stops it
        /// joining its session by lineage. `of_another_session` puts it under
        /// another session of the same project directory instead, which it
        /// names: lineage to that session joins nothing of this recording's,
        /// and it is not forwarded.
        async fn a_resumed_session_follows_a_late_sub_agent(
            daemon: bool,
            sub_agent: LateSubAgent,
        ) -> Result<()> {
            const IDLE: Duration = Duration::from_secs(4);
            let log = RecorderIngestTestLog::new(&format!(
                "resumed-late-sub-agent-{}{}",
                if daemon { "daemon" } else { "own-watch" },
                sub_agent.label()
            ))?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let main = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(
                &main,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "EARLIER"),
            )
            .context("write the history before the resume")?;
            let subagents = main.with_extension("").join("subagents");
            std::fs::create_dir_all(&subagents).context("create the sub-agent directory")?;
            std::fs::write(
                subagents.join("agent-earlier.jsonl"),
                claude_user_message_with_lineage(
                    &workspace,
                    &session_id,
                    true,
                    Some("earlier"),
                    "EARLIER_SIDECHAIN",
                ),
            )
            .context("write an earlier sub-agent")?;
            let test_daemon = if daemon {
                Some(TestDaemon::start(&base)?)
            } else {
                None
            };
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let plan = prepare_recorder_session_watcher_resuming_id(
                &AgentType::ClaudeCode,
                &watcher_env,
                &workspace,
                &session_id,
            )?
            .with_agent_pid(Some(std::process::id()))
            .with_native_watch_sockets(test_daemon.as_ref().map(|d| d.socket.clone()));
            anyhow::ensure!(plan.resumed.is_some(), "the resumed transcript is taken");
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                    .context("Claude Code has a recorder watcher")?;
            first_pass(&stats).await?;
            append(
                &main,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "RESUMED"),
            )?;
            let resumed = next_message(&mut events, Duration::from_secs(8)).await;
            tokio::time::sleep(IDLE).await;
            let daemon_watch = stats.daemon_watch();
            let sub_cwd = match sub_agent.in_subdir {
                Some(subdir) => {
                    let dir = workspace.join(subdir);
                    std::fs::create_dir_all(&dir).context("create the subdirectory")?;
                    dir
                }
                None => workspace.clone(),
            };
            let (sub_dir, sub_session_id) = if sub_agent.of_another_session {
                let other = uuid::Uuid::new_v4().to_string();
                let dir = main.with_file_name(&other).join("subagents");
                std::fs::create_dir_all(&dir).context("create another session's sub-agents")?;
                (dir, other)
            } else {
                (subagents.clone(), session_id.clone())
            };
            let mut line: serde_json::Value = serde_json::from_str(
                claude_user_message_with_lineage(
                    &sub_cwd,
                    &sub_session_id,
                    true,
                    Some("late"),
                    "LATE_SIDECHAIN",
                )
                .trim_end(),
            )
            .context("the fixture line is JSON")?;
            line["timestamp"] = serde_json::Value::from(
                (chrono::Utc::now()
                    + chrono::Duration::from_std(sub_agent.started_after)
                        .context("a representable offset")?)
                .to_rfc3339(),
            );
            std::fs::write(sub_dir.join("agent-late.jsonl"), format!("{line}\n"))
                .context("write the late sub-agent")?;
            let late = next_message(&mut events, Duration::from_secs(8)).await;
            log.append(format!(
                "resumed={resumed:?} late={late:?} daemon_watch={daemon_watch} passes={}",
                stats.passes()
            ))?;
            stop.store(true, Ordering::Relaxed);
            if let Some(test_daemon) = &test_daemon {
                test_daemon.stop();
            }
            anyhow::ensure!(
                resumed.as_deref() == Some("RESUMED"),
                "the resumed main transcript was not followed: {resumed:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                daemon_watch == daemon,
                "the daemon watch is {daemon_watch}, expected {daemon}; {}",
                log.failure_hint()
            );
            if sub_agent.of_another_session {
                anyhow::ensure!(
                    late.is_none(),
                    "another session's sub-agent was forwarded: {late:?}; {}",
                    log.failure_hint()
                );
            } else {
                anyhow::ensure!(
                    late.as_deref() == Some("LATE_SIDECHAIN"),
                    "the late sub-agent's transcript was not forwarded: {late:?}; {}",
                    log.failure_hint()
                );
            }
            log.append("result=ok")?;
            Ok(())
        }

        /// How a late sub-agent's first line differs from the launch's.
        #[derive(Debug, Clone, Copy, Default)]
        struct LateSubAgent {
            started_after: Duration,
            in_subdir: Option<&'static str>,
            of_another_session: bool,
        }

        impl LateSubAgent {
            fn label(self) -> String {
                let mut label = String::new();
                if !self.started_after.is_zero() {
                    label.push_str(&format!("-after-{}s", self.started_after.as_secs()));
                }
                if let Some(subdir) = self.in_subdir {
                    label.push_str(&format!("-in-{subdir}"));
                }
                if self.of_another_session {
                    label.push_str("-of-another-session");
                }
                label
            }
        }

        /// Past the launch boundary's accepted clock skew (5 minutes).
        const HOURS_INTO_THE_SESSION: Duration = Duration::from_secs(3 * 3600);

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_resumed_session_follows_a_late_sub_agent_through_the_daemon() -> Result<()> {
            a_resumed_session_follows_a_late_sub_agent(true, LateSubAgent::default()).await
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_resumed_session_follows_a_late_sub_agent_with_its_own_watch() -> Result<()> {
            a_resumed_session_follows_a_late_sub_agent(false, LateSubAgent::default()).await
        }

        /// d2205974 (issue 2026-12-04, known and empty): a sub-agent started
        /// three hours into its session, in the launch's workspace.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_resumed_session_follows_a_sub_agent_started_hours_after_its_launch() -> Result<()>
        {
            a_resumed_session_follows_a_late_sub_agent(
                true,
                LateSubAgent {
                    started_after: HOURS_INTO_THE_SESSION,
                    in_subdir: None,
                    of_another_session: false,
                },
            )
            .await
        }

        /// 8d896e38 (issue 2026-12-04, known and empty): a sub-agent started
        /// in a checkout below the launch's workspace, soon after the launch.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_resumed_session_follows_a_sub_agent_started_in_a_subdirectory() -> Result<()> {
            a_resumed_session_follows_a_late_sub_agent(
                true,
                LateSubAgent {
                    started_after: Duration::ZERO,
                    in_subdir: Some("checkout"),
                    of_another_session: false,
                },
            )
            .await
        }

        /// The control: a late sub-agent of another session in the same
        /// project directory, in a subdirectory, is not this recording's.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_resumed_session_does_not_follow_a_late_sub_agent_of_another_session()
        -> Result<()> {
            a_resumed_session_follows_a_late_sub_agent(
                true,
                LateSubAgent {
                    started_after: HOURS_INTO_THE_SESSION,
                    in_subdir: Some("checkout"),
                    of_another_session: true,
                },
            )
            .await
        }

        /// This process's read syscalls (`syscr` in `/proc/self/io`). Each
        /// test runs in a process of its own (nextest), so they are this
        /// test's.
        #[cfg(target_os = "linux")]
        fn read_syscalls() -> Option<u64> {
            std::fs::read_to_string("/proc/self/io")
                .ok()?
                .lines()
                .find_map(|line| line.strip_prefix("syscr: ")?.trim().parse().ok())
        }

        /// `specs/AHR-Event-Fusion.md` § "Tail wakeups": a recording that
        /// follows its own session while the agent waits for input costs
        /// nothing on a clock. Its watcher waits for the nudge the
        /// discovery's watch (`daemon`: the daemon's) gives when the file
        /// changes, not on a 50 ms poll, and its forwarder waits for an event
        /// or for the recording to stop, not on a 20 Hz tick. A line the agent
        /// appends afterwards is forwarded at once, woken by the nudge: the
        /// watcher's fallback here is longer than the test.
        async fn an_idle_followed_session_costs_no_wakeups(daemon: bool) -> Result<()> {
            const IDLE: Duration = Duration::from_secs(3);
            const PROMPT: Duration = Duration::from_millis(1500);
            let log = RecorderIngestTestLog::new(if daemon {
                "tail-wakeups-daemon"
            } else {
                "tail-wakeups"
            })?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let test_daemon = if daemon {
                Some(TestDaemon::start(&base)?)
            } else {
                None
            };
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    .with_native_watch_sockets(test_daemon.as_ref().map(|d| d.socket.clone()))
                    .with_tail_fallback(Duration::from_secs(60));
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                    .context("Claude Code has a recorder watcher")?;
            first_pass(&stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(
                &transcript,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "FIRST"),
            )
            .context("write our transcript")?;
            let first = next_message(&mut events, Duration::from_secs(8)).await;
            // The main transcript is marked followed, the nudge of the first
            // write is taken, discovery's confirmation walk runs, and the
            // session goes idle.
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;
            let tail_before = stats.tail_wakeups();
            let ticks_before = stats.forwarder_wakeups();
            #[cfg(target_os = "linux")]
            let reads_before = read_syscalls();
            tokio::time::sleep(IDLE).await;
            let tail = stats.tail_wakeups() - tail_before;
            let ticks = stats.forwarder_wakeups() - ticks_before;
            #[cfg(target_os = "linux")]
            let reads = read_syscalls().zip(reads_before).map(|(after, before)| after - before);
            #[cfg(not(target_os = "linux"))]
            let reads: Option<u64> = None;
            let appended_at = std::time::Instant::now();
            append(
                &transcript,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "SECOND"),
            )?;
            let second = next_message(&mut events, Duration::from_secs(8)).await;
            let second_after = appended_at.elapsed();
            log.append(format!(
                "first={first:?} idle: tail_wakeups={tail} forwarder_wakeups={ticks} \
                 read_syscalls={reads:?} second={second:?} after {second_after:?} \
                 daemon_watch={}",
                stats.daemon_watch()
            ))?;
            stop.store(true, Ordering::Relaxed);
            if let Some(test_daemon) = &test_daemon {
                test_daemon.stop();
            }
            anyhow::ensure!(
                first.as_deref() == Some("FIRST"),
                "our session was not followed: {first:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                !daemon || stats.daemon_watch(),
                "the daemon did not watch for the recording; {}",
                log.failure_hint()
            );
            // A 50 ms poll wakes 60 times in 3 s and reads the file each
            // time; a 20 Hz tick, 60 times.
            anyhow::ensure!(
                tail <= 2 && ticks <= 2 && reads.is_none_or(|reads| reads < 20),
                "an idle followed session cost {tail} watcher wakeups, {ticks} forwarder \
                 wakeups and {reads:?} reads in {IDLE:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                second.as_deref() == Some("SECOND") && second_after < PROMPT,
                "a line appended to the idle session was not forwarded promptly: {second:?} \
                 after {second_after:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_idle_followed_session_costs_no_wakeups_with_its_own_watch() -> Result<()> {
            an_idle_followed_session_costs_no_wakeups(false).await
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_idle_followed_session_costs_no_wakeups_through_the_daemon() -> Result<()> {
            an_idle_followed_session_costs_no_wakeups(true).await
        }

        /// IDLE4(a), the shared SQLite stores (`specs/AHR-Event-Fusion.md` §
        /// "Tail wakeups", "Scope"): a recording following its session in
        /// OpenCode's shared store while the agent waits for input costs
        /// nothing on a clock either. The store's watcher waits for the
        /// nudge discovery's watch gives when the store changes (OpenCode
        /// writes in WAL mode, so the change is usually the `-wal` sidecar's),
        /// not on a 50 ms poll that re-runs the session's queries. A turn the
        /// agent writes afterwards is forwarded at once, woken by the nudge:
        /// the watcher's fallback here is longer than the test.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_idle_followed_opencode_store_costs_no_wakeups() -> Result<()> {
            const IDLE: Duration = Duration::from_secs(3);
            const PROMPT: Duration = Duration::from_millis(1500);
            let log = RecorderIngestTestLog::new("tail-wakeups-opencode-store")?;
            let fixture = OpenCodeSqliteFixture::new()?;
            // OpenCode writes its store in WAL mode; the pragma answers the
            // mode it set.
            let mode: String = fixture
                .conn
                .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                .context("switch the store to WAL")?;
            anyhow::ensure!(mode.eq_ignore_ascii_case("wal"), "journal mode {mode}");
            let before = chrono::Utc::now().timestamp_millis() - 60_000;
            fixture.session("ses_ours", None, None, before)?;
            fixture.turn("ses_ours", "msg_0", "HISTORY", before)?;
            let plan = fixture
                .plan(&["--session", "ses_ours"])?
                .with_agent_pid(Some(std::process::id()))
                .with_tail_fallback(Duration::from_secs(60));
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
                    .context("OpenCode has a recorder watcher")?;
            first_pass(&stats).await?;
            let now = chrono::Utc::now().timestamp_millis() + 1;
            fixture.turn("ses_ours", "msg_1", "FIRST", now)?;
            let first = next_message(&mut events, Duration::from_secs(8)).await;
            // The store is followed, the nudge of the first write is taken,
            // discovery's confirmation walk runs, and the session goes idle.
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;
            let tail_before = stats.tail_wakeups();
            let ticks_before = stats.forwarder_wakeups();
            let passes_before = stats.passes();
            #[cfg(target_os = "linux")]
            let reads_before = read_syscalls();
            tokio::time::sleep(IDLE).await;
            let tail = stats.tail_wakeups() - tail_before;
            let ticks = stats.forwarder_wakeups() - ticks_before;
            let passes = stats.passes() - passes_before;
            #[cfg(target_os = "linux")]
            let reads = read_syscalls().zip(reads_before).map(|(after, before)| after - before);
            #[cfg(not(target_os = "linux"))]
            let reads: Option<u64> = None;
            let written_at = std::time::Instant::now();
            fixture.turn("ses_ours", "msg_2", "SECOND", now + 1)?;
            let second = next_message(&mut events, Duration::from_secs(8)).await;
            let second_after = written_at.elapsed();
            log.append(format!(
                "first={first:?} idle: tail_wakeups={tail} forwarder_wakeups={ticks} \
                 discovery_passes={passes} \
                 read_syscalls={reads:?} second={second:?} after {second_after:?}"
            ))?;
            stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                first.as_deref() == Some("FIRST"),
                "our session in the store was not followed: {first:?}; {}",
                log.failure_hint()
            );
            // A 50 ms poll wakes 60 times in 3 s and runs the session's
            // queries each time.
            anyhow::ensure!(
                tail <= 2 && ticks <= 2 && passes <= 2 && reads.is_none_or(|reads| reads < 20),
                "an idle followed OpenCode store cost {tail} watcher wakeups, {ticks} forwarder \
                 wakeups, {passes} discovery passes and {reads:?} reads in {IDLE:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                second.as_deref() == Some("SECOND") && second_after < PROMPT,
                "a turn written to the idle store was not forwarded promptly: {second:?} after \
                 {second_after:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// `specs/AHR-Event-Fusion.md` § "Discovery wakeups", "a shared
        /// store's cursor": once a recording follows its session in a shared
        /// store, another session's writes to the store are no discovery
        /// pass. A pass reads the store's session rows; another session's
        /// messages leave them as they were. A new row (a sub-agent's
        /// session, another launch's) still wakes a pass at once.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn another_sessions_writes_to_a_followed_store_need_no_pass() -> Result<()> {
            const BUSY: Duration = Duration::from_secs(5);
            const WRITE_EVERY: Duration = Duration::from_millis(50);
            let log = RecorderIngestTestLog::new("store-cursor")?;
            let fixture = OpenCodeSqliteFixture::new()?;
            let mode: String = fixture
                .conn
                .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                .context("switch the store to WAL")?;
            anyhow::ensure!(mode.eq_ignore_ascii_case("wal"), "journal mode {mode}");
            let elsewhere = fixture.temp.path().join("elsewhere");
            std::fs::create_dir_all(&elsewhere)?;
            let before = chrono::Utc::now().timestamp_millis() - 60_000;
            fixture.session("ses_ours", None, None, before)?;
            fixture.session("ses_other", Some(&elsewhere), None, before)?;
            fixture.turn("ses_ours", "msg_0", "HISTORY", before)?;
            let plan = fixture
                .plan(&["--session", "ses_ours"])?
                .with_agent_pid(Some(std::process::id()))
                .with_tail_fallback(Duration::from_secs(60));
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::OpenCode, plan, stop.clone())
                    .context("OpenCode has a recorder watcher")?;
            first_pass(&stats).await?;
            let now = chrono::Utc::now().timestamp_millis() + 1;
            fixture.turn("ses_ours", "msg_1", "FIRST", now)?;
            let first = next_message(&mut events, Duration::from_secs(8)).await;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;

            // Another session of the store is busy: a message every 50 ms.
            let passes_before = stats.passes();
            let wakeups_before = stats.discovery_wakeups();
            let tail_before = stats.tail_wakeups();
            #[cfg(target_os = "linux")]
            let reads_before = read_syscalls();
            let cpu_before = process_cpu();
            let busy_started = std::time::Instant::now();
            let mut written = 0_u32;
            while busy_started.elapsed() < BUSY {
                fixture.turn(
                    "ses_other",
                    &format!("msg_other_{written}"),
                    "OTHER",
                    now + 1 + i64::from(written),
                )?;
                written += 1;
                tokio::time::sleep(WRITE_EVERY).await;
            }
            let passes = stats.passes() - passes_before;
            let wakeups = stats.discovery_wakeups() - wakeups_before;
            let tail = stats.tail_wakeups() - tail_before;
            let cpu = process_cpu().saturating_sub(cpu_before);
            #[cfg(target_os = "linux")]
            let reads = read_syscalls().zip(reads_before).map(|(after, before)| after - before);
            #[cfg(not(target_os = "linux"))]
            let reads: Option<u64> = None;

            // A new row: the store's sessions changed.
            let passes_before_row = stats.passes();
            let row_written = std::time::Instant::now();
            fixture.session("ses_child", None, Some("ses_ours"), now + 10_000)?;
            let row_pass = tokio::time::timeout(Duration::from_secs(3), async {
                while stats.passes() == passes_before_row {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .ok()
            .map(|()| row_written.elapsed());
            log.append(format!(
                "first={first:?} busy {written} writes in {BUSY:?}: discovery_passes={passes} \
                 discovery_wakeups={wakeups} tail_wakeups={tail} read_syscalls={reads:?} \
                 cpu={cpu:?}; new row passed after {row_pass:?}"
            ))?;
            stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                first.as_deref() == Some("FIRST"),
                "our session in the store was not followed: {first:?}; {}",
                log.failure_hint()
            );
            // Every write woke a pass at the 150 ms floor: 33 in 5 s.
            anyhow::ensure!(
                passes <= 2,
                "another session's {written} writes cost {passes} discovery passes in {BUSY:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                row_pass.is_some_and(|after| after < Duration::from_secs(1)),
                "a new session row woke no pass within 1 s: {row_pass:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// `specs/AHR-Event-Fusion.md` § "Discovery wakeups", "the index of
        /// native files": a pass woken by a change reads the changed path,
        /// not the roots. A home of 40 projects, whose full walk lists 41
        /// directories: the recording's own session, written and appended to
        /// in its own project directory, is found and followed, and the
        /// passes that change and the follow-up window run list a handful of
        /// directories, not a full walk each.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_pass_woken_by_a_change_reads_only_the_changed_path() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-index")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 40, 3, 2)?;
            let workspace = base.join("ws");
            // The project directory exists, and is watched, before the
            // session is written.
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let listed_before = started.stats.directories_read();
            let passes_before = started.stats.passes();
            std::fs::write(
                &transcript,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "FIRST"),
            )
            .context("write our transcript")?;
            let first = next_message(&mut started.events, Duration::from_secs(8)).await;
            append(
                &transcript,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "SECOND"),
            )?;
            let second = next_message(&mut started.events, Duration::from_secs(8)).await;
            // The follow-up window's passes run too.
            tokio::time::sleep(Duration::from_secs(6)).await;
            let listed = started.stats.directories_read() - listed_before;
            let passes = started.stats.passes() - passes_before;
            log.append(format!(
                "first={first:?} second={second:?} passes={passes} directories_listed={listed}"
            ))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                first.as_deref() == Some("FIRST") && second.as_deref() == Some("SECOND"),
                "our session was not followed: {first:?} {second:?}; {}",
                log.failure_hint()
            );
            // One full walk lists 41 directories.
            anyhow::ensure!(
                passes > 0 && listed < 41,
                "{passes} passes listed {listed} directories; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// `specs/AHR-Event-Fusion.md` § "Discovery wakeups" and "Tail
        /// wakeups": once the recording's session is found and followed,
        /// discovery runs no passes on a timer (the 5 s of 150 ms passes after
        /// a change are gone; the watch reports what follows) and, given the
        /// recording's stop notice, does not wake to look at the stop flag
        /// either. Stopping the recording still ends it at once.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_settled_discovery_waits_without_a_clock() -> Result<()> {
            const IDLE: Duration = Duration::from_secs(3);
            let log = RecorderIngestTestLog::new("discovery-settled")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let notice = Arc::new(tokio::sync::Notify::new());
            let plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    .with_stop_notice(Some(Arc::clone(&notice)));
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                    .context("Claude Code has a recorder watcher")?;
            first_pass(&stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(
                &transcript,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "FIRST"),
            )
            .context("write our transcript")?;
            let first = next_message(&mut events, Duration::from_secs(8)).await;
            // Past the confirmation walk after the new project directory.
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_millis(1500)).await;
            let passes_before = stats.passes();
            let wakeups_before = stats.discovery_wakeups();
            tokio::time::sleep(IDLE).await;
            let passes = stats.passes() - passes_before;
            let wakeups = stats.discovery_wakeups() - wakeups_before;
            let stopped_at = std::time::Instant::now();
            stop.store(true, Ordering::Relaxed);
            notice.notify_waiters();
            let closed = tokio::time::timeout(Duration::from_secs(8), async {
                while events.recv().await.is_some() {}
            })
            .await
            .is_ok();
            let ended_after = stopped_at.elapsed();
            log.append(format!(
                "first={first:?} idle: passes={passes} discovery_wakeups={wakeups} \
                 closed={closed} after {ended_after:?}"
            ))?;
            anyhow::ensure!(
                first.as_deref() == Some("FIRST"),
                "our session was not followed: {first:?}; {}",
                log.failure_hint()
            );
            // Passes at 150 ms, or a look at the flag every 150 ms, are 20
            // in 3 s.
            anyhow::ensure!(
                passes <= 1 && wakeups <= 2,
                "a settled discovery ran {passes} passes and woke {wakeups} times in {IDLE:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                closed && ended_after < Duration::from_secs(2),
                "the stopped recording took {ended_after:?} to end (closed: {closed}); {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A recording stops while its session idles: the forwarder, which
        /// no longer ticks, learns it from discovery, and the line the agent
        /// wrote last, which no nudge announced in time, is still read
        /// (the drain nudges the watcher on every tick).
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_stopped_recording_drains_an_idle_session_promptly() -> Result<()> {
            let log = RecorderIngestTestLog::new("tail-wakeups-stop")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 1, 1, 1)?;
            let workspace = base.join("ws");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    .with_tail_fallback(Duration::from_secs(60));
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                    .context("Claude Code has a recorder watcher")?;
            first_pass(&stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            std::fs::write(
                &transcript,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "FIRST"),
            )
            .context("write our transcript")?;
            let first = next_message(&mut events, Duration::from_secs(8)).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            append(
                &transcript,
                &claude_user_message_with_lineage(&workspace, &session_id, false, None, "LAST"),
            )?;
            let stopped_at = std::time::Instant::now();
            stop.store(true, Ordering::Relaxed);
            let mut last = None;
            let closed = tokio::time::timeout(Duration::from_secs(8), async {
                while let Some(event) = events.recv().await {
                    if let SessionEntryType::UserMessage { content } = event.entry_type {
                        last = Some(content);
                    }
                }
            })
            .await
            .is_ok();
            let ended_after = stopped_at.elapsed();
            log.append(format!(
                "first={first:?} last={last:?} closed={closed} after {ended_after:?}"
            ))?;
            anyhow::ensure!(
                first.as_deref() == Some("FIRST") && last.as_deref() == Some("LAST"),
                "the stopped recording did not forward the last line: {first:?} {last:?}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                closed && ended_after < Duration::from_secs(3),
                "the stopped recording took {ended_after:?} to end (closed: {closed}); {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// When the roots cannot be watched (no watcher, the watch limit
        /// exhausted), discovery falls back to its timer and still finds the
        /// transcript.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn discovery_falls_back_to_its_timer_when_roots_cannot_be_watched() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-fallback")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let mut started = start(
                &config,
                &workspace,
                Some("the inotify watch limit is exhausted (test)"),
            )?;
            first_pass(&started.stats).await?;
            let passes = started.stats.passes();
            // Passes 150, 450, 1050, 2250 and 4650 ms after the first, and
            // then every 5 s.
            tokio::time::sleep(Duration::from_secs(5)).await;
            let timer_passes = started.stats.passes() - passes;
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "POLLED"),
            )
            .context("write the transcript")?;
            // Quickly, although no pass is due for seconds.
            let written_at = std::time::Instant::now();
            let seen = next_message(&mut started.events, Duration::from_secs(3)).await;
            log.append(format!(
                "polling={} timer_passes={timer_passes} seen={seen:?} after {:?}",
                started.stats.polling(),
                written_at.elapsed()
            ))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                started.stats.polling() && timer_passes >= 3,
                "discovery did not fall back to its timer; {}",
                log.failure_hint()
            );
            // About 30 when they stay 150 ms apart.
            anyhow::ensure!(
                timer_passes <= 12,
                "{timer_passes} timer passes in 5 s: they do not grow apart; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                seen.as_deref() == Some("POLLED"),
                "the polling fallback did not find the transcript; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A short run's entry in the session map lives only while it runs.
        /// A companion recording follows no session the map does not name,
        /// so on its timer it must see an entry that comes and goes between
        /// two passes.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_companion_on_its_timer_sees_a_short_runs_registry_entry() -> Result<()> {
            let log = RecorderIngestTestLog::new("timer-short-run")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            let first = start(&config, &workspace, Some("no watcher (test)"))?;
            first_pass(&first.stats).await?;
            let mut companion = start(&config, &workspace, Some("no watcher (test)"))?;
            first_pass(&companion.stats).await?;
            // Until its passes are 5 s apart.
            tokio::time::sleep(Duration::from_secs(5)).await;
            let session_id = uuid::Uuid::new_v4().to_string();
            let entry = config.join("sessions").join(format!("{}.json", std::process::id()));
            let passes = companion.stats.passes();
            std::fs::write(
                &entry,
                serde_json::json!({ "pid": std::process::id(), "sessionId": session_id })
                    .to_string(),
            )
            .context("the run's registry entry")?;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            std::fs::remove_file(&entry).context("the run ends")?;
            let passes = companion.stats.passes() - passes;
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "SHORT"),
            )
            .context("write the transcript")?;
            let seen = next_message(&mut companion.events, Duration::from_secs(8)).await;
            first.stop.store(true, Ordering::Relaxed);
            companion.stop.store(true, Ordering::Relaxed);
            log.append(format!("passes={passes} seen={seen:?}"))?;
            anyhow::ensure!(
                seen.as_deref() == Some("SHORT"),
                "the companion did not follow its child's short run (passes while the entry \
                 lived: {passes}): {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// What a run writes just before it ends is recorded, its sub-agent
        /// too, although both are first seen by the passes after the stop.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_subagent_found_with_its_session_at_the_stop_is_followed() -> Result<()> {
            let log = RecorderIngestTestLog::new("subagent-at-the-stop")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let own = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            let subagents = own.with_extension("").join("subagents");
            std::fs::create_dir_all(&subagents).context("create our sub-agents")?;
            let line = |agent: Option<&str>, content: &str| {
                let sidechain = agent.is_some();
                claude_user_message_with_lineage(&workspace, &session_id, sidechain, agent, content)
            };
            std::fs::write(subagents.join("agent-a.jsonl"), line(Some("a"), "SUBAGENT"))?;
            std::fs::write(&own, line(None, "MAIN"))?;
            started.stop.store(true, Ordering::Relaxed);
            let mut seen = Vec::new();
            collect_messages(&mut started.events, Duration::from_secs(15), &mut seen).await;
            seen.sort();
            log.append(format!("seen={seen:?}"))?;
            anyhow::ensure!(
                seen == ["MAIN", "SUBAGENT"],
                "the last writes were not recorded: {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A daemon that accepts the connection and answers nothing does not
        /// hold up the end of the recording.
        #[cfg(unix)]
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_silent_daemon_does_not_delay_the_stop() -> Result<()> {
            let log = RecorderIngestTestLog::new("silent-daemon-stop")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let socket = base.join("silent.sock");
            let listener = tokio::net::UnixListener::bind(&socket).context("bind")?;
            let mut started = start_with_daemon(&config, &base.join("ws"), &socket)?;
            let (_silent, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .context("the recorder did not ask the daemon")??;
            started.stop.store(true, Ordering::Relaxed);
            let stopped_at = std::time::Instant::now();
            let ended = tokio::time::timeout(Duration::from_secs(10), async {
                while started.events.recv().await.is_some() {}
            })
            .await
            .is_ok();
            let took = stopped_at.elapsed();
            log.append(format!("ended={ended} took={took:?}"))?;
            // The daemon has 3 s to answer.
            anyhow::ensure!(
                ended && took < Duration::from_millis(2500),
                "the recording ended after {took:?} (ended: {ended}); {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A Claude Code home whose live-session registry this user may not
        /// read, until [`Self::repair`]: `inotify_add_watch(2)` refuses it
        /// with `EACCES`, so a recorder cannot watch what it needs and takes
        /// the timer fallback, for a real failure of the real watcher. (Root
        /// ignores the mode; the tests check that the fallback was taken.)
        #[cfg(target_os = "linux")]
        struct UnwatchableRegistry(PathBuf);

        #[cfg(target_os = "linux")]
        impl UnwatchableRegistry {
            fn of(config: &Path) -> Result<Self> {
                let registry = Self(config.join("sessions"));
                registry.set_mode(0o000)?;
                Ok(registry)
            }

            fn set_mode(&self, mode: u32) -> Result<()> {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode))
                    .with_context(|| format!("set the mode of {}", self.0.display()))
            }

            /// What made the watch fail is over.
            fn repair(&self) -> Result<()> {
                self.set_mode(0o755)
            }
        }

        #[cfg(target_os = "linux")]
        impl Drop for UnwatchableRegistry {
            fn drop(&mut self) {
                // So that the fixture can be removed.
                let _ = self.repair();
            }
        }

        /// Every user message forwarded within `within`, added to `seen`.
        async fn collect_messages(
            events: &mut mpsc::Receiver<SessionFileEvent>,
            within: Duration,
            seen: &mut Vec<String>,
        ) {
            let deadline = tokio::time::Instant::now() + within;
            while let Some(message) = next_message(
                events,
                deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await
            {
                seen.push(message);
            }
        }

        /// The operator's requirement of 2026-11-18 holds after a failure
        /// too (`specs/AHR-Event-Fusion.md` § "Discovery wakeups",
        /// "Fallback"): the timer is temporary. A recorder whose watch fails
        /// runs passes further and further apart while nothing changes, tries
        /// to watch again, and once it can runs passes on changes only. What
        /// is written before, during and after is forwarded exactly once.
        #[cfg(target_os = "linux")]
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn discovery_returns_to_watching_after_a_watcher_failure() -> Result<()> {
            const IDLE: Duration = Duration::from_secs(4);
            let log = RecorderIngestTestLog::new("discovery-returns-to-watching")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 3, 2, 2)?;
            let registry = UnwatchableRegistry::of(&config)?;
            let workspace = base.join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            anyhow::ensure!(
                started.stats.polling(),
                "the fixture did not make the watch fail (running as root?); {}",
                log.failure_hint()
            );
            // Idle on the timer. Every 150 ms it would be 26 passes.
            let passes = started.stats.passes();
            tokio::time::sleep(IDLE).await;
            let timer_passes = started.stats.passes() - passes;
            // Written while on the timer: only a timer pass can find it.
            let session_id = uuid::Uuid::new_v4().to_string();
            let transcript = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            let line = |content: &str| {
                claude_user_message_with_lineage(&workspace, &session_id, false, None, content)
            };
            std::fs::write(&transcript, line("ON_THE_TIMER")).context("write our transcript")?;
            let mut seen = Vec::new();
            seen.extend(next_message(&mut started.events, Duration::from_secs(10)).await);
            let found_on_the_timer = started.stats.polling();
            registry.repair()?;
            append(&transcript, &line("AS_IT_RETURNS"))?;
            let repaired_at = std::time::Instant::now();
            while started.stats.polling() && repaired_at.elapsed() < Duration::from_secs(40) {
                collect_messages(&mut started.events, Duration::from_millis(100), &mut seen).await;
            }
            let returned_after = repaired_at.elapsed();
            let returned = !started.stats.polling();
            // The walk that confirms the new watch runs a second after it.
            collect_messages(&mut started.events, Duration::from_secs(3), &mut seen).await;
            let passes = started.stats.passes();
            collect_messages(&mut started.events, IDLE, &mut seen).await;
            let idle_passes = started.stats.passes() - passes;
            append(&transcript, &line("AFTER"))?;
            collect_messages(&mut started.events, Duration::from_secs(4), &mut seen).await;
            started.stop.store(true, Ordering::Relaxed);
            log.append(format!(
                "timer_passes={timer_passes} in {IDLE:?} found_on_the_timer={found_on_the_timer} \
                 returned={returned} after {returned_after:?} idle_passes={idle_passes} \
                 in {IDLE:?} seen={seen:?}"
            ))?;
            anyhow::ensure!(
                returned,
                "discovery stayed on its timer after the watch could be made again; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                idle_passes == 0,
                "{idle_passes} passes in {IDLE:?} with nothing changed: not change-driven; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                (1..=10).contains(&timer_passes),
                "{timer_passes} timer passes in {IDLE:?} with nothing changed: the pause between \
                 them did not grow (or no pass ran at all); {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                found_on_the_timer && seen == ["ON_THE_TIMER", "AS_IT_RETURNS", "AFTER"],
                "each line must be forwarded once, in order: {seen:?} \
                 (the first on the timer: {found_on_the_timer}); {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A recorder on its timer asks the daemon again too, not only its
        /// own watcher (`specs/AHR-Event-Fusion.md` § "Discovery wakeups
        /// through the daemon", "Fallback").
        #[cfg(target_os = "linux")]
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_recorder_on_its_timer_subscribes_to_a_daemon_that_can_watch() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-timer-to-daemon")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let registry = UnwatchableRegistry::of(&config)?;
            let workspace = base.join("ws");
            // No daemon listens yet.
            let mut started =
                start_with_daemon(&config, &workspace, &base.join("task-manager.sock"))?;
            first_pass(&started.stats).await?;
            let fell_back = started.stats.polling();
            let daemon = TestDaemon::start(&base)?;
            registry.repair()?;
            let asked_at = std::time::Instant::now();
            while !started.stats.daemon_watch() && asked_at.elapsed() < Duration::from_secs(20) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let (daemon_watch, polling) = (started.stats.daemon_watch(), started.stats.polling());
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "NUDGED"),
            )
            .context("write our transcript")?;
            let seen = next_message(&mut started.events, Duration::from_secs(8)).await;
            started.stop.store(true, Ordering::Relaxed);
            daemon.stop();
            log.append(format!(
                "fell_back={fell_back} daemon_watch={daemon_watch} polling={polling} \
                 after {:?} seen={seen:?}",
                asked_at.elapsed()
            ))?;
            anyhow::ensure!(
                fell_back,
                "the fixture did not make the watch fail (running as root?); {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                daemon_watch && !polling && seen.as_deref() == Some("NUDGED"),
                "the recorder did not leave its timer for the daemon: daemon_watch={daemon_watch} \
                 polling={polling} seen={seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// The runner of a supervised launch is handed the socket of its
        /// daemon's own process, which is gone with it; the successor serves
        /// the stable one. Discovery finds it there, as the control link does.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn discovery_finds_the_daemons_successor_on_its_stable_socket() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-stable-socket")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let successor = TestDaemon::start(&base)?;
            let sockets = [
                base.join("gone-with-its-daemon.sock"),
                successor.socket.clone(),
            ];
            let started = start_with_daemons(&config, &base.join("ws"), &sockets)?;
            first_pass(&started.stats).await?;
            let daemon_watch = started.stats.daemon_watch();
            started.stop.store(true, Ordering::Relaxed);
            successor.stop();
            log.append(format!("daemon_watch={daemon_watch}"))?;
            anyhow::ensure!(
                daemon_watch,
                "the recorder did not subscribe at the second address; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A followed transcript that grows needs its reader, not a pass,
        /// which walks the roots whole: on the timer a working session's
        /// lines are forwarded at once, and its passes stay far apart.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn a_growing_transcript_wakes_its_reader_and_no_timer_pass() -> Result<()> {
            const LINES: usize = 40;
            let log = RecorderIngestTestLog::new("timer-growing-transcript")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            let workspace = base.join("ws");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let watcher_env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 config dir")?,
            )]);
            let plan =
                prepare_recorder_session_watcher(&AgentType::ClaudeCode, &watcher_env, &workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    // Only a nudge wakes the reader within this test.
                    .with_tail_fallback(Duration::from_secs(120))
                    .with_discovery_polling("no watcher (test)");
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
                    .context("Claude Code has a recorder watcher")?;
            first_pass(&stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let own = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            let line = |content: &str| {
                claude_user_message_with_lineage(&workspace, &session_id, false, None, content)
            };
            // Named by the registry, so that no lookup of it asks for passes.
            std::fs::write(
                config.join("sessions").join(format!("{}.json", std::process::id())),
                serde_json::json!({ "pid": std::process::id(), "sessionId": session_id })
                    .to_string(),
            )
            .context("the session's registry entry")?;
            std::fs::write(&own, line("FIRST")).context("write our transcript")?;
            let first = next_message(&mut events, Duration::from_secs(10)).await;
            // Until the passes are 5 s apart.
            tokio::time::sleep(Duration::from_secs(8)).await;
            let passes = stats.passes();
            let window = std::time::Instant::now();
            let mut latest = Duration::ZERO;
            let mut forwarded = 0;
            for index in 0..LINES {
                let written_at = std::time::Instant::now();
                append(&own, &line(&format!("LINE-{index}")))?;
                let expected = format!("LINE-{index}");
                if next_message(&mut events, Duration::from_secs(3)).await == Some(expected) {
                    forwarded += 1;
                }
                latest = latest.max(written_at.elapsed());
                if forwarded <= index {
                    break;
                }
            }
            let passes = stats.passes() - passes;
            let window = window.elapsed();
            stop.store(true, Ordering::Relaxed);
            log.append(format!(
                "first={first:?} forwarded={forwarded} passes={passes} in {window:?} \
                 latest={latest:?}"
            ))?;
            anyhow::ensure!(
                first.as_deref() == Some("FIRST") && forwarded == LINES,
                "{forwarded} of {LINES} lines forwarded within 3 s each; {}",
                log.failure_hint()
            );
            // One each 5 s, and attempts to watch again; about one for each
            // line when growth starts them.
            anyhow::ensure!(
                passes <= window.as_secs() / 4 + 3,
                "{passes} passes over the roots in {window:?} for {LINES} lines of a followed \
                 transcript; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// A second Codex recording of one folder sees a short run's session
        /// map only in a pass, so it passes every 150 ms, but not for as long
        /// as its agent stays idle: each pass walks the whole store.
        #[cfg(target_os = "linux")]
        #[tokio::test(start_paused = true)]
        #[serial_test::parallel(env)]
        async fn an_idle_codex_companions_timer_passes_grow_apart() -> Result<()> {
            let log = RecorderIngestTestLog::new("timer-codex-companion")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let codex_home = temp.path().join(".codex");
            let workspace = temp.path().join("workspace");
            for dir in [&codex_home.join("sessions"), &workspace] {
                std::fs::create_dir_all(dir).context("create the fixture")?;
            }
            let codex_env = env(&[
                ("CODEX_HOME", codex_home.to_str().context("UTF-8 home")?),
                ("HOME", temp.path().to_str().context("UTF-8 home")?),
            ]);
            // The first recording holds the folder; the second joins it.
            let _first =
                prepare_recorder_session_watcher(&AgentType::Codex, &codex_env, &workspace)?;
            let companion =
                prepare_recorder_session_watcher(&AgentType::Codex, &codex_env, &workspace)?
                    .with_agent_pid(Some(std::process::id()))
                    .with_discovery_polling("no watcher (test)");
            let stats = companion.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let _events = spawn_recorder_session_watcher(AgentType::Codex, companion, stop.clone())
                .context("Codex has a recorder watcher")?;
            // On the test's clock, which runs only while nothing else does.
            tokio::time::sleep(Duration::from_secs(30)).await;
            let prompt = stats.passes();
            tokio::time::sleep(Duration::from_secs(60)).await;
            let settled = stats.passes();
            tokio::time::sleep(Duration::from_secs(60)).await;
            let later = stats.passes() - settled;
            stop.store(true, Ordering::Relaxed);
            log.append(format!("in 30 s: {prompt}; in a later minute: {later}"))?;
            anyhow::ensure!(
                prompt >= 100,
                "{prompt} passes in the first 30 s: a short run would be missed; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                (30..=75).contains(&later),
                "{later} passes in a minute of an idle recording; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// The cost of a pass on the timer does not grow with other
        /// sessions' sub-agents (`specs/AHR-Event-Fusion.md` § "Discovery
        /// wakeups", "Waiting sub-agents"): a sub-agent whose session is not
        /// followed is neither held open nor read again while its size and
        /// time are unchanged. It is not rejected either: once its session
        /// is followed, so is it.
        #[cfg(target_os = "linux")]
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn timer_passes_do_not_reread_other_sessions_subagents() -> Result<()> {
            const OTHERS: usize = 400;
            const WINDOW: Duration = Duration::from_secs(8);
            let log = RecorderIngestTestLog::new("timer-other-subagents")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let base = std::fs::canonicalize(temp.path()).context("canonical fixture")?;
            let config = claude_home(&base, 2, 2, 2)?;
            // The timer for the whole test.
            let _registry = UnwatchableRegistry::of(&config)?;
            let workspace = base.join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let subagent = |session: &str, agent: &str, content: &str| {
                claude_user_message_with_lineage(&workspace, session, true, Some(agent), content)
            };
            for index in 0..OTHERS {
                let session = uuid::Uuid::new_v4().to_string();
                let dir = config.join("projects/project-0").join(&session).join("subagents");
                std::fs::create_dir_all(&dir).context("create another session's sub-agents")?;
                std::fs::write(
                    dir.join(format!("agent-{index}.jsonl")),
                    subagent(&session, &index.to_string(), "ANOTHERS"),
                )
                .context("write another session's sub-agent")?;
            }
            // Our sub-agent, whose session's own transcript is not there yet.
            let session_id = uuid::Uuid::new_v4().to_string();
            let own = own_file(&config, &workspace, &format!("{session_id}.jsonl"))?;
            let own_subagents = own.with_extension("").join("subagents");
            std::fs::create_dir_all(&own_subagents).context("create our sub-agents")?;
            let own_subagent = own_subagents.join("agent-ours.jsonl");
            std::fs::write(&own_subagent, subagent(&session_id, "ours", "OUR_SUBAGENT"))
                .context("write our sub-agent")?;
            // Every one is found and proven: by the first pass that starts
            // after they were written, over when the one after it starts.
            let written_at = started.stats.passes();
            tokio::time::timeout(Duration::from_secs(60), async {
                while started.stats.passes() < written_at + 3 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context("the timer's passes ended")?;
            let passes = started.stats.passes();
            let reads = read_syscalls().context("the read counter")?;
            let mut most_open = 0;
            let window = std::time::Instant::now();
            while window.elapsed() < WINDOW {
                most_open = most_open.max(open_descriptors_below(&config)?.len());
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            let reads = read_syscalls().context("the read counter")? - reads;
            let passes = started.stats.passes() - passes;
            let polling = started.stats.polling();
            // Its session is followed now, and it with it.
            std::fs::write(
                &own,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "MAIN"),
            )
            .context("write our transcript")?;
            let mut seen = Vec::new();
            while seen.len() < 2 {
                match next_message(&mut started.events, Duration::from_secs(12)).await {
                    Some(message) => seen.push(message),
                    None => break,
                }
            }
            // Each file has a reader of its own: which is first is not set.
            seen.sort();
            append(&own_subagent, &subagent(&session_id, "ours", "MORE"))?;
            collect_messages(&mut started.events, Duration::from_secs(4), &mut seen).await;
            started.stop.store(true, Ordering::Relaxed);
            log.append(format!(
                "others={OTHERS} polling={polling} passes={passes} reads={reads} \
                 most_open={most_open} in {WINDOW:?} seen={seen:?}"
            ))?;
            anyhow::ensure!(
                polling && passes >= 1,
                "no timer pass was measured (polling: {polling}, passes: {passes}); {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                most_open < 10,
                "{most_open} transcripts held open for {OTHERS} sub-agents of other sessions; {}",
                log.failure_hint()
            );
            // One pass that read each of them once is `OTHERS` reads.
            anyhow::ensure!(
                reads < OTHERS as u64 / 2,
                "{reads} reads in {passes} timer passes over {OTHERS} unchanged sub-agents of \
                 other sessions; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                seen == ["MAIN", "OUR_SUBAGENT", "MORE"],
                "our sub-agent was not followed once its session was: {seen:?}; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }

        /// Review finding: AntiGravity proves ownership through
        /// `<state>/history.jsonl`, outside the watched root. A history row
        /// written after the follow-up window must still be found promptly
        /// (the 150 ms timer found it on its next pass).
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_antigravity_history_row_written_late_wakes_idle_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-agy-late-history")?;
            let fixture = AgyRecorderFixture::new("late history probe")?;
            let plan = prepare_recorder_session_watcher(
                &AgentType::AntiGravity,
                &fixture.env()?,
                &fixture.workspace,
            )?;
            let stats = plan.discovery_stats();
            let stop = Arc::new(AtomicBool::new(false));
            let mut events =
                spawn_recorder_session_watcher(AgentType::AntiGravity, plan, Arc::clone(&stop))
                    .context("AntiGravity recorder watcher unavailable")?;
            first_pass(&stats).await?;
            let user = fixture.user_input_line(SystemTime::now())?;
            let history = fixture.state_dir().join("history.jsonl");
            let stash = fixture.gemini_dir.join("history.stash");
            std::fs::rename(&history, &stash).context("stash history")?;
            let step = agy_planner_line(1, "PROBE_STEP", false);
            std::fs::write(fixture.full(), format!("{user}\n{step}\n")).context("transcript")?;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_millis(1500)).await;
            let passes_before = stats.passes();
            std::fs::rename(&stash, &history).context("restore history")?;
            let found = tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = events.recv().await {
                    if format!("{event:?}").contains("PROBE_STEP") {
                        return true;
                    }
                }
                false
            })
            .await
            .unwrap_or(false);
            log.append(format!(
                "RESULT antigravity found={found} passes_before={passes_before} passes_after={}",
                stats.passes()
            ))?;
            stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                found,
                "AntiGravity transcript proven by a late history row was not found within 5 s; {}",
                log.failure_hint()
            );
            Ok(())
        }

        /// Review finding: once a session is pinned and its registration has
        /// not been found, every write to ANY registry entry (other Claude
        /// processes of the host) wakes a full pass.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn another_processs_registry_churn_does_not_wake_pinned_discovery() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-registry-churn")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 20, 10, 5)?;
            let workspace = temp.path().join("ws");
            let mut started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "MAIN"),
            )
            .context("write the main transcript")?;
            let main = next_message(&mut started.events, Duration::from_secs(5)).await;
            anyhow::ensure!(
                main.as_deref() == Some("MAIN"),
                "not pinned: {main:?}; {}",
                log.failure_hint()
            );
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(2)).await;
            let idle_before = started.stats.passes();
            tokio::time::sleep(Duration::from_secs(3)).await;
            let idle = started.stats.passes() - idle_before;
            let before = (started.stats.passes(), started.stats.directories_read());
            let foreign = config.join("sessions/4000000.json");
            for index in 0..10 {
                std::fs::write(
                    &foreign,
                    serde_json::json!({
                        "pid": std::process::id(),
                        "sessionId": uuid::Uuid::new_v4().to_string(),
                        "status": format!("busy-{index}"),
                    })
                    .to_string(),
                )
                .context("rewrite a foreign registry entry")?;
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let passes = started.stats.passes() - before.0;
            let directories = started.stats.directories_read() - before.1;
            log.append(format!(
                "RESULT registry churn: idle_passes_3s={idle} passes={passes} directories_read={directories}"
            ))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                passes <= 1,
                "10 rewrites of another process's registry entry woke {passes} full passes \
                 ({directories} directory listings); {}",
                log.failure_hint()
            );
            Ok(())
        }

        /// Review finding: two recordings on one tuple (first + companion) and
        /// one unmapped session of the workspace: neither may follow it, the
        /// candidate is "unsettled" forever, and both rescan once a second
        /// for the rest of the recording while idle.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn an_unmapped_session_does_not_keep_idle_recordings_rescanning() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-unmapped-idle")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 20, 10, 5)?;
            let workspace = temp.path().join("ws");
            let first = start(&config, &workspace, None)?;
            first_pass(&first.stats).await?;
            let second = start(&config, &workspace, None)?;
            first_pass(&second.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "UNMAPPED"),
            )
            .context("write an unmapped transcript")?;
            // Past the decaying rechecks of the unsettled candidate at 1, 3
            // and 7 s after the change; the next is 8 s later.
            tokio::time::sleep(Duration::from_millis(7500)).await;
            let before = [
                (first.stats.passes(), first.stats.directories_read()),
                (second.stats.passes(), second.stats.directories_read()),
            ];
            tokio::time::sleep(Duration::from_secs(5)).await;
            let after = [
                (
                    first.stats.passes() - before[0].0,
                    first.stats.directories_read() - before[0].1,
                ),
                (
                    second.stats.passes() - before[1].0,
                    second.stats.directories_read() - before[1].1,
                ),
            ];
            log.append(format!(
                "RESULT unmapped idle 5s (passes, directories_read): {after:?}"
            ))?;
            first.stop.store(true, Ordering::Relaxed);
            second.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                after.iter().all(|(passes, _)| *passes <= 1),
                "idle recordings kept rescanning: {after:?}; {}",
                log.failure_hint()
            );
            Ok(())
        }

        /// Review finding: a single recording; a launch-valid session of its
        /// workspace that the registry names for another live process (pid 1)
        /// is "another's". It stays in `pending_sources`, so discovery passes
        /// every 150 ms for the rest of the recording.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn anothers_session_does_not_keep_idle_discovery_polling() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-anothers-idle")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 20, 10, 5)?;
            let workspace = temp.path().join("ws");
            let started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                config.join("sessions/1.json"),
                serde_json::json!({ "pid": 1, "sessionId": session_id }).to_string(),
            )
            .context("register the session for another process")?;
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "ANOTHER"),
            )
            .context("write another process's transcript")?;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(2)).await;
            let before = (started.stats.passes(), started.stats.directories_read());
            tokio::time::sleep(Duration::from_secs(5)).await;
            let after = (
                started.stats.passes() - before.0,
                started.stats.directories_read() - before.1,
            );
            log.append(format!(
                "RESULT another idle 5s (passes, directories_read): {after:?}"
            ))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                after.0 <= 1,
                "idle recording kept rescanning: {after:?}; {}",
                log.failure_hint()
            );
            Ok(())
        }

        /// Review finding: while an unmapped session neither recording may
        /// take waits to be named, rewrites of another process's registry
        /// entry (its status, constantly) wake no pass: only an entry of the
        /// recorded agent's own process tree can make it this recording's.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn registry_churn_does_not_wake_recordings_waiting_on_an_unmapped_session()
        -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-unmapped-churn")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 20, 10, 5)?;
            let workspace = temp.path().join("ws");
            let first = start(&config, &workspace, None)?;
            first_pass(&first.stats).await?;
            let second = start(&config, &workspace, None)?;
            first_pass(&second.stats).await?;
            let session_id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                own_file(&config, &workspace, &format!("{session_id}.jsonl"))?,
                claude_user_message_with_lineage(&workspace, &session_id, false, None, "UNMAPPED"),
            )
            .context("write an unmapped transcript")?;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(2)).await;
            let before = (first.stats.passes(), first.stats.directories_read());
            let foreign = config.join("sessions/4000000.json");
            for index in 0..20 {
                std::fs::write(
                    &foreign,
                    serde_json::json!({
                        "pid": std::process::id(),
                        "sessionId": "11111111-2222-4333-8444-555555555555",
                        "status": format!("busy-{index}"),
                    })
                    .to_string(),
                )
                .context("rewrite a foreign registry entry")?;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let after = (
                first.stats.passes() - before.0,
                first.stats.directories_read() - before.1,
            );
            log.append(format!(
                "unmapped+churn 5s (passes, directories_read): {after:?}"
            ))?;
            first.stop.store(true, Ordering::Relaxed);
            second.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                after.0 <= 2,
                "registry churn woke {after:?}; {}",
                log.failure_hint()
            );
            Ok(())
        }

        /// A change of a file that is no session's (another session's tool
        /// output) wakes nothing, and does not start the follow-up passes,
        /// even while an unproven transcript (created empty, never written)
        /// lies under the root.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn other_files_do_not_wake_discovery_beside_an_unproven_transcript() -> Result<()> {
            let log = RecorderIngestTestLog::new("discovery-other-files")?;
            let temp = tempfile::TempDir::new().context("create the fixture")?;
            let config = claude_home(temp.path(), 2, 2, 2)?;
            let workspace = temp.path().join("ws");
            let started = start(&config, &workspace, None)?;
            first_pass(&started.stats).await?;
            std::fs::write(own_file(&config, &workspace, "empty-forever.jsonl")?, "")
                .context("create an empty transcript")?;
            let tool_results = own_project(&config, &workspace).join("other-session/tool-results");
            std::fs::create_dir_all(&tool_results).context("create a tool-results directory")?;
            tokio::time::sleep(DISCOVERY_CONFIRM_WALK_DELAY + Duration::from_secs(1)).await;
            let passes = started.stats.passes();
            for index in 0..10 {
                std::fs::write(tool_results.join(format!("result-{index}.txt")), "output")
                    .context("write another session's tool output")?;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let woken = started.stats.passes() - passes;
            log.append(format!("passes_during_other_files={woken}"))?;
            started.stop.store(true, Ordering::Relaxed);
            anyhow::ensure!(
                woken == 0,
                "files that are no session's woke discovery {woken} times; {}",
                log.failure_hint()
            );
            log.append("result=ok")?;
            Ok(())
        }
    }

    // --- Rule 4, the fork exception (operator, 2026-11-18) ---
    //
    // A Claude Code fork launched with `--resume S --fork-session
    // --session-id F` writes a new transcript `F.jsonl` that opens with S's
    // copied history, stamped before the launch, then the fork's own records.
    // These tests write that transcript on the real file system, in a
    // temporary Claude Code home, and run the real discovery loop and Claude
    // Code watcher: nothing is mocked.

    /// The session a fork copies (S) and the fork's own id (F).
    const FORK_ORIGIN: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    const FORK_ID: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

    /// One Claude Code user record of `session_id` in `cwd`, stamped `at`.
    fn claude_record_at(cwd: &Path, session_id: &str, content: &str, at: SystemTime) -> String {
        serde_json::json!({
            "parentUuid": null,
            "isSidechain": false,
            "userType": "external",
            "cwd": cwd,
            "sessionId": session_id,
            "version": "test",
            "type": "user",
            "message": { "role": "user", "content": content },
            "uuid": uuid::Uuid::new_v4().to_string(),
            "timestamp": chrono::DateTime::<chrono::Utc>::from(at)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        })
        .to_string()
            + "\n"
    }

    /// A Claude Code home with one project directory, its workspace, and S's
    /// own transcript, written before any launch (so every launch's baseline
    /// holds it).
    struct ForkFixture {
        _temp: tempfile::TempDir,
        workspace: PathBuf,
        project: PathBuf,
        env: Vec<(String, String)>,
    }

    impl ForkFixture {
        fn new() -> Result<Self> {
            let temp = tempfile::TempDir::new().context("create the fork fixture")?;
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace).context("create the workspace")?;
            let config = temp.path().join("claude-config");
            let project = config.join("projects").join("-workspace");
            std::fs::create_dir_all(&project).context("create the project directory")?;
            let env = env(&[(
                "CLAUDE_CONFIG_DIR",
                config.to_str().context("UTF-8 Claude config path")?,
            )]);
            let old = SystemTime::now() - Duration::from_secs(3600);
            std::fs::write(
                project.join(format!("{FORK_ORIGIN}.jsonl")),
                claude_record_at(&workspace, FORK_ORIGIN, "HISTORY_FEED_ITEM", old),
            )
            .context("write S's transcript")?;
            Ok(Self {
                _temp: temp,
                workspace,
                project,
                env,
            })
        }

        fn fork() -> LaunchFork {
            LaunchFork {
                session_id: FORK_ID.to_string(),
                origin_session_id: Some(FORK_ORIGIN.to_string()),
            }
        }

        /// `F.jsonl`, the fork's transcript.
        fn transcript(&self) -> PathBuf {
            self.project.join(format!("{FORK_ID}.jsonl"))
        }

        /// The fork's transcript as Claude Code starts it: S's copied history
        /// (declaring S, stamped an hour ago), then the fork's own first
        /// record (declaring F, stamped now), all declaring `cwd`.
        fn fork_lines(cwd: &Path) -> String {
            let old = SystemTime::now() - Duration::from_secs(3600);
            claude_record_at(cwd, FORK_ORIGIN, "HISTORY_FEED_ITEM", old)
                + &claude_record_at(
                    cwd,
                    FORK_ORIGIN,
                    "HISTORY_FED_REPLY",
                    old + Duration::from_secs(1),
                )
                + &claude_record_at(cwd, FORK_ID, "OWN_FORK_QUESTION", SystemTime::now())
        }

        fn prepare(&self, fork: Option<LaunchFork>) -> io::Result<NativeSessionWatchPlan> {
            Ok(prepare_recorder_session_watcher(
                &AgentType::ClaudeCode,
                &self.env,
                &self.workspace,
            )?
            .forking_launch(fork))
        }
    }

    /// The raw lines of what the watcher forwards until one contains `wanted`
    /// or `limit` passes.
    async fn forwarded_raw_until(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        wanted: &str,
        limit: Duration,
    ) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + limit;
        let mut forwarded = Vec::new();
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
                Ok(Some(event)) => {
                    let raw = event.raw_json.unwrap_or_default();
                    let done = raw.contains(wanted);
                    forwarded.push(raw);
                    if done {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
        forwarded
    }

    /// What the watcher forwards in `window`, waiting for nothing in
    /// particular.
    async fn forwarded_raw_within(
        events: &mut mpsc::Receiver<SessionFileEvent>,
        window: Duration,
    ) -> Vec<String> {
        forwarded_raw_until(events, "\u{0}nothing is this", window).await
    }

    /// (a) With F named, discovery accepts the new `F.jsonl` although its
    /// first records are S's, stamped before the launch, and forwards only
    /// the fork's own records: the one it opened with and one appended later,
    /// never the copied history. On a file system that records no birth
    /// time, the transcript is not accepted at all (fail closed).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_fork_transcript_is_followed_from_its_own_records() -> Result<()> {
        let log = RecorderIngestTestLog::new("a-named-fork-transcript-is-followed")?;
        let fixture = ForkFixture::new()?;
        let plan = fixture.prepare(Some(ForkFixture::fork()))?;
        anyhow::ensure!(plan.forked_session() == Some(&ForkFixture::fork()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;

        std::fs::write(
            fixture.transcript(),
            ForkFixture::fork_lines(&fixture.workspace),
        )
        .context("write the fork's transcript")?;
        let birth = std::fs::metadata(fixture.transcript())?.created();
        log.append(format!("transcript birth time: {birth:?}"))?;
        if birth.is_err() {
            let forwarded = forwarded_raw_within(&mut events, Duration::from_secs(2)).await;
            log.append(format!("no birth time; forwarded={forwarded:?}"))?;
            anyhow::ensure!(
                forwarded.is_empty(),
                "a fork transcript with no birth time must not be accepted: {forwarded:?}; {}",
                log.failure_hint()
            );
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }

        let mut forwarded =
            forwarded_raw_until(&mut events, "OWN_FORK_QUESTION", Duration::from_secs(5)).await;
        {
            use std::io::Write as _;
            let mut transcript = std::fs::OpenOptions::new()
                .append(true)
                .open(fixture.transcript())
                .context("open the fork's transcript for append")?;
            transcript
                .write_all(
                    claude_record_at(
                        &fixture.workspace,
                        FORK_ID,
                        "OWN_FORK_FOLLOW_UP",
                        SystemTime::now(),
                    )
                    .as_bytes(),
                )
                .context("append the fork's next record")?;
            transcript.sync_all().context("sync the fork's transcript")?;
        }
        forwarded.extend(
            forwarded_raw_until(&mut events, "OWN_FORK_FOLLOW_UP", Duration::from_secs(5)).await,
        );
        log.append(format!("forwarded={forwarded:?}"))?;
        for own in ["OWN_FORK_QUESTION", "OWN_FORK_FOLLOW_UP"] {
            anyhow::ensure!(
                forwarded.iter().any(|raw| raw.contains(own)),
                "the fork's own record {own} was not forwarded: {forwarded:?}; {}",
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            !forwarded.iter().any(|raw| raw.contains("HISTORY_")),
            "the copied history was forwarded: {forwarded:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// (b) Without F named, the same transcript stays rejected, as before
    /// the fork exception: its first record predates the launch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unnamed_fork_transcript_stays_rejected() -> Result<()> {
        let log = RecorderIngestTestLog::new("an-unnamed-fork-transcript-stays-rejected")?;
        let fixture = ForkFixture::new()?;
        let plan = fixture.prepare(None)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        std::fs::write(
            fixture.transcript(),
            ForkFixture::fork_lines(&fixture.workspace),
        )
        .context("write the fork's transcript")?;
        let forwarded = forwarded_raw_within(&mut events, Duration::from_secs(2)).await;
        log.append(format!("forwarded={forwarded:?}"))?;
        anyhow::ensure!(
            forwarded.is_empty(),
            "a fork's transcript no launch named was followed: {forwarded:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// (c) F named, but `F.jsonl` existed before the launch (the pre-spawn
    /// baseline holds it): it is rejected, and what is appended to it after
    /// the launch is not forwarded either.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_fork_transcript_from_before_the_launch_is_rejected() -> Result<()> {
        let log = RecorderIngestTestLog::new("a-named-fork-transcript-from-before-the-launch")?;
        let fixture = ForkFixture::new()?;
        std::fs::write(
            fixture.transcript(),
            ForkFixture::fork_lines(&fixture.workspace),
        )
        .context("write the fork's transcript before the launch")?;
        let plan = fixture.prepare(Some(ForkFixture::fork()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        {
            use std::io::Write as _;
            let mut transcript = std::fs::OpenOptions::new()
                .append(true)
                .open(fixture.transcript())
                .context("open the fork's transcript for append")?;
            transcript
                .write_all(
                    claude_record_at(
                        &fixture.workspace,
                        FORK_ID,
                        "OWN_AFTER_LAUNCH",
                        SystemTime::now(),
                    )
                    .as_bytes(),
                )
                .context("append to the fork's transcript")?;
        }
        let forwarded = forwarded_raw_within(&mut events, Duration::from_secs(2)).await;
        log.append(format!("forwarded={forwarded:?}"))?;
        anyhow::ensure!(
            forwarded.is_empty(),
            "a pre-launch fork transcript was followed: {forwarded:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// (d) F named, but the transcript declares another workspace: it is
    /// rejected, its name and birth time notwithstanding.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_fork_transcript_of_another_workspace_is_rejected() -> Result<()> {
        let log = RecorderIngestTestLog::new("a-named-fork-transcript-of-another-workspace")?;
        let fixture = ForkFixture::new()?;
        let elsewhere = fixture.workspace.with_file_name("another-workspace");
        std::fs::create_dir_all(&elsewhere).context("create the other workspace")?;
        let plan = fixture.prepare(Some(ForkFixture::fork()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, stop.clone())
            .context("Claude recorder watcher unavailable")?;
        std::fs::write(fixture.transcript(), ForkFixture::fork_lines(&elsewhere))
            .context("write the fork's transcript")?;
        let forwarded = forwarded_raw_within(&mut events, Duration::from_secs(2)).await;
        log.append(format!("forwarded={forwarded:?}"))?;
        anyhow::ensure!(
            forwarded.is_empty(),
            "a fork transcript of another workspace was followed: {forwarded:?}; {}",
            log.failure_hint()
        );
        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// The fork's proof, rule by rule, on the real file system: only the
    /// main transcript named F is considered at all; it is proved as F's
    /// when it declares F or S and the workspace, and refused, with the rule,
    /// when it declares neither or another workspace. A launch time after
    /// the file's birth (beyond the tolerance) refuses it too.
    #[test]
    #[serial_test::parallel(env)]
    fn the_fork_proof_takes_only_the_named_main_transcript() -> Result<()> {
        let fixture = ForkFixture::new()?;
        let launch = SystemTime::now();
        let fork = ForkFixture::fork();
        let proof = |path: &Path, started: SystemTime| {
            forked_native_session_source_proof(
                path,
                &AgentType::ClaudeCode,
                &fixture.workspace,
                started,
                &fork,
            )
        };

        std::fs::write(
            fixture.transcript(),
            ForkFixture::fork_lines(&fixture.workspace),
        )?;
        if std::fs::metadata(fixture.transcript())?.created().is_err() {
            anyhow::ensure!(
                matches!(
                    proof(&fixture.transcript(), launch),
                    Some(Err(rule)) if rule.contains("birth time")
                ),
                "no birth time: refused, saying so"
            );
            return Ok(());
        }
        let accepted = proof(&fixture.transcript(), launch)
            .context("the fork's transcript is considered")?
            .map_err(|rule| anyhow::anyhow!("refused: {rule}"))?;
        anyhow::ensure!(accepted.session_id() == FORK_ID, "pinned as F");
        anyhow::ensure!(accepted.parent_session_id.is_none(), "a main transcript");
        anyhow::ensure!(
            accepted.still_matches(
                &fixture.transcript(),
                &AgentType::ClaudeCode,
                &fixture.workspace,
                launch,
            ),
            "it revalidates"
        );
        anyhow::ensure!(
            matches!(
                proof(&fixture.transcript(), launch + Duration::from_secs(60)),
                Some(Err(_))
            ),
            "born a minute before the launch: refused"
        );

        // Not F's main transcript: not considered.
        let other = fixture.project.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        std::fs::write(&other, ForkFixture::fork_lines(&fixture.workspace))?;
        anyhow::ensure!(proof(&other, launch).is_none(), "another session's file");
        let sub = fixture.project.join(FORK_ID).join("subagents");
        std::fs::create_dir_all(&sub)?;
        let sub = sub.join(format!("{FORK_ID}.jsonl"));
        std::fs::write(&sub, ForkFixture::fork_lines(&fixture.workspace))?;
        anyhow::ensure!(proof(&sub, launch).is_none(), "under subagents");

        // Named F, declaring neither F nor S, or another workspace: refused.
        let stranger = uuid::Uuid::new_v4().to_string();
        std::fs::remove_file(fixture.transcript())?;
        std::fs::write(
            fixture.transcript(),
            claude_record_at(&fixture.workspace, &stranger, "X", SystemTime::now()),
        )?;
        anyhow::ensure!(
            matches!(proof(&fixture.transcript(), launch), Some(Err(_))),
            "declares another session"
        );
        std::fs::remove_file(fixture.transcript())?;
        let elsewhere = fixture.workspace.with_file_name("elsewhere");
        std::fs::create_dir_all(&elsewhere)?;
        std::fs::write(fixture.transcript(), ForkFixture::fork_lines(&elsewhere))?;
        anyhow::ensure!(
            matches!(proof(&fixture.transcript(), launch), Some(Err(_))),
            "declares another workspace"
        );
        Ok(())
    }

    /// The forwarder's history rule: a record stamped before the launch is
    /// history wherever it arrives (even after an own record, as Claude
    /// Code's causal gate may release one), one stamped at or after it is the
    /// fork's own, and an unstamped record is history until an own record
    /// has been seen and the fork's own after.
    #[test]
    fn a_forks_history_is_told_by_each_records_own_time() {
        let launch = SystemTime::now();
        let skip = ForkHistorySkip::new(launch);
        let event = |raw: serde_json::Value| {
            let mut event = SessionFileEvent::new(
                "e".to_string(),
                SessionEntryType::UserMessage {
                    content: "x".to_string(),
                },
                0,
                AgentType::ClaudeCode,
            );
            event.raw_json = Some(raw.to_string());
            event
        };
        let stamped = |at: SystemTime| {
            event(serde_json::json!({
                "timestamp": chrono::DateTime::<chrono::Utc>::from(at)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            }))
        };
        let unstamped = event(serde_json::json!({ "type": "mode" }));
        let before = launch - Duration::from_millis(1);
        assert!(!skip.is_own(&stamped(before)), "stamped before: history");
        assert!(
            !skip.is_own(&unstamped),
            "unstamped, no own record yet: history"
        );
        let mut raw_less = stamped(launch);
        raw_less.raw_json = None;
        assert!(
            !skip.is_own(&raw_less),
            "no raw line, no own record yet: history"
        );
        assert!(skip.is_own(&stamped(launch)), "stamped at the launch: own");
        assert!(
            skip.is_own(&unstamped),
            "unstamped after an own record: own"
        );
        assert!(
            !skip.is_own(&stamped(launch - Duration::from_secs(3600))),
            "a copied record released late is still history"
        );
        assert!(skip.is_own(&stamped(launch + Duration::from_secs(1))));
    }

    /// A fork is read from Claude Code's own arguments: F with S, canonical;
    /// not for another agent, a fork that names no id, or an in-place
    /// resume.
    #[test]
    fn a_launch_names_the_fork_it_makes() {
        let words = |list: &[&str]| list.iter().map(|w| (*w).to_string()).collect::<Vec<_>>();
        let fork = words(&[
            "--resume",
            FORK_ORIGIN,
            "--fork-session",
            "--session-id",
            &FORK_ID.to_uppercase(),
        ]);
        assert_eq!(
            launch_fork(&AgentType::ClaudeCode, &fork),
            Some(ForkFixture::fork())
        );
        assert_eq!(launch_fork(&AgentType::Codex, &fork), None);
        assert_eq!(
            launch_fork(
                &AgentType::ClaudeCode,
                &words(&["--resume", FORK_ORIGIN, "--fork-session"])
            ),
            None
        );
        assert_eq!(
            launch_fork(&AgentType::ClaudeCode, &words(&["--resume", FORK_ORIGIN])),
            None
        );
        assert_eq!(
            launch_fork(
                &AgentType::ClaudeCode,
                &words(&["--continue", "--fork-session", "--session-id", FORK_ID])
            ),
            Some(LaunchFork {
                session_id: FORK_ID.to_string(),
                origin_session_id: None,
            }),
            "a continue names no origin"
        );
    }
}
