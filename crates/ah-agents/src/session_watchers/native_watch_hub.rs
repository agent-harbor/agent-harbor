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
    ChangeKind, Changes, DiscoveryRoot, DiscoveryWake, FIRST_LIMIT_RETRY, InterestSet,
    LONGEST_LIMIT_RETRY, Unwatched, interest_set, is_watch_limit,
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
            // The hub has warned of what it cannot watch.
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
        Self::spawn_options(HubOptions {
            force_polling,
            ..HubOptions::default()
        })
    }

    fn spawn_options(options: HubOptions) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let stats = Arc::new(NativeWatchHubStats::default());
        tokio::spawn(run_hub(
            receiver,
            commands.clone(),
            Arc::clone(&stats),
            options,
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

/// How long the hub goes on watching for a subscriber that is gone. A
/// recorder waits 3 s for the answer to its subscription and asks again after
/// at most two minutes. Where the walk of what it asks for takes longer than
/// it waits, it has given up when the walk is over: released then, the watch
/// would be made again, and thrown away again, at each of its retries.
const HUB_WATCH_LINGER: Duration = Duration::from_secs(5 * 60);

/// How a hub is set up; other than by default in tests only.
struct HubOptions {
    /// Why no watcher can be made.
    force_polling: Option<String>,
    linger: Duration,
    /// How long what needs new watches is refused, without a try, after the
    /// watch limit was met first; then twice as long each time.
    first_limit_pause: Duration,
    /// How much longer adding watches takes, as on a slow disk.
    #[cfg(test)]
    walk_delay: Duration,
}

impl Default for HubOptions {
    fn default() -> Self {
        Self {
            force_polling: None,
            linger: HUB_WATCH_LINGER,
            first_limit_pause: FIRST_LIMIT_RETRY,
            #[cfg(test)]
            walk_delay: Duration::ZERO,
        }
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

/// What the hub watches for `subscriptions`: each root and side directory
/// once.
///
/// On Linux a root is narrowed to the project directories its subscribers
/// name, unless one of them asks for all of it. A recursive inotify watch
/// takes one watch per directory, of a number limited per user: a home's
/// `projects` holds thousands of directories no recorder asked for, which
/// would use up what is left, take seconds to walk, and fail everybody for a
/// directory that cannot be read.
///
/// Elsewhere a root is watched whole even when every subscriber narrows it:
/// it costs one watch however much is below it, and a watch narrowed to the
/// union of the subscribers' project directories would change with every new
/// project directory (an FSEvents stream is replaced, replaying its history,
/// whenever its paths change; measured with 100 subscribers, that cost
/// `fseventsd` more than the changes themselves). The narrowing is applied
/// per subscriber, by path, when changes are routed ([`interest_of`]).
fn union(
    subscriptions: impl Iterator<Item = NativeWatchSubscription>,
) -> (Vec<DiscoveryRoot>, Vec<PathBuf>) {
    let mut roots: Vec<DiscoveryRoot> = Vec::new();
    let mut side_dirs: Vec<PathBuf> = Vec::new();
    for subscription in subscriptions {
        for root in subscription.roots {
            let wanted = root.only.filter(|_| cfg!(target_os = "linux"));
            let Some(known) = roots.iter_mut().find(|known| known.path == root.path) else {
                roots.push(DiscoveryRoot {
                    path: root.path,
                    only: wanted,
                });
                continue;
            };
            match (&mut known.only, wanted) {
                (Some(names), Some(wanted)) => {
                    for name in wanted {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                (only, _) => *only = None,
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
        // Linux spells a name one way: as asked for. Listing a store of
        // thousands of entries for every subscriber, whenever one of them
        // comes, would cost most when all of them return to a new daemon.
        let Some(names) = root.only.as_ref().filter(|_| !cfg!(target_os = "linux")) else {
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

/// A watch limit met.
struct LimitMet {
    reason: String,
    /// Until when it is not tried again, and the pause that is.
    until: tokio::time::Instant,
    pause: Duration,
}

struct Hub {
    stats: Arc<NativeWatchHubStats>,
    options: HubOptions,
    wake: Option<DiscoveryWake>,
    subscribers: HashMap<u64, Subscriber>,
    /// What subscribers that are gone asked for, still watched until then
    /// ([`HUB_WATCH_LINGER`]).
    departed: Vec<(NativeWatchSubscription, tokio::time::Instant)>,
    /// The host's watch limit, from when it was met until watches could be
    /// added again.
    limit_met: Option<LimitMet>,
    next_id: u64,
}

impl Hub {
    /// Bring the watcher up to the union of the subscriptions, and each
    /// subscriber's interest up to the watches. A subscription one of whose
    /// paths cannot be watched ends, and only it: those are returned, each
    /// with the reason. `Err` when there is no watcher at all; every
    /// subscription has ended then.
    fn rewatch(&mut self) -> Result<Vec<(u64, String)>, String> {
        let mut ended = Vec::new();
        let mut limit_reason = None;
        loop {
            if self.subscribers.is_empty() && self.departed.is_empty() {
                // No one to watch for: release every watch.
                self.wake = None;
                return Ok(ended);
            }
            let (roots, side_dirs) = union(
                self.subscribers
                    .values()
                    .map(|subscriber| subscriber.subscription.clone())
                    .chain(self.departed.iter().map(|(subscription, _)| subscription.clone())),
            );
            if self.wake.is_none() {
                self.stats.watchers.fetch_add(1, Ordering::Relaxed);
            }
            let force_polling = &self.options.force_polling;
            let wake =
                self.wake.get_or_insert_with(|| DiscoveryWake::for_hub(force_polling.clone()));
            #[cfg(test)]
            if wake.lacks(&roots, &side_dirs) {
                std::thread::sleep(self.options.walk_delay);
            }
            wake.set_roots(&roots, &side_dirs);
            wake.ensure_watches();
            if let Some(reason) = wake.fallback_reason() {
                let reason =
                    format!("the daemon cannot watch native session roots on this host: {reason}");
                warn!(
                    %reason,
                    subscribers = self.subscribers.len(),
                    "native-watch hub: cannot watch; its subscribers watch for themselves"
                );
                self.wake = None;
                self.subscribers.clear();
                self.departed.clear();
                return Err(reason);
            }
            let unwatched = wake.take_unwatched();
            if unwatched.is_empty() {
                break;
            }
            let limit = unwatched.iter().find(|failed| is_watch_limit(&failed.reason));
            if limit.is_some() && !self.departed.is_empty() {
                // Those who are gone give way to those who are here.
                self.departed.clear();
                wake.walk_again();
                continue;
            }
            let mut needs = |subscription: &NativeWatchSubscription, failed: &Unwatched| {
                let (roots, side_dirs) = union(std::iter::once(subscription.clone()));
                wake.needs(&roots, &side_dirs, failed)
            };
            let before = self.subscribers.len() + self.departed.len();
            for failed in &unwatched {
                self.departed.retain(|(subscription, _)| !needs(subscription, failed));
                let ids = self
                    .subscribers
                    .iter()
                    .filter(|(_, subscriber)| needs(&subscriber.subscription, failed))
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>();
                let reason = &failed.reason;
                for id in ids {
                    if let Some(subscriber) = self.subscribers.remove(&id) {
                        if is_watch_limit(reason) {
                            limit_reason.get_or_insert_with(|| reason.clone());
                        } else {
                            warn!(
                                %reason,
                                session_id = %subscriber.subscription.session_id,
                                "native-watch hub: cannot watch for this subscriber; it watches \
                                 for itself"
                            );
                        }
                        ended.push((
                            id,
                            format!(
                                "the daemon cannot watch this recording's native session roots: \
                                 {reason}"
                            ),
                        ));
                    }
                }
            }
            if self.subscribers.len() + self.departed.len() == before {
                // No one's: trying the same again would change nothing.
                debug!("native-watch hub: a path no subscriber needs cannot be watched");
                break;
            }
        }
        for subscriber in self.subscribers.values_mut() {
            subscriber.interest = interest_of(&subscriber.subscription);
        }
        if let Some(reason) = limit_reason {
            self.note_limit(reason);
        }
        Ok(ended)
    }

    /// The host's watch limit was met: let it rest before the next try,
    /// longer after each, and say so once until it has passed.
    fn note_limit(&mut self, reason: String) {
        let now = tokio::time::Instant::now();
        let pause = match &self.limit_met {
            // Met again by a directory that appeared, not by a try.
            Some(met) if now < met.until => return,
            Some(met) if now < met.until + LONGEST_LIMIT_RETRY => {
                (met.pause * 2).min(LONGEST_LIMIT_RETRY)
            }
            _ => {
                warn!(
                    %reason,
                    "native-watch hub: no watch is left for a subscriber; the others keep theirs"
                );
                self.options.first_limit_pause
            }
        };
        self.limit_met = Some(LimitMet {
            reason,
            until: now + pause,
            pause,
        });
    }

    fn subscribe(
        &mut self,
        subscription: NativeWatchSubscription,
    ) -> Result<(u64, mpsc::Receiver<NativeFilesChanged>), String> {
        let (roots, side_dirs) = union(std::iter::once(subscription.clone()));
        let adds = self.wake.as_mut().is_none_or(|wake| wake.lacks(&roots, &side_dirs));
        if let Some(met) = self.limit_met.as_ref().filter(|_| adds) {
            if tokio::time::Instant::now() < met.until {
                // Trying would take the watches that are left, for a moment,
                // from whoever asks for one then.
                return Err(met.reason.clone());
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_QUEUE);
        debug!(session_id = %subscription.session_id, id,
            "native-watch hub: subscriber added");
        self.departed.retain(|(departed, _)| {
            departed.roots != subscription.roots || departed.side_dirs != subscription.side_dirs
        });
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
        let ended = self.rewatch()?;
        let limit_met_again = ended.iter().any(|(_, reason)| is_watch_limit(reason));
        if let Some((_, reason)) = ended.into_iter().find(|(ended, _)| *ended == id) {
            return Err(reason);
        }
        if adds && !limit_met_again {
            self.limit_met = None;
        }
        Ok((id, receiver))
    }

    /// The subscriber `id` is gone; what it asked for stays watched a while.
    fn depart(&mut self, id: u64) {
        if let Some(subscriber) = self.subscribers.remove(&id) {
            self.departed.push((
                subscriber.subscription,
                tokio::time::Instant::now() + self.options.linger,
            ));
        }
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
            self.depart(id);
        }
        next
    }
}

async fn run_hub(
    mut commands: mpsc::UnboundedReceiver<Command>,
    // Kept so the channel stays open while the hub runs.
    _sender: mpsc::UnboundedSender<Command>,
    stats: Arc<NativeWatchHubStats>,
    options: HubOptions,
) {
    let mut hub = Hub {
        stats,
        options,
        wake: None,
        subscribers: HashMap::new(),
        departed: Vec::new(),
        limit_met: None,
        next_id: 0,
    };
    let mut flush_at: Option<tokio::time::Instant> = None;
    loop {
        let wait = flush_at
            .map(|at| at.saturating_duration_since(tokio::time::Instant::now()))
            .unwrap_or(HUB_IDLE_WAIT);
        let first = match hub.wake.as_mut() {
            Some(wake) => tokio::select! {
                command = commands.recv() => Some(command),
                () = wake.changed_within(wait) => None,
            },
            None => tokio::select! {
                command = commands.recv() => Some(command),
                () = tokio::time::sleep(wait) => None,
            },
        };
        // All that was said by now, those who left first: a change or a
        // newcomer that needs a watch could otherwise end a subscription for
        // want of the one still held for a subscriber that is gone.
        let mut said = Vec::new();
        match first {
            // Every handle (and so every subscriber) is gone.
            Some(None) => return,
            Some(Some(command)) => said.push(command),
            None => {}
        }
        while let Ok(command) = commands.try_recv() {
            said.push(command);
        }
        said.sort_by_key(|command| !matches!(command, Command::Unsubscribe(_)));
        let mut membership_changed = false;
        for command in said {
            match command {
                Command::Subscribe(subscription, reply) => {
                    if let Err(Ok((id, _))) = reply.send(hub.subscribe(subscription)) {
                        // It gave up waiting.
                        hub.depart(id);
                    }
                }
                Command::Update(id, subscription) => {
                    if let Some(subscriber) = hub.subscribers.get_mut(&id) {
                        subscriber.subscription = subscription;
                        // What it covers from now on may have changed since the
                        // subscriber looked.
                        subscriber.pending.rescan = true;
                        membership_changed = true;
                    }
                }
                Command::Unsubscribe(id) => {
                    hub.depart(id);
                }
            }
        }
        if let Some(wake) = hub.wake.as_mut() {
            let changes = wake.take_changes();
            let structural =
                changes.rescan || changes.paths.values().any(|kind| *kind == ChangeKind::Structure);
            if wake.has_failed() || wake.has_unwatched() {
                membership_changed = true;
            }
            hub.route(changes);
            // A directory created or removed may need a watch added or
            // dropped (a subscriber's project directory appearing).
            if structural {
                membership_changed = true;
            }
        }
        let now = tokio::time::Instant::now();
        let departed = hub.departed.len();
        hub.departed.retain(|(_, until)| *until > now);
        if membership_changed || hub.departed.len() != departed {
            // Those that ended learn it from their closed channels.
            let _ = hub.rewatch();
        }
        let nudge_at = hub.flush(now);
        let release_at = hub.departed.iter().map(|(_, until)| *until).min();
        flush_at = [nudge_at, release_at].into_iter().flatten().min();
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
        let hub = NativeWatchHub::spawn_options(HubOptions {
            linger: Duration::from_millis(50),
            ..HubOptions::default()
        });
        let a = hub.subscribe(subscription("a", &root, &sessions)).await.expect("subscribe");
        drop(a);
        // The next subscription after the watcher was released needs a new
        // one: the first was dropped with its last subscriber.
        tokio::time::sleep(Duration::from_secs(2)).await;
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

    /// The limit is the sandbox's own user namespace's (`user_namespaces(7)`):
    /// the host's stays as it is.
    #[cfg(target_os = "linux")]
    const FEW_WATCHES_ENV: &str = "AH_TEST_FEW_INOTIFY_WATCHES";

    /// The child of [`the_hub_does_with_the_few_watches_its_subscribers_need`].
    #[cfg(target_os = "linux")]
    // One thread: the hub runs only where this test waits, so that what
    // happens between two waits is before it all at once.
    #[tokio::test]
    async fn few_watches_sandbox_child() {
        let of_the_host = std::fs::read_to_string("/proc/self/uid_map")
            .is_ok_and(|map| map.split_whitespace().last() == Some("4294967295"));
        if std::env::var_os(FEW_WATCHES_ENV).is_none() || of_the_host {
            return;
        }
        let temp = tempfile::TempDir::new().expect("temp");
        let base = std::fs::canonicalize(temp.path()).expect("canonical");
        let home = base.join("home");
        let (root, sessions) = (home.join("projects"), home.join("sessions"));
        for other in 0..300 {
            std::fs::create_dir_all(root.join(format!("-other/{other}"))).expect("others");
        }
        for name in ["-a", "-b", "-d"] {
            std::fs::create_dir_all(root.join(name)).expect("project");
        }
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn_options(HubOptions {
            first_limit_pause: Duration::from_secs(2),
            ..HubOptions::default()
        });
        let mut a = hub
            .subscribe(subscription("a", &root, &sessions))
            .await
            .expect("the hub needs a watch for every directory of other projects");

        std::fs::create_dir_all(root.join("-c")).expect("project");
        let mut c = hub
            .subscribe(subscription("c", &root, &sessions))
            .await
            .expect("there are watches for c");

        let d = hub
            .subscribe(subscription("d", &root, &sessions))
            .await
            .expect("there are watches for d");
        drop(d);

        // Someone else takes every watch that is left.
        let taken = inotify::Inotify::init().expect("an inotify instance");
        let exhaust = || {
            (0..300).any(|other| {
                taken
                    .watches()
                    .add(
                        root.join(format!("-other/{other}")),
                        inotify::WatchMask::CREATE,
                    )
                    .is_err()
            })
        };
        assert!(exhaust(), "the sandbox has no watch limit");

        // `d` is gone: its watch goes to `c`, whose project grows.
        std::fs::create_dir(root.join("-c/one")).expect("grow");
        let _ = received(&mut c, Duration::from_secs(3)).await;
        std::fs::write(root.join("-c/one/one.jsonl"), "{}\n").expect("write");
        let nudged = received(&mut c, NUDGED_WITHIN).await;
        assert!(
            nudged.paths.iter().any(|(path, _)| path.ends_with("one.jsonl")),
            "c did not get the watch of one that is gone: {nudged:?}"
        );
        exhaust();

        // The same when the change, an update and then the departure all wait
        // for the hub's next turn.
        for round in 0..8 {
            let free = taken
                .watches()
                .add(
                    root.join(format!("-other/{round}")),
                    inotify::WatchMask::CREATE,
                )
                .expect("one of those taken");
            taken.watches().remove(free).expect("a watch for d");
            let d = hub
                .subscribe(subscription("d", &root, &sessions))
                .await
                .expect("there is a watch for d");
            std::fs::create_dir(root.join(format!("-c/round-{round}"))).expect("grow");
            // The runtime sees the change and wakes the hub, but this test is
            // polled first.
            tokio::task::yield_now().await;
            c.update(subscription("c", &root, &sessions));
            drop(d);
            let ended = tokio::time::timeout(Duration::from_millis(500), async {
                while c.next().await.is_some() {}
            })
            .await
            .is_ok();
            assert!(!ended, "c was ended for a watch d had left, round {round}");
        }

        // A newcomer that needs a directory above everyone's.
        let above = subscription("n", &base.join("none/projects"), &sessions);
        let refused = hub.subscribe(above).await;
        assert!(refused.is_err(), "there was a watch left");
        let refused = hub.subscribe(subscription("b", &root, &sessions)).await;
        let reason = refused.expect_err("there is no watch left for b");
        assert!(
            is_watch_limit(&reason) && reason.contains("fs.inotify.max_user_watches = 60"),
            "{reason}"
        );
        std::fs::write(root.join("-a/one.jsonl"), "{}\n").expect("write");
        let nudged = received(&mut a, NUDGED_WITHIN).await;
        assert!(
            nudged.paths.iter().any(|(path, _)| path.ends_with("one.jsonl")),
            "a lost its watch to b's refusal: {nudged:?}"
        );

        // `c`'s project grows by a directory there is no watch for: only its
        // subscription ends.
        std::fs::create_dir(root.join("-c/more")).expect("grow");
        let ended =
            tokio::time::timeout(NUDGED_WITHIN, async { while c.next().await.is_some() {} })
                .await
                .is_ok();
        assert!(
            ended,
            "c was not told that its new directory is not watched"
        );
        std::fs::write(root.join("-a/two.jsonl"), "{}\n").expect("write");
        let nudged = received(&mut a, NUDGED_WITHIN).await;
        assert!(
            nudged.paths.iter().any(|(path, _)| path.ends_with("two.jsonl")),
            "a lost its watch to c's growth: {nudged:?}"
        );

        // One that leaves and returns finds its watch kept. (It gets back
        // what it had: nothing is free.)
        assert!(exhaust(), "c's watches were not free");
        drop(a);
        let _a = hub
            .subscribe(subscription("a", &root, &sessions))
            .await
            .expect("a's directories are still watched");

        // The limit is not tried again before its pause, the second one now
        // and twice as long, is over.
        tokio::time::sleep(Duration::from_millis(4500)).await;
        assert!(hub.subscribe(subscription("b", &root, &sessions)).await.is_err());
        drop(taken);
        assert!(
            hub.subscribe(subscription("b", &root, &sessions)).await.is_err(),
            "the hub tried again at once"
        );
        // Once the pause is over: 8 s, or longer when a slow host met the
        // limit once more on the way here.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
        while let Err(reason) = hub.subscribe(subscription("b", &root, &sessions)).await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "there are watches again, and b is still refused: {reason}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        #[allow(clippy::disallowed_methods)] // The mark the parent test reads.
        {
            println!("few watches: checked");
        }
    }

    /// A user's inotify watches are limited, and a home's `projects` can hold
    /// more directories than are left. The hub watches what its subscribers
    /// ask for, so it serves them all the same; a newcomer no watch is left
    /// for is refused with that reason, alone, without a try at every
    /// request, and is served once there are watches again.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_hub_does_with_the_few_watches_its_subscribers_need() {
        use ah_process_output::ReliableOutput as _;
        let limited =
            |then: &str| {
                let mut command = std::process::Command::new("unshare");
                command.args(["--user", "--map-root-user", "--net", "--", "sh", "-c"]).arg(
                    format!("echo 60 > /proc/sys/user/max_inotify_watches && {then}"),
                );
                command
            };
        if !limited("true").reliable_output().is_ok_and(|output| output.status.success()) {
            ci_skip_tracker::skip_void!(
                "a user namespace with its own inotify limit is not available on this host"
            );
        }
        let output = limited("exec \"$0\" \"$@\"")
            .arg(std::env::current_exe().expect("this test binary"))
            .args([
                "few_watches_sandbox_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(FEW_WATCHES_ENV, "1")
            .reliable_output()
            .expect("run the sandbox child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("few watches: checked"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A directory that cannot be watched appears in one subscriber's
    /// project: that subscription ends, and the other one goes on.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_directory_that_cannot_be_watched_ends_only_its_own_subscription() {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let temp = tempfile::TempDir::new().expect("temp");
        let base = std::fs::canonicalize(temp.path()).expect("canonical");
        let (root, sessions) = (base.join("projects"), base.join("sessions"));
        for name in ["-a", "-b"] {
            std::fs::create_dir_all(root.join(name)).expect("project");
        }
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn();
        let mut a = hub.subscribe(subscription("a", &root, &sessions)).await.expect("subscribe");
        let mut b = hub.subscribe(subscription("b", &root, &sessions)).await.expect("subscribe");
        let locked = root.join("-a/locked");
        std::fs::DirBuilder::new()
            .mode(0o0)
            .create(&locked)
            .expect("a locked directory");
        let readable = std::fs::read_dir(&locked).is_ok();
        let ended =
            tokio::time::timeout(NUDGED_WITHIN, async { while a.next().await.is_some() {} })
                .await
                .is_ok();
        let _ = received(&mut b, Duration::from_secs(2)).await;
        std::fs::write(root.join("-b/one.jsonl"), "{}\n").expect("write");
        let nudged = received(&mut b, NUDGED_WITHIN).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
            .expect("unlock for the cleanup");
        if readable {
            ci_skip_tracker::skip_void!("this user may read every directory");
        }
        assert!(ended, "a was not told that it is not watched");
        assert!(
            nudged.paths.iter().any(|(path, _)| path.ends_with("one.jsonl")),
            "b lost its watch: {nudged:?}"
        );
    }

    /// A recorder waits 3 s for the daemon's answer. Where the first walk
    /// takes longer, it has given up when the watch is made: the watch is
    /// kept, so that the recorder's next attempt is answered at once, and not
    /// thrown away to be walked for again, too slowly, at every attempt.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_first_walk_is_kept_for_the_recorders_that_return() {
        let temp = tempfile::TempDir::new().expect("temp");
        let base = std::fs::canonicalize(temp.path()).expect("canonical");
        let (root, sessions) = (base.join("projects"), base.join("sessions"));
        std::fs::create_dir_all(root.join("-a")).expect("root");
        std::fs::create_dir_all(&sessions).expect("registry");
        let socket = base.join("tm.sock");
        // A runtime of its own, as the daemon is a process of its own: a walk
        // blocks a thread, which must not hold up the recorder's timers. It is
        // never dropped, which an asynchronous test may not do.
        let daemon_runtime: &tokio::runtime::Runtime = Box::leak(Box::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("the daemon's runtime"),
        ));
        let entered = daemon_runtime.enter();
        let mut listener = ah_ipc::IpcListener::bind(&socket).expect("bind");
        let hub = NativeWatchHub::spawn_options(HubOptions {
            walk_delay: Duration::from_secs(7),
            ..HubOptions::default()
        });
        let serving = hub.clone();
        let daemon = tokio::spawn(async move {
            while let Ok(mut stream) = listener.accept().await {
                let hub = serving.clone();
                tokio::spawn(async move {
                    if let Ok(TaskManagerMessage::RegisterNativeWatchSubscriber(first)) =
                        TaskManagerMessage::read_from(&mut stream).await
                    {
                        let _ = serve_native_watch_subscriber(&hub, stream, &first).await;
                    }
                });
            }
        });
        drop(entered);
        let mut recorder = DiscoveryWake::new(
            &[narrowed(&root, "-a")],
            std::slice::from_ref(&sessions),
            None,
            Arc::default(),
        );
        let first = recorder.subscribe_to_daemon(&socket, "a").await;
        assert!(
            first.is_err(),
            "the walk was not slower than the recorder waits"
        );
        // The walk is over, and the hub knows that no one waited for it.
        tokio::time::sleep(Duration::from_secs(7)).await;
        let second = recorder.subscribe_to_daemon(&socket, "a").await;
        assert_eq!(second, Ok(()), "the recorder that returned was not served");
        assert_eq!(
            hub.stats().watchers(),
            1,
            "the walk was thrown away and repeated"
        );
        let _ = recorder.take_changes();
        std::fs::write(root.join("-a/session.jsonl"), "{}\n").expect("write");
        recorder.changed_within(NUDGED_WITHIN).await;
        assert!(
            recorder.take_changes().paths.keys().any(|path| path.ends_with("session.jsonl")),
            "the kept watch does not report changes"
        );
        daemon.abort();
    }

    /// A recorder whose paths cannot be watched asks the daemon again and
    /// again. Refusing it leaves the other recorders' watch as it is: they
    /// stay subscribed, to the same watcher, and are still nudged.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_subscription_leaves_the_others_watched() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::TempDir::new().expect("temp");
        let base = std::fs::canonicalize(temp.path()).expect("canonical");
        let home = |name: &str| {
            let root = base.join(name).join("projects");
            let sessions = base.join(name).join("sessions");
            std::fs::create_dir_all(root.join(format!("-{name}"))).expect("root");
            std::fs::create_dir_all(&sessions).expect("registry");
            (root, sessions)
        };
        let (root, sessions) = home("good");
        let hub = NativeWatchHub::spawn();
        let mut good =
            hub.subscribe(subscription("good", &root, &sessions)).await.expect("subscribe");
        let (bad_root, bad_sessions) = home("bad");
        let mode = |mode| {
            std::fs::set_permissions(&bad_sessions, std::fs::Permissions::from_mode(mode))
                .expect("set the registry's mode");
        };
        mode(0o000);
        for _ in 0..3 {
            let refused = hub.subscribe(subscription("bad", &bad_root, &bad_sessions)).await;
            assert!(refused.is_err(), "the fixture can be watched (root?)");
        }
        mode(0o755);
        assert_eq!(
            hub.stats().watchers(),
            1,
            "the good one's watcher was replaced"
        );
        std::fs::write(root.join("-good/session.jsonl"), "{}\n").expect("write");
        let nudges = received(&mut good, NUDGED_WITHIN).await;
        assert!(
            nudges.paths.iter().any(|(path, _)| path.ends_with("session.jsonl")),
            "the good subscriber was dropped: {nudges:?}"
        );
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

    /// The hub watches each root and each side directory once: on Linux a
    /// root's project directories its subscribers name, unless one asks for
    /// all of it, and elsewhere the whole root whatever they narrow it to
    /// (their narrowing applies when changes are routed).
    #[test]
    fn the_hub_watches_each_root_once_and_no_more_than_asked_on_linux() {
        let root = PathBuf::from("/c/projects");
        let sessions = Path::new("/c/sessions");
        let a = || subscription("a", &root, sessions);
        let b = || subscription("b", &root, sessions);
        let (roots, side_dirs) = union([a(), b(), a()].into_iter());
        let expected = DiscoveryRoot {
            path: root.clone(),
            only: cfg!(target_os = "linux").then(|| vec!["-a".to_owned(), "-b".to_owned()]),
        };
        assert_eq!(roots, vec![expected]);
        assert_eq!(side_dirs, vec![PathBuf::from("/c/sessions")]);
        let all = || NativeWatchSubscription {
            session_id: "all".to_owned(),
            roots: vec![DiscoveryRoot::whole(root.clone())],
            side_dirs: Vec::new(),
        };
        for subscriptions in [[a(), all()], [all(), a()]] {
            let (roots, _) = union(subscriptions.into_iter());
            assert_eq!(roots, vec![DiscoveryRoot::whole(root.clone())]);
        }
    }

    /// A project directory moved away takes its watch with it. The one made
    /// in its place is watched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_project_directory_moved_away_and_made_again_is_watched() {
        let temp = tempfile::TempDir::new().expect("temp");
        let base = std::fs::canonicalize(temp.path()).expect("canonical");
        let (root, sessions) = (base.join("projects"), base.join("sessions"));
        std::fs::create_dir_all(root.join("-a")).expect("project");
        std::fs::create_dir_all(&sessions).expect("registry");
        let hub = NativeWatchHub::spawn();
        let mut a = hub.subscribe(subscription("a", &root, &sessions)).await.expect("subscribe");
        std::fs::rename(root.join("-a"), root.join("-a.bak")).expect("move away");
        std::fs::create_dir(root.join("-a")).expect("make again");
        let _ = received(&mut a, Duration::from_secs(3)).await;
        std::fs::write(root.join("-a/new.jsonl"), "{}\n").expect("write");
        let nudged = received(&mut a, NUDGED_WITHIN).await;
        assert!(
            nudged.paths.iter().any(|(path, _)| path.ends_with("new.jsonl")),
            "the new directory is not watched: {nudged:?}"
        );
    }
}
