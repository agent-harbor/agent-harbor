// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-user daemon's native-watch hub (`specs/AHR-Event-Fusion.md`
//! § "Discovery wakeups through the daemon"; the operator decision of
//! 2026-11-25, `specs/Auto-Daemonization.md` AD-AREQ9).
//!
//! Every recorder of a host used to watch its native session roots itself,
//! so the platform's notification service delivered each change once per
//! recorder (on macOS through `fseventsd`). The hub holds one
//! [`DiscoveryWake`] for the whole host, watching the union of what its
//! subscribers ask for, and routes each reported change by path to the
//! subscribers whose own watch would have covered it: a subscriber receives
//! nothing for another session's writes.
//!
//! The hub only routes. What a change means for discovery (which candidates it
//! wakes, which rejections it reopens) stays in the subscriber's discovery
//! loop, which treats a nudge as a change its own watcher reported.
//!
//! Nudges are coalesced per subscriber: at most one per
//! [`NATIVE_WATCH_NUDGE_INTERVAL`]. A subscriber that does not keep up gets a
//! single `rescan` in place of its backlog, as for a kernel queue overflow.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_core::task_manager_wire::{
    NATIVE_FILE_CHANGE_DATA, NATIVE_FILE_CHANGE_STRUCTURE, NATIVE_WATCH_VERSION_CURRENT,
    NativeFilesChangedPayload, NativeWatchRootPayload, NativeWatchSubscriptionPayload,
    NativeWatchVerdictPayload, TaskManagerMessage,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use super::discovery_wake::{
    ChangeKind, Changes, DiscoveryRoot, DiscoveryWake, InterestSet, interest_set,
};

/// At most one nudge per subscriber per this interval: a burst of writes is
/// one nudge, after the platform's own coalescing.
pub const NATIVE_WATCH_NUDGE_INTERVAL: Duration = Duration::from_secs(1);

/// Nudges queued for a subscriber that has not read them; past it the
/// backlog is dropped and one `rescan` is sent instead.
const SUBSCRIBER_QUEUE: usize = 4;

/// How long the hub waits for a change before it looks at its commands
/// again (they also wake it at once).
const HUB_IDLE_WAIT: Duration = Duration::from_secs(3600);

/// What a subscriber asks to be told about: the roots and side directories
/// its own discovery would watch ([`DiscoveryWake::new`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeWatchSubscription {
    /// The recording's session, for logs.
    pub session_id: String,
    pub roots: Vec<DiscoveryRoot>,
    pub side_dirs: Vec<PathBuf>,
}

/// One nudge: the changed paths a subscription covers, or `rescan` after
/// lost events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeFilesChanged {
    pub rescan: bool,
    pub paths: Vec<(PathBuf, ChangeKind)>,
}

impl NativeFilesChanged {
    fn is_empty(&self) -> bool {
        !self.rescan && self.paths.is_empty()
    }

    /// Fold `kind` for `path` in, a structural change outranking a data
    /// change of the same path, as [`Changes`] keeps them.
    fn note(&mut self, path: PathBuf, kind: ChangeKind) {
        if let Some((_, existing)) = self.paths.iter_mut().find(|(known, _)| *known == path) {
            if kind == ChangeKind::Structure {
                *existing = ChangeKind::Structure;
            }
        } else {
            self.paths.push((path, kind));
        }
    }
}

/// A path as the wire carries it: its bytes on Unix, UTF-8 elsewhere
/// (Windows paths are UTF-16; a path that is not valid Unicode is not
/// watched there).
fn path_to_wire(path: &std::path::Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

fn path_from_wire(bytes: &[u8]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes.to_vec())
            .map(PathBuf::from)
            .map_err(|_| "a native-watch path is not UTF-8".to_owned())
    }
}

fn check_version(version: u8) -> Result<(), String> {
    if version == NATIVE_WATCH_VERSION_CURRENT {
        Ok(())
    } else {
        Err(format!(
            "native-watch payload version {version} is not {NATIVE_WATCH_VERSION_CURRENT}"
        ))
    }
}

impl NativeWatchSubscription {
    /// The subscription as [`TaskManagerMessage::RegisterNativeWatchSubscriber`]
    /// carries it.
    #[must_use]
    pub fn to_wire(&self) -> NativeWatchSubscriptionPayload {
        NativeWatchSubscriptionPayload {
            version: NATIVE_WATCH_VERSION_CURRENT,
            session_id: self.session_id.as_bytes().to_vec(),
            roots: self
                .roots
                .iter()
                .map(|root| NativeWatchRootPayload {
                    path: path_to_wire(&root.path),
                    narrowed: u8::from(root.only.is_some()),
                    only: root.only.iter().flatten().map(|name| name.as_bytes().to_vec()).collect(),
                })
                .collect(),
            side_dirs: self.side_dirs.iter().map(|dir| path_to_wire(dir)).collect(),
        }
    }

    /// The subscription a payload asks for; `Err` for a version this build
    /// does not know, or text that is not UTF-8.
    pub fn from_wire(payload: &NativeWatchSubscriptionPayload) -> Result<Self, String> {
        check_version(payload.version)?;
        let text = |bytes: &[u8]| {
            String::from_utf8(bytes.to_vec())
                .map_err(|_| "a native-watch name is not UTF-8".to_owned())
        };
        let mut roots = Vec::new();
        for root in &payload.roots {
            let path = path_from_wire(&root.path)?;
            let only = if root.narrowed == 0 {
                None
            } else {
                Some(root.only.iter().map(|name| text(name)).collect::<Result<_, _>>()?)
            };
            roots.push(DiscoveryRoot { path, only });
        }
        Ok(Self {
            session_id: text(&payload.session_id)?,
            roots,
            side_dirs: payload
                .side_dirs
                .iter()
                .map(|dir| path_from_wire(dir))
                .collect::<Result<_, _>>()?,
        })
    }
}

impl NativeFilesChanged {
    /// The nudge as [`TaskManagerMessage::NativeFilesChanged`] carries it.
    #[must_use]
    pub fn to_wire(&self) -> NativeFilesChangedPayload {
        NativeFilesChangedPayload {
            version: NATIVE_WATCH_VERSION_CURRENT,
            rescan: u8::from(self.rescan),
            paths: self.paths.iter().map(|(path, _)| path_to_wire(path)).collect(),
            kinds: self
                .paths
                .iter()
                .map(|(_, kind)| match kind {
                    ChangeKind::Data => NATIVE_FILE_CHANGE_DATA,
                    ChangeKind::Structure => NATIVE_FILE_CHANGE_STRUCTURE,
                })
                .collect(),
        }
    }

    /// The nudge a payload carries. A kind this build does not know is a
    /// structural change, and a missing one too: discovery looks again.
    pub fn from_wire(payload: &NativeFilesChangedPayload) -> Result<Self, String> {
        check_version(payload.version)?;
        let mut paths = Vec::with_capacity(payload.paths.len());
        for (index, path) in payload.paths.iter().enumerate() {
            let kind = match payload.kinds.get(index) {
                Some(&NATIVE_FILE_CHANGE_DATA) => ChangeKind::Data,
                _ => ChangeKind::Structure,
            };
            paths.push((path_from_wire(path)?, kind));
        }
        Ok(Self {
            rescan: payload.rescan != 0,
            paths,
        })
    }
}

/// Serve one native-watch subscriber connection for the daemon, whose
/// first frame, [`TaskManagerMessage::RegisterNativeWatchSubscriber`], was
/// `first`: answer [`TaskManagerMessage::NativeWatchVerdict`], then send the
/// subscriber its nudges until it closes the connection or the hub can no
/// longer watch (a final verdict with `accepted == 0`). A later
/// `RegisterNativeWatchSubscriber` on the connection replaces the
/// subscription; any other frame is ignored.
pub async fn serve_native_watch_subscriber<S>(
    hub: &NativeWatchHub,
    stream: S,
    first: &NativeWatchSubscriptionPayload,
) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let verdict = |accepted: bool, reason: &str| {
        TaskManagerMessage::NativeWatchVerdict(NativeWatchVerdictPayload {
            version: NATIVE_WATCH_VERSION_CURRENT,
            accepted: u8::from(accepted),
            reason: reason.as_bytes().to_vec(),
        })
    };
    let subscribed = match NativeWatchSubscription::from_wire(first) {
        Ok(subscription) => hub.subscribe(subscription).await,
        Err(reason) => Err(reason),
    };
    let mut subscriber = match subscribed {
        Ok(subscriber) => subscriber,
        Err(reason) => {
            debug!(%reason, "native-watch hub: subscription refused");
            return verdict(false, &reason).write_to(&mut writer).await;
        }
    };
    verdict(true, "").write_to(&mut writer).await?;
    // Frames are read on a task of their own: a frame read is not cancel
    // safe, and a nudge may be due while one is half read.
    let (frames, mut inbound) = mpsc::channel(4);
    // Aborted with this future, however it ends (cancelled too): the read
    // half it holds would otherwise keep the connection open.
    let _read_task = AbortOnDrop(tokio::spawn(async move {
        while let Ok(frame) = TaskManagerMessage::read_from(&mut reader).await {
            if frames.send(frame).await.is_err() {
                return;
            }
        }
    }));
    let result = loop {
        tokio::select! {
            nudge = subscriber.next() => match nudge {
                Some(nudge) => {
                    if let Err(error) = TaskManagerMessage::NativeFilesChanged(nudge.to_wire())
                        .write_to(&mut writer)
                        .await
                    {
                        break Err(error);
                    }
                }
                None => {
                    break verdict(false, "the daemon can no longer watch native session roots")
                        .write_to(&mut writer)
                        .await;
                }
            },
            frame = inbound.recv() => match frame {
                Some(TaskManagerMessage::RegisterNativeWatchSubscriber(payload)) => {
                    match NativeWatchSubscription::from_wire(&payload) {
                        Ok(subscription) => subscriber.update(subscription),
                        Err(reason) => debug!(%reason,
                            "native-watch hub: ignoring an update it cannot read"),
                    }
                }
                Some(_) => {}
                // The subscriber closed the connection.
                None => break Ok(()),
            },
        }
    };
    result
}

/// A task aborted when this is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What the hub has done: its OS watchers and what it delivered.
#[derive(Debug, Default)]
pub struct NativeWatchHubStats {
    watchers: AtomicU64,
    nudges: AtomicU64,
}

impl NativeWatchHubStats {
    /// File-system watchers the hub created (one, unless it had to fall back
    /// and was asked again later).
    #[must_use]
    pub fn watchers(&self) -> u64 {
        self.watchers.load(Ordering::Relaxed)
    }

    /// Nudges sent to all subscribers together.
    #[must_use]
    pub fn nudges(&self) -> u64 {
        self.nudges.load(Ordering::Relaxed)
    }
}

/// A subscription the hub accepted: nudges arrive on [`Self::next`] until
/// the hub can no longer watch (`None`). Dropping it ends the subscription.
#[derive(Debug)]
pub struct NativeWatchSubscriber {
    id: u64,
    nudges: mpsc::Receiver<NativeFilesChanged>,
    commands: mpsc::UnboundedSender<Command>,
}

impl NativeWatchSubscriber {
    /// The next nudge, or `None` once the hub stopped watching (it fell back
    /// to no watch, or it is gone): the subscriber watches for itself then.
    pub async fn next(&mut self) -> Option<NativeFilesChanged> {
        self.nudges.recv().await
    }

    /// Replace what this subscription covers (a recorder that learned a
    /// project directory of another name).
    pub fn update(&self, subscription: NativeWatchSubscription) {
        let _ = self.commands.send(Command::Update(self.id, subscription));
    }
}

impl Drop for NativeWatchSubscriber {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Unsubscribe(self.id));
    }
}

#[derive(Debug)]
enum Command {
    Subscribe(
        NativeWatchSubscription,
        oneshot::Sender<Result<(u64, mpsc::Receiver<NativeFilesChanged>), String>>,
    ),
    Update(u64, NativeWatchSubscription),
    Unsubscribe(u64),
}

/// The hub: a handle to its task. Cloning shares the one hub.
#[derive(Debug, Clone)]
pub struct NativeWatchHub {
    commands: mpsc::UnboundedSender<Command>,
    stats: Arc<NativeWatchHubStats>,
}

impl NativeWatchHub {
    /// Start the hub's task on the current Tokio runtime. No watcher exists
    /// until the first subscription.
    #[must_use]
    pub fn spawn() -> Self {
        Self::spawn_with(None)
    }

    /// [`Self::spawn`], with the hub's watcher forced onto its timer from
    /// the start, as when no watcher can be made (a test of the fallback):
    /// every subscription is refused.
    #[must_use]
    pub fn spawn_with(force_polling: Option<String>) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let stats = Arc::new(NativeWatchHubStats::default());
        tokio::spawn(run_hub(
            receiver,
            commands.clone(),
            Arc::clone(&stats),
            force_polling,
        ));
        Self { commands, stats }
    }

    #[must_use]
    pub fn stats(&self) -> Arc<NativeWatchHubStats> {
        Arc::clone(&self.stats)
    }

    /// Subscribe: once this returns, every change the subscription covers is
    /// nudged (the watches are in place), so a pass the subscriber starts
    /// now sees what came before. `Err` names why the hub cannot watch; the
    /// subscriber watches for itself then.
    pub async fn subscribe(
        &self,
        subscription: NativeWatchSubscription,
    ) -> Result<NativeWatchSubscriber, String> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Subscribe(subscription, reply))
            .map_err(|_| "the native-watch hub has stopped".to_owned())?;
        let (id, nudges) =
            answer.await.map_err(|_| "the native-watch hub has stopped".to_owned())??;
        Ok(NativeWatchSubscriber {
            id,
            nudges,
            commands: self.commands.clone(),
        })
    }
}

/// One subscriber, as the hub keeps it.
struct Subscriber {
    subscription: NativeWatchSubscription,
    interest: InterestSet,
    sender: mpsc::Sender<NativeFilesChanged>,
    pending: NativeFilesChanged,
    last_sent: Option<tokio::time::Instant>,
}

/// What the hub watches for `subscriptions`: each root once and whole, each
/// side directory once.
///
/// A root is watched whole even when every subscriber narrows it: the hub is
/// the host's one watcher, so each change is delivered to it once whatever
/// it watches, and a watch narrowed to the union of the subscribers' project
/// directories would change with every new project directory (an FSEvents
/// stream is replaced, replaying its history, whenever its paths change;
/// measured with 100 subscribers, that cost `fseventsd` more than the
/// changes themselves). The narrowing is applied per subscriber, by path,
/// when changes are routed ([`interest_of`]).
fn union(
    subscriptions: impl Iterator<Item = NativeWatchSubscription>,
) -> (Vec<DiscoveryRoot>, Vec<PathBuf>) {
    let mut roots: Vec<DiscoveryRoot> = Vec::new();
    let mut side_dirs: Vec<PathBuf> = Vec::new();
    for subscription in subscriptions {
        for root in subscription.roots {
            if !roots.iter().any(|known| known.path == root.path) {
                roots.push(DiscoveryRoot::whole(root.path));
            }
        }
        for dir in subscription.side_dirs {
            if !side_dirs.contains(&dir) {
                side_dirs.push(dir);
            }
        }
    }
    (roots, side_dirs)
}

/// What a subscription covers: its narrowed roots' project directories as
/// asked for and as the file system spells them (on a file system that
/// ignores case the name on disk may differ, and changes are reported with
/// the name on disk), its whole roots and its side directories.
fn interest_of(subscription: &NativeWatchSubscription) -> InterestSet {
    let mut found = Vec::new();
    for root in &subscription.roots {
        let Some(names) = root.only.as_ref() else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&root.path) else {
            continue;
        };
        for entry in entries.map_while(Result::ok) {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| names.iter().any(|wanted| wanted.eq_ignore_ascii_case(name)))
            {
                found.push(entry.path());
            }
        }
    }
    interest_set(
        &subscription.roots,
        &HashMap::new(),
        &subscription.side_dirs,
        &found,
    )
}

struct Hub {
    stats: Arc<NativeWatchHubStats>,
    force_polling: Option<String>,
    wake: Option<DiscoveryWake>,
    subscribers: HashMap<u64, Subscriber>,
    next_id: u64,
}

impl Hub {
    /// Bring the watcher up to the union of the subscriptions, and each
    /// subscriber's interest up to the watches. `Err` when the hub cannot
    /// watch (it is on its timer).
    fn rewatch(&mut self) -> Result<(), String> {
        let (roots, side_dirs) =
            union(self.subscribers.values().map(|subscriber| subscriber.subscription.clone()));
        if self.wake.is_none() {
            if self.subscribers.is_empty() {
                return Ok(());
            }
            self.stats.watchers.fetch_add(1, Ordering::Relaxed);
            self.wake = Some(DiscoveryWake::new(
                &roots,
                &side_dirs,
                self.force_polling.clone(),
                Arc::default(),
            ));
        }
        let Some(wake) = self.wake.as_mut() else {
            return Ok(());
        };
        wake.set_roots(&roots, &side_dirs);
        wake.ensure_watches();
        if wake.polling() {
            return Err("the daemon cannot watch native session roots on this host".to_owned());
        }
        for subscriber in self.subscribers.values_mut() {
            subscriber.interest = interest_of(&subscriber.subscription);
        }
        Ok(())
    }

    /// Stop every subscription: the hub cannot watch, so each subscriber
    /// watches for itself.
    fn fall_back(&mut self, reason: &str) {
        if !self.subscribers.is_empty() {
            warn!(
                %reason,
                subscribers = self.subscribers.len(),
                "native-watch hub: cannot watch; its subscribers watch for themselves"
            );
        }
        self.subscribers.clear();
        self.wake = None;
    }

    fn subscribe(
        &mut self,
        subscription: NativeWatchSubscription,
    ) -> Result<(u64, mpsc::Receiver<NativeFilesChanged>), String> {
        let id = self.next_id;
        self.next_id += 1;
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_QUEUE);
        debug!(session_id = %subscription.session_id, id,
            "native-watch hub: subscriber added");
        self.subscribers.insert(
            id,
            Subscriber {
                interest: InterestSet::default(),
                subscription,
                sender,
                pending: NativeFilesChanged::default(),
                last_sent: None,
            },
        );
        if let Err(reason) = self.rewatch() {
            self.subscribers.remove(&id);
            self.fall_back(&reason);
            return Err(reason);
        }
        Ok((id, receiver))
    }

    /// Route `changes` to the subscribers they concern.
    fn route(&mut self, changes: Changes) {
        if changes.rescan {
            for subscriber in self.subscribers.values_mut() {
                subscriber.pending.rescan = true;
            }
        }
        for (path, kind) in changes.paths {
            for subscriber in self.subscribers.values_mut() {
                if subscriber.interest.covers(&path) {
                    subscriber.pending.note(path.clone(), kind);
                }
            }
        }
    }

    /// Send each subscriber its pending nudge when its interval allows, and
    /// return when the next one is due.
    fn flush(&mut self, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        let mut next = None::<tokio::time::Instant>;
        let mut gone = Vec::new();
        for (id, subscriber) in &mut self.subscribers {
            if subscriber.pending.is_empty() {
                continue;
            }
            let due = subscriber.last_sent.map_or(now, |sent| sent + NATIVE_WATCH_NUDGE_INTERVAL);
            if due > now {
                next = Some(next.map_or(due, |next| next.min(due)));
                continue;
            }
            let nudge = std::mem::take(&mut subscriber.pending);
            match subscriber.sender.try_send(nudge) {
                Ok(()) => {
                    subscriber.last_sent = Some(now);
                    self.stats.nudges.fetch_add(1, Ordering::Relaxed);
                }
                // Behind: its backlog becomes one rescan, sent when it reads.
                Err(mpsc::error::TrySendError::Full(_)) => {
                    subscriber.pending = NativeFilesChanged {
                        rescan: true,
                        paths: Vec::new(),
                    };
                    let retry = now + NATIVE_WATCH_NUDGE_INTERVAL;
                    next = Some(next.map_or(retry, |next| next.min(retry)));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => gone.push(*id),
            }
        }
        for id in gone {
            self.subscribers.remove(&id);
        }
        next
    }
}

async fn run_hub(
    mut commands: mpsc::UnboundedReceiver<Command>,
    // Kept so the channel stays open while the hub runs.
    _sender: mpsc::UnboundedSender<Command>,
    stats: Arc<NativeWatchHubStats>,
    force_polling: Option<String>,
) {
    let mut hub = Hub {
        stats,
        force_polling,
        wake: None,
        subscribers: HashMap::new(),
        next_id: 0,
    };
    let mut flush_at: Option<tokio::time::Instant> = None;
    loop {
        let wait = flush_at
            .map(|at| at.saturating_duration_since(tokio::time::Instant::now()))
            .unwrap_or(HUB_IDLE_WAIT);
        let command = match hub.wake.as_mut() {
            Some(wake) => tokio::select! {
                command = commands.recv() => Some(command),
                () = wake.changed_within(wait) => None,
            },
            None => tokio::select! {
                command = commands.recv() => Some(command),
                () = tokio::time::sleep(wait) => None,
            },
        };
        let mut membership_changed = false;
        match command {
            // Every handle (and so every subscriber) is gone.
            Some(None) => return,
            Some(Some(Command::Subscribe(subscription, reply))) => {
                let _ = reply.send(hub.subscribe(subscription));
            }
            Some(Some(Command::Update(id, subscription))) => {
                if let Some(subscriber) = hub.subscribers.get_mut(&id) {
                    subscriber.subscription = subscription;
                    membership_changed = true;
                }
            }
            Some(Some(Command::Unsubscribe(id))) => {
                membership_changed = hub.subscribers.remove(&id).is_some();
            }
            None => {}
        }
        if let Some(wake) = hub.wake.as_mut() {
            let changes = wake.take_changes();
            let structural =
                changes.rescan || changes.paths.values().any(|kind| *kind == ChangeKind::Structure);
            if wake.has_failed() {
                membership_changed = true;
            }
            hub.route(changes);
            // A directory created or removed may need a watch added or
            // dropped (a subscriber's project directory appearing).
            if structural {
                membership_changed = true;
            }
        }
        if membership_changed {
            if let Err(reason) = hub.rewatch() {
                hub.fall_back(&reason);
            }
            if hub.subscribers.is_empty() {
                // No one to watch for: release every watch.
                hub.wake = None;
            }
        }
        flush_at = hub.flush(tokio::time::Instant::now());
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::Path;

    /// The sessions whose subscribers received a non-empty nudge.
    fn sessions_of(nudges: &HashMap<String, Vec<NativeFilesChanged>>) -> HashSet<String> {
        nudges
            .iter()
            .filter(|(_, nudges)| nudges.iter().any(|nudge| !nudge.is_empty()))
            .map(|(session, _)| session.clone())
            .collect()
    }

    /// Whether `path` is under one of `dirs`.
    fn under_any(path: &Path, dirs: &[PathBuf]) -> bool {
        dirs.iter().any(|dir| path.starts_with(dir))
    }

    /// FSEvents delivers a second after a change, and the hub nudges at most
    /// once a second after that.
    const NUDGED_WITHIN: Duration = Duration::from_secs(6);

    fn narrowed(path: &Path, name: &str) -> DiscoveryRoot {
        DiscoveryRoot {
            path: path.to_path_buf(),
            only: Some(vec![name.to_owned()]),
        }
    }

    fn subscription(session: &str, root: &Path, sessions: &Path) -> NativeWatchSubscription {
        NativeWatchSubscription {
            session_id: session.to_owned(),
            roots: vec![narrowed(root, &format!("-{session}"))],
            side_dirs: vec![sessions.to_path_buf()],
        }
    }

    /// Every nudge `subscriber` receives within `within`, merged.
    async fn received(
        subscriber: &mut NativeWatchSubscriber,
        within: Duration,
    ) -> NativeFilesChanged {
        let mut all = NativeFilesChanged::default();
        let deadline = tokio::time::Instant::now() + within;
        while let Ok(Some(nudge)) = tokio::time::timeout_at(deadline, subscriber.next()).await {
            all.rescan |= nudge.rescan;
            for (path, kind) in nudge.paths {
                all.note(path, kind);
            }
        }
        all
    }

    /// The operator's decision: one watcher per host, and a subscriber
    /// receives nothing for another session's writes. Three subscribers,
    /// each for its own workspace's project directory of one shared Claude
    /// Code home, share the hub's one watcher; writes in one session's
    /// directory (appends, a new transcript, a sub-agent's in a new
    /// directory) reach that session's subscriber only, and the others
    /// receive no nudge at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribers_share_one_watcher_and_receive_only_their_sessions_changes() {
        let temp = tempfile::TempDir::new().expect("temp");
        let config = std::fs::canonicalize(temp.path()).expect("canonical").join("claude");
        let root = config.join("projects");
        let sessions = config.join("sessions");
        for session in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(format!("-{session}"))).expect("project");
        }
        std::fs::create_dir_all(&sessions).expect("registry");
        let transcript = root.join("-a/s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        let hub = NativeWatchHub::spawn();
        let mut subscribers = HashMap::new();
        for session in ["a", "b", "c"] {
            let subscriber = hub
                .subscribe(subscription(session, &root, &sessions))
                .await
                .expect("the hub watches here");
            subscribers.insert(session.to_owned(), subscriber);
        }
        assert_eq!(
            hub.stats().watchers(),
            1,
            "one watcher for every subscriber"
        );
        // The start's own deliveries (FSEvents' history) settle first.
        for subscriber in subscribers.values_mut() {
            let _ = received(subscriber, Duration::from_millis(2500)).await;
        }

        use std::io::Write as _;
        for _ in 0..10 {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .expect("open")
                .write_all(b"{}\n")
                .expect("append");
        }
        let fresh = root.join("-a/t.jsonl");
        std::fs::write(&fresh, "{}\n").expect("new transcript");
        std::fs::create_dir_all(root.join("-a/t/subagents")).expect("sub-agent directory");

        let mut nudges = HashMap::new();
        for (session, subscriber) in &mut subscribers {
            nudges.insert(
                session.clone(),
                vec![received(subscriber, NUDGED_WITHIN).await],
            );
        }
        assert_eq!(
            sessions_of(&nudges),
            HashSet::from(["a".to_owned()]),
            "only session a's subscriber may be nudged: {nudges:?}"
        );
        let a = &nudges["a"][0];
        let paths = a.paths.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>();
        assert!(paths.contains(&fresh), "{a:?}");
        assert!(
            paths.iter().all(|path| under_any(path, &[root.join("-a")])),
            "a nudge names only the subscriber's own paths: {a:?}"
        );
        // Coalesced: the burst is a few nudges, not one per write.
        assert!(hub.stats().nudges() <= 3, "{}", hub.stats().nudges());
    }

    /// A subscriber's project directory created after it subscribed is
    /// watched from then on; another workspace's new project directory
    /// nudges no one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_project_directory_created_later_is_watched_for_its_subscriber() {
        let temp = tempfile::TempDir::new().expect("temp");
        let config = std::fs::canonicalize(temp.path()).expect("canonical").join("claude");
        let root = config.join("projects");
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn();
        let mut a = hub.subscribe(subscription("a", &root, &sessions)).await.expect("subscribe");
        let _ = received(&mut a, Duration::from_millis(2500)).await;
        std::fs::create_dir_all(root.join("-other")).expect("another project");
        let other = received(&mut a, Duration::from_millis(2500)).await;
        assert!(other.is_empty(), "{other:?}");

        std::fs::create_dir_all(root.join("-a")).expect("own project");
        let created = received(&mut a, NUDGED_WITHIN).await;
        assert!(
            created.paths.iter().any(|(path, _)| *path == root.join("-a")),
            "{created:?}"
        );
        let session = root.join("-a/s.jsonl");
        std::fs::write(&session, "{}\n").expect("session");
        let written = received(&mut a, NUDGED_WITHIN).await;
        assert!(
            written.paths.iter().any(|(path, _)| *path == session),
            "{written:?}"
        );
    }

    /// The last subscriber leaving releases the watcher; a hub that cannot
    /// watch refuses subscriptions, so the subscriber watches for itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_watcher_goes_with_the_last_subscriber_and_a_hub_that_cannot_watch_refuses() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let sessions = temp.path().join("sessions");
        std::fs::create_dir_all(root.join("-a")).expect("root");
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn();
        let a = hub.subscribe(subscription("a", &root, &sessions)).await.expect("subscribe");
        drop(a);
        // The next subscription after the watcher was released needs a new
        // one: the first was dropped with its last subscriber.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _b = hub
            .subscribe(subscription("b", &root, &sessions))
            .await
            .expect("subscribe again");
        assert_eq!(hub.stats().watchers(), 2);

        let refusing = NativeWatchHub::spawn_with(Some("no watcher (test)".to_owned()));
        let refused = refusing
            .subscribe(subscription("a", &root, &sessions))
            .await
            .expect_err("a hub that cannot watch refuses");
        assert!(refused.contains("cannot watch"), "{refused}");
    }

    /// The daemon's side of the protocol over a stream: the first frame
    /// subscribes, the daemon answers an accepting verdict, and a change of
    /// the subscriber's own session arrives as `NativeFilesChanged` with its
    /// path; a subscription the hub cannot serve is answered with a refusing
    /// verdict, not a dropped connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_subscriber_connection_is_answered_and_nudged() {
        let temp = tempfile::TempDir::new().expect("temp");
        let config = std::fs::canonicalize(temp.path()).expect("canonical").join("claude");
        let root = config.join("projects");
        let sessions = config.join("sessions");
        std::fs::create_dir_all(root.join("-a")).expect("project");
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn();
        let payload = subscription("a", &root, &sessions).to_wire();
        let (mut client, daemon) = tokio::io::duplex(64 * 1024);
        let served = {
            let hub = hub.clone();
            let payload = payload.clone();
            tokio::spawn(async move { serve_native_watch_subscriber(&hub, daemon, &payload).await })
        };
        match TaskManagerMessage::read_from(&mut client).await.expect("verdict") {
            TaskManagerMessage::NativeWatchVerdict(verdict) => {
                assert_eq!(verdict.accepted, 1, "{verdict:?}");
            }
            other => panic!("expected a verdict, got {other:?}"),
        }
        let session = root.join("-a/s.jsonl");
        std::fs::write(&session, "{}\n").expect("session");
        let nudge = tokio::time::timeout(NUDGED_WITHIN, async {
            loop {
                match TaskManagerMessage::read_from(&mut client).await.expect("frame") {
                    TaskManagerMessage::NativeFilesChanged(payload) => {
                        let nudge = NativeFilesChanged::from_wire(&payload).expect("nudge");
                        if nudge.paths.iter().any(|(path, _)| *path == session) {
                            return nudge;
                        }
                    }
                    other => panic!("expected a nudge, got {other:?}"),
                }
            }
        })
        .await
        .expect("the subscriber's own change is nudged");
        assert!(!nudge.rescan);
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), served)
            .await
            .expect("the daemon side ends when the subscriber closes")
            .expect("join")
            .expect("served");

        let refusing = NativeWatchHub::spawn_with(Some("no watcher (test)".to_owned()));
        let (mut client, daemon) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = serve_native_watch_subscriber(&refusing, daemon, &payload).await;
        });
        match TaskManagerMessage::read_from(&mut client).await.expect("verdict") {
            TaskManagerMessage::NativeWatchVerdict(verdict) => {
                assert_eq!(verdict.accepted, 0, "{verdict:?}");
                assert!(!verdict.reason.is_empty());
            }
            other => panic!("expected a refusing verdict, got {other:?}"),
        }
    }

    /// A payload of an unknown version is refused, and an unknown change
    /// kind reads as structural.
    #[test]
    fn the_wire_forms_round_trip_and_refuse_unknown_versions() {
        let wanted = NativeWatchSubscription {
            session_id: "s".to_owned(),
            roots: vec![
                narrowed(Path::new("/c/projects"), "-w"),
                DiscoveryRoot::whole(PathBuf::from("/c/brain")),
            ],
            side_dirs: vec![PathBuf::from("/c/sessions")],
        };
        let wire = wanted.to_wire();
        assert_eq!(NativeWatchSubscription::from_wire(&wire), Ok(wanted));
        let mut future = wire;
        future.version = NATIVE_WATCH_VERSION_CURRENT + 1;
        assert!(NativeWatchSubscription::from_wire(&future).is_err());
        let nudge = NativeFilesChanged {
            rescan: false,
            paths: vec![
                (PathBuf::from("/c/projects/-w/s.jsonl"), ChangeKind::Data),
                (PathBuf::from("/c/projects/-w/t"), ChangeKind::Structure),
            ],
        };
        assert_eq!(NativeFilesChanged::from_wire(&nudge.to_wire()), Ok(nudge));
        let mut odd = NativeFilesChanged {
            rescan: false,
            paths: vec![(PathBuf::from("/x"), ChangeKind::Data)],
        }
        .to_wire();
        odd.kinds = vec![9];
        assert_eq!(
            NativeFilesChanged::from_wire(&odd).expect("decoded").paths[0].1,
            ChangeKind::Structure
        );
    }

    /// The hub watches each root once and whole, whatever its subscribers
    /// narrow it to (their narrowing applies when changes are routed), and
    /// each side directory once.
    #[test]
    fn the_hub_watches_each_root_whole_and_once() {
        let root = PathBuf::from("/c/projects");
        let (roots, side_dirs) = union(
            [
                subscription("a", &root, Path::new("/c/sessions")),
                subscription("b", &root, Path::new("/c/sessions")),
            ]
            .into_iter(),
        );
        assert_eq!(roots, vec![DiscoveryRoot::whole(root)]);
        assert_eq!(side_dirs, vec![PathBuf::from("/c/sessions")]);
    }
}
