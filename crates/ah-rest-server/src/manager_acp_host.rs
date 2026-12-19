// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's long-lived ACP agent host (`specs/Manager-Agent.md` § The
//! seed, "The long-lived ACP agent host (claude-code-acp, agy)";
//! `FM-AREQ37`): one ACP agent process holds the Manager's baseline, and
//! every evaluation is a fork of it made by the agent's own fork.
//!
//! - **One process, one baseline, one Manager session.** The process is
//!   started when a spawn first needs it ([`ManagerAcpAgentStarter`]; in
//!   production `ah agent start` in its long-lived ACP mode, which registers
//!   the Manager session). Its baseline is one ACP session: its first prompt
//!   is the seed's start and each later prompt one journal item, so it holds
//!   exactly the seed. A seed that no longer extends what the baseline was
//!   fed (a rolling restart, or a journal rewritten under it) ends the
//!   process and starts another, so a new baseline is a new Manager session,
//!   as the journal it holds starts over.
//! - **Forks through the agent's own fork** ([`ManagerAcpAgent::fork`]:
//!   claude-code-acp's `session/fork`, agy's `ForkConversation` then
//!   `session/load`). A fork is prompted with the event part; its reply is
//!   its turn.
//! - **The Manager session and its forks are sessions** (operator decision,
//!   2026-11-16). The feed turns are recorded in the Manager session, and
//!   each fork is a sub-session of it whose events are its own turn only
//!   ([`ManagerSessionRecorder`]), so the evaluation reads its reply from
//!   them as from any spawn's ([`crate::manager_session::turn_of`]).
//! - **Health.** A process that has exited, a feed or fork request that
//!   failed or timed out, or a fork turn that timed out retires the process:
//!   a feed or fork failure at once (the spawn fails), a fork turn's timeout
//!   at the next spawn, so the other forks still running are not cut off.
//!   The next spawn starts a new process and rebuilds the baseline from the
//!   seed it is handed, which is the whole prefix, so nothing else is saved.
//!   A retired process is stopped, and its Manager session ended, when the
//!   last of its forks ends: a rolling restart does not cut off the forks
//!   of the process it replaces either.
//! - **Bounded.** Every request other than a fork's turn (starting the
//!   process, opening, feeding and forking the baseline, registering it,
//!   closing a fork, stopping the process) is bounded by the feed limit,
//!   so a hung agent cannot stall the spawns or the shutdown waiting on it.
//!
//! Feeds and fork creation run under one lock, so the baseline never has a
//! turn in flight when it is forked (claude-code-acp refuses that); the
//! forks' own turns run outside it, so forks of agy run at once.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ah_manager_agent::spawn::ManagerSpawn;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::manager_proxy_fed::{FEED_TURN_TIMEOUT, FeedLedger};
use crate::manager_session::ManagerSessionHost;

/// How long a fork's turn may take before it fails. The scheduler cancels
/// an evaluation whose Manager has not replied within the claim lifetime
/// first; this bounds a turn whose evaluation was not cancelled.
pub const FORK_TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// One turn of an ACP session: the reply's text, the stop reason, and the
/// turn's `session/update` notifications' `update` objects, in order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpTurn {
    /// The agent's reply text.
    pub text: String,
    /// The `session/prompt` response's `stopReason`.
    pub stop_reason: Option<String>,
    /// The turn's updates, for the recorder.
    pub updates: Vec<serde_json::Value>,
}

/// The long-lived ACP agent process: an [`ah_agents::agent_fork::acp_host::AcpForkHost`]
/// in production, a scripted one in tests.
#[async_trait]
pub trait ManagerAcpAgent: Send + Sync {
    /// Open a new session, with the Manager's MCP servers fixed.
    async fn new_session(&self) -> anyhow::Result<String>;

    /// Run one prompt turn on `session`.
    async fn prompt(&self, session: &str, text: &str) -> anyhow::Result<AcpTurn>;

    /// Fork `baseline` at its latest completed turn into a new session,
    /// ready to be prompted (on the Manager's model, with its MCP servers
    /// fixed); returns the fork's session id.
    async fn fork(&self, baseline: &str) -> anyhow::Result<String>;

    /// Release the fork `session`. Called once its turn is over or its
    /// evaluation has ended; it must not fail loudly.
    async fn close(&self, session: &str);

    /// Whether the process still runs.
    fn is_alive(&self) -> bool;

    /// End the process.
    async fn shutdown(&self);
}

/// Tells the capture wrapper's feed stage which sessions of the process are
/// baselines, whose feed turns it answers, and which are forks of which
/// baseline, whose requests it forwards (`specs/Manager-Agent.md` § The
/// long-lived ACP agent host, "The proxy's side"; production:
/// `ah_domain_types::manager_feed::register_host_session` into the wrapper's
/// feed state directory). claude-code-acp has one; agy, whose feeds are real
/// model turns, has none.
#[async_trait]
pub trait HostSessionRegistry: Send + Sync {
    /// Register `conversation` as a baseline of the process whose Manager
    /// session is `manager_session`. Called after `session/new` and before the
    /// baseline's first prompt: a request sent before it is forwarded.
    async fn register_baseline(
        &self,
        manager_session: &str,
        conversation: &str,
    ) -> anyhow::Result<()>;

    /// Register `fork` as a fork of `baseline`, before the fork's first
    /// prompt, so the stage knows which baseline's cache the fork read.
    async fn register_fork(
        &self,
        manager_session: &str,
        fork: &str,
        baseline: &str,
    ) -> anyhow::Result<()>;
}

/// A started agent process and the Manager session its launch registered.
pub struct StartedAgent {
    /// The process.
    pub agent: Arc<dyn ManagerAcpAgent>,
    /// The Manager session: the session the baseline's turns are recorded
    /// in, and the parent of every fork.
    pub manager_session: String,
}

/// Starts the agent process: `ah agent start` in its long-lived ACP mode in
/// production, a scripted start in tests.
#[async_trait]
pub trait ManagerAcpAgentStarter: Send + Sync {
    /// Start a process.
    async fn start(&self) -> anyhow::Result<StartedAgent>;
}

/// Records the Manager session and its forks as sessions, and reads them
/// back: the server's session store in production, an in-memory one in
/// tests.
#[async_trait]
pub trait ManagerSessionRecorder: Send + Sync {
    /// Create the row of the Manager session `session` before its agent is
    /// launched: `ah agent start --session-id` reads the row, it does not
    /// make one. The default makes nothing, for a recorder whose sessions
    /// exist already (the tests' in-memory one registers them itself).
    async fn open_manager(&self, session: &str) -> anyhow::Result<()> {
        let _ = session;
        Ok(())
    }

    /// Open a sub-session of `manager_session` for the fork whose ACP
    /// session is `fork`, with the relation `fork`; returns its session id.
    async fn open_fork(&self, manager_session: &str, fork: &str) -> anyhow::Result<String>;

    /// Record `prompt` as the user turn starting in `session`.
    async fn record_prompt(&self, session: &str, prompt: &str) -> anyhow::Result<()>;

    /// Record `turn` in `session`, ending with the turn end the inbox and
    /// [`crate::manager_session::turn_of`] read as a reply.
    async fn record_turn(&self, session: &str, turn: &AcpTurn) -> anyhow::Result<()>;

    /// End `session` with `status`; it must not fail loudly.
    async fn close(&self, session: &str, status: SessionStatus);

    /// The events of `session`.
    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>>;

    /// `session`'s stored status.
    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>>;

    /// A live feed of `session`'s new events, when there is one.
    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>>;

    /// The server's time in Unix milliseconds, on the scheduler's clock.
    fn now_ms(&self) -> u64;
}
/// The running process and its baseline.
struct Running {
    /// Tells this process's forks from those of the processes before it.
    process: u64,
    agent: Arc<dyn ManagerAcpAgent>,
    manager_session: String,
    /// The baseline's ACP session.
    baseline: String,
    /// What the baseline was fed, in order: the seed's start, then each
    /// journal item.
    fed: Vec<String>,
    /// Cleared when a fork turn timed out: the process is retired at the
    /// next spawn.
    healthy: Arc<AtomicBool>,
    /// When the last feed turn ended, on the ledger's clock (0 before the
    /// first). The next feed's ledger check starts after it, so the
    /// previous feed's record is never taken for the next one's.
    last_feed_ms: u64,
}

/// A fork whose session the evaluation has not ended yet.
struct LiveFork {
    /// The process it is a fork of ([`Running::process`]).
    process: u64,
    agent: Arc<dyn ManagerAcpAgent>,
    /// Its ACP session.
    acp: String,
    /// Its turn.
    turn: tokio::task::JoinHandle<()>,
}

/// A process retired while forks of it still ran. It is stopped, and its
/// Manager session ended with `status`, when the last of them ends, so a
/// rolling restart or a timed-out fork does not cut the others off.
#[derive(Clone)]
struct Retiring {
    process: u64,
    agent: Arc<dyn ManagerAcpAgent>,
    manager_session: String,
    status: SessionStatus,
}

/// The live forks and the retired processes that still have forks, under
/// one lock, so that a fork's end and a process's retirement agree on
/// whether the process has forks left.
#[derive(Default)]
struct Live {
    forks: HashMap<String, LiveFork>,
    /// Forks being opened, by process: made, and the baseline's lock
    /// released, but not yet in `forks`. They keep their process as a live
    /// fork does.
    opening: HashMap<u64, usize>,
    retiring: Vec<Retiring>,
    /// Set by [`LongLivedAcpHost::shutdown`]: no fork is added after it.
    shut_down: bool,
    /// Retired processes taken by [`Live::take_unforked`] and still being
    /// stopped, which [`LongLivedAcpHost::shutdown`] waits for.
    stopping: usize,
}

impl Live {
    /// Take the retired processes none of whose forks is left, live or
    /// being opened.
    fn take_unforked(&mut self) -> Vec<Retiring> {
        let (forks, opening) = (&self.forks, &self.opening);
        let (done, kept): (Vec<Retiring>, Vec<Retiring>) =
            std::mem::take(&mut self.retiring).into_iter().partition(|retiring| {
                !opening.contains_key(&retiring.process)
                    && !forks.values().any(|fork| fork.process == retiring.process)
            });
        self.retiring = kept;
        self.stopping += done.len();
        done
    }

    /// A fork of `process` is being opened.
    fn open(&mut self, process: u64) {
        *self.opening.entry(process).or_insert(0) += 1;
    }

    /// A fork of `process` is no longer being opened: it is in `forks`, or
    /// it was given up.
    fn opened(&mut self, process: u64) {
        if let Some(count) = self.opening.get_mut(&process) {
            *count -= 1;
            if *count == 0 {
                self.opening.remove(&process);
            }
        }
    }
}

fn lock_live(live: &std::sync::Mutex<Live>) -> std::sync::MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Stop `agent`'s process, waiting at most `limit` for it.
async fn stop_agent(agent: &dyn ManagerAcpAgent, limit: Duration) {
    if tokio::time::timeout(limit, agent.shutdown()).await.is_err() {
        tracing::warn!("the Manager's ACP agent process did not stop within {limit:?}");
    }
}

/// Release a fork's ACP session, waiting at most `limit` for the agent.
async fn close_fork(agent: &dyn ManagerAcpAgent, acp: &str, limit: Duration) {
    if tokio::time::timeout(limit, agent.close(acp)).await.is_err() {
        tracing::warn!(%acp, "the Manager's ACP agent did not close a fork within {limit:?}");
    }
}

/// Stop a retired process and end its Manager session.
async fn stop_retired(retiring: Retiring, recorder: &dyn ManagerSessionRecorder, limit: Duration) {
    tracing::info!(
        manager_session = %retiring.manager_session,
        status = ?retiring.status,
        "ending the Manager's ACP agent process"
    );
    stop_agent(&*retiring.agent, limit).await;
    recorder.close(&retiring.manager_session, retiring.status).await;
}

/// Retired processes [`Live::take_unforked`] took, counted in
/// [`Live::stopping`] from the moment they were taken until each is
/// stopped, or until this is dropped: a stop whose caller is cancelled
/// does not hold [`LongLivedAcpHost::shutdown`] up, and the processes it
/// had not finished stopping go back to [`Live::retiring`] for the
/// shutdown to stop. Made right after `take_unforked`, before any await.
struct Taken {
    /// Not stopped yet, each still counted.
    done: Vec<Retiring>,
    live: Arc<std::sync::Mutex<Live>>,
    stopped: Arc<tokio::sync::Notify>,
}

impl Taken {
    fn new(
        done: Vec<Retiring>,
        live: &Arc<std::sync::Mutex<Live>>,
        stopped: &Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            done,
            live: live.clone(),
            stopped: stopped.clone(),
        }
    }
}

impl Drop for Taken {
    /// Uncount, and hand back the processes not stopped yet (a dropped
    /// caller), so a shutdown, or the next fork's end, stops them. One
    /// whose stop was cut short is stopped again; stopping is idempotent.
    fn drop(&mut self) {
        if !self.done.is_empty() {
            let mut live = lock_live(&self.live);
            live.stopping -= self.done.len();
            live.retiring.append(&mut self.done);
            drop(live);
            self.stopped.notify_waiters();
        }
    }
}

/// Stop the processes `taken` holds, uncounting each once it is stopped.
/// Each stays in `taken` while it is being stopped, so a cancelled stop
/// hands it back rather than losing it.
async fn stop_taken(mut taken: Taken, recorder: &dyn ManagerSessionRecorder, limit: Duration) {
    while let Some(retired) = taken.done.first().cloned() {
        stop_retired(retired, recorder, limit).await;
        taken.done.remove(0);
        lock_live(&taken.live).stopping -= 1;
        taken.stopped.notify_waiters();
    }
}

/// A fork made by [`LongLivedAcpHost::up_to_date_fork`], and the process
/// it is a fork of.
struct Made {
    process: u64,
    agent: Arc<dyn ManagerAcpAgent>,
    manager_session: String,
    /// The fork's ACP session.
    acp: String,
    healthy: Arc<AtomicBool>,
}

/// The long-lived ACP agent host.
pub struct LongLivedAcpHost {
    starter: Arc<dyn ManagerAcpAgentStarter>,
    recorder: Arc<dyn ManagerSessionRecorder>,
    /// Where the proxy records the feed turns it answered: claude-code-acp's
    /// feeds must be answered by the proxy; agy's are real model turns, and
    /// it has none.
    ledger: Option<Arc<dyn FeedLedger>>,
    /// Where baselines and forks are registered with the feed stage, for
    /// an agent whose feeds the proxy answers.
    registry: Option<Arc<dyn HostSessionRegistry>>,
    /// The limit on every request to the agent, its starter and the
    /// registry other than a fork's turn: each is made while spawns wait,
    /// so none may hang.
    feed_timeout: Duration,
    fork_timeout: Duration,
    next_process: AtomicU64,
    running: tokio::sync::Mutex<Option<Running>>,
    live: Arc<std::sync::Mutex<Live>>,
    /// Notified as retired processes finish stopping.
    stopped: Arc<tokio::sync::Notify>,
    /// Cancelled by [`Self::shutdown`] before it takes the baseline's lock,
    /// so a spawn holding it gives up instead of finishing its start, feeds
    /// and fork, each bounded by the feed limit, first.
    shutting_down: tokio_util::sync::CancellationToken,
}

impl LongLivedAcpHost {
    /// The host starting processes with `starter`, recording through
    /// `recorder`, and checking each feed in `ledger` when it is set.
    pub fn new(
        starter: Arc<dyn ManagerAcpAgentStarter>,
        recorder: Arc<dyn ManagerSessionRecorder>,
        ledger: Option<Arc<dyn FeedLedger>>,
    ) -> Self {
        Self {
            starter,
            recorder,
            ledger,
            registry: None,
            feed_timeout: FEED_TURN_TIMEOUT,
            fork_timeout: FORK_TURN_TIMEOUT,
            next_process: AtomicU64::new(0),
            running: tokio::sync::Mutex::new(None),
            live: Arc::new(std::sync::Mutex::new(Live::default())),
            stopped: Arc::new(tokio::sync::Notify::new()),
            shutting_down: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// This host registering its baselines and forks in `registry`.
    pub fn with_registry(mut self, registry: Arc<dyn HostSessionRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// This host with `feed` as the limit on a feed turn and on every other
    /// request but a fork's turn, and `fork` as the limit on a fork's turn.
    pub fn with_timeouts(mut self, feed: Duration, fork: Duration) -> Self {
        self.feed_timeout = feed;
        self.fork_timeout = fork;
        self
    }

    /// End every fork still running and every process: when the server
    /// stops and when the Manager is reinstalled. A spawn after it fails,
    /// and a spawn it overlaps does not leave a fork behind.
    pub async fn shutdown(&self) {
        // A spawn holding the baseline's lock gives up now: it fails, and
        // retires its process, rather than finishing its feeds first. Then
        // the lock is taken, so a later spawn sees the flag.
        self.shutting_down.cancel();
        let mut running = self.running.lock().await;
        let (forks, retiring) = {
            let mut live = lock_live(&self.live);
            live.shut_down = true;
            let forks: Vec<(String, LiveFork)> = live.forks.drain().collect();
            (forks, std::mem::take(&mut live.retiring))
        };
        for (session, fork) in forks {
            fork.turn.abort();
            let _ = fork.turn.await;
            close_fork(&*fork.agent, &fork.acp, self.feed_timeout).await;
            self.recorder.close(&session, SessionStatus::Cancelled).await;
        }
        for retired in retiring {
            stop_retired(retired, &*self.recorder, self.feed_timeout).await;
        }
        if let Some(old) = running.take() {
            stop_retired(
                Retiring {
                    process: old.process,
                    agent: old.agent,
                    manager_session: old.manager_session,
                    status: SessionStatus::Completed,
                },
                &*self.recorder,
                self.feed_timeout,
            )
            .await;
        }
        // A retired process its last fork's end is stopping now was taken
        // out of `retiring` before the drain above: wait for it, so no
        // process outlives the shutdown. Each stop is bounded.
        loop {
            let notified = self.stopped.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock_live(&self.live).stopping == 0 {
                break;
            }
            notified.await;
        }
        // A stop dropped while this waited handed its processes back.
        let late = std::mem::take(&mut lock_live(&self.live).retiring);
        for retired in late {
            stop_retired(retired, &*self.recorder, self.feed_timeout).await;
        }
    }

    /// Retire `old`'s process, ending its Manager session with `status`:
    /// now when it has no forks, else when the last of them ends.
    async fn retire(&self, old: Running, status: SessionStatus) {
        let done = {
            let mut live = lock_live(&self.live);
            live.retiring.push(Retiring {
                process: old.process,
                agent: old.agent,
                manager_session: old.manager_session,
                status,
            });
            Taken::new(live.take_unforked(), &self.live, &self.stopped)
        };
        stop_taken(done, &*self.recorder, self.feed_timeout).await;
    }

    /// Stop a process that never became [`Running`] and fail its session.
    async fn abandon(&self, started: StartedAgent) {
        stop_agent(&*started.agent, self.feed_timeout).await;
        self.recorder.close(&started.manager_session, SessionStatus::Failed).await;
    }

    /// Start a process and open its baseline.
    async fn start(&self) -> anyhow::Result<Running> {
        let started = tokio::time::timeout(self.feed_timeout, self.starter.start())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "the Manager's ACP agent process did not start within {:?}",
                    self.feed_timeout
                )
            })??;
        let opened = tokio::time::timeout(self.feed_timeout, started.agent.new_session()).await;
        let baseline = match opened {
            Ok(Ok(baseline)) => baseline,
            Ok(Err(error)) => {
                self.abandon(started).await;
                return Err(error.context("could not open the Manager's baseline session"));
            }
            Err(_) => {
                self.abandon(started).await;
                anyhow::bail!(
                    "the Manager's agent did not open its baseline session within {:?}",
                    self.feed_timeout
                );
            }
        };
        if let Some(registry) = &self.registry {
            // Before the first feed, which the stage answers only for a
            // registered baseline.
            let registered = tokio::time::timeout(
                self.feed_timeout,
                registry.register_baseline(&started.manager_session, &baseline),
            )
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "the registration did not end within {:?}",
                    self.feed_timeout
                ))
            });
            if let Err(error) = registered {
                self.abandon(started).await;
                return Err(error.context(
                    "could not register the Manager's baseline with the proxy's feed stage",
                ));
            }
        }
        Ok(Running {
            process: self.next_process.fetch_add(1, Ordering::SeqCst),
            agent: started.agent,
            manager_session: started.manager_session,
            baseline,
            fed: Vec::new(),
            healthy: Arc::new(AtomicBool::new(true)),
            last_feed_ms: 0,
        })
    }

    /// Feed `prompt` to the baseline as one turn, recorded in the Manager
    /// session, and check that the proxy answered it when there is a
    /// ledger.
    async fn feed(&self, running: &mut Running, prompt: &str) -> anyhow::Result<()> {
        // The ledger is read from `since_ms` on: wait out the millisecond
        // the previous feed ended in, whose record may carry it. Bounded,
        // in case the wall clock was set back.
        for _ in 0..50 {
            if wall_clock_ms() > running.last_feed_ms {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let session = &running.manager_session;
        self.recorder.record_prompt(session, prompt).await?;
        let since_ms = wall_clock_ms();
        let turn = tokio::time::timeout(
            self.feed_timeout,
            running.agent.prompt(&running.baseline, prompt),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "a feed turn of the Manager's baseline {} did not end within {:?}",
                running.baseline,
                self.feed_timeout
            )
        })?
        .map_err(|error| error.context("a feed turn of the Manager's baseline failed"))?;
        let ended_ms = wall_clock_ms();
        self.recorder.record_turn(session, &turn).await?;
        let answered = match &self.ledger {
            // The ledger reads a file: off the async runtime's threads.
            Some(ledger) => {
                let (ledger, session, baseline) =
                    (ledger.clone(), session.clone(), running.baseline.clone());
                tokio::task::spawn_blocking(move || ledger.answered(&session, &baseline, since_ms))
                    .await
                    .map_err(|error| anyhow::anyhow!("the feed ledger check panicked: {error}"))??
            }
            None => true,
        };
        if !answered {
            anyhow::bail!(
                "the proxy did not answer a feed turn of the Manager's baseline {}: it was \
                 forwarded to the model or refused",
                running.baseline
            );
        }
        running.last_feed_ms = ended_ms;
        Ok(())
    }

    /// Bring `current` up to `wanted`: keep it when it is healthy and what
    /// it was fed is the start of `wanted`, else retire it and start
    /// another; then feed what it lacks and fork it. Any failure retires
    /// the process.
    async fn up_to_date_fork(
        &self,
        current: &mut Option<Running>,
        wanted: &[&str],
    ) -> anyhow::Result<Made> {
        let keep = current.as_ref().is_some_and(|running| {
            running.healthy.load(Ordering::SeqCst)
                && running.agent.is_alive()
                && running.fed.len() <= wanted.len()
                && running.fed.iter().zip(wanted).all(|(fed, want)| fed == want)
        });
        if let Some(old) = if keep { None } else { current.take() } {
            let status = if old.agent.is_alive() && old.healthy.load(Ordering::SeqCst) {
                tracing::info!("the Manager's seed no longer extends its baseline; starting over");
                SessionStatus::Completed
            } else {
                SessionStatus::Failed
            };
            self.retire(old, status).await;
        }
        if current.is_none() {
            *current = Some(self.start().await?);
        }
        let running = current.as_mut().expect("a process runs");
        for prompt in &wanted[running.fed.len()..] {
            self.feed(running, prompt).await?;
            running.fed.push((*prompt).to_string());
        }
        let fork = tokio::time::timeout(self.feed_timeout, running.agent.fork(&running.baseline))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "the Manager's agent did not fork its baseline within {:?}",
                    self.feed_timeout
                )
            })?
            .map_err(|error| error.context("could not fork the Manager's baseline"))?;
        if let Some(registry) = &self.registry {
            // Optional to the stage: an unregistered fork is still
            // forwarded, and only its cache record is lost, which costs an
            // earlier warm call, not correctness.
            let registered = tokio::time::timeout(
                self.feed_timeout,
                registry.register_fork(&running.manager_session, &fork, &running.baseline),
            )
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "the registration did not end within {:?}",
                    self.feed_timeout
                ))
            });
            if let Err(error) = registered {
                tracing::warn!(%fork, "could not register a Manager fork with the feed stage: {error:#}");
            }
        }
        Ok(Made {
            process: running.process,
            agent: running.agent.clone(),
            manager_session: running.manager_session.clone(),
            acp: fork,
            healthy: running.healthy.clone(),
        })
    }

    /// Run the fork's turn in the background, recording it in `session`,
    /// once `go` fires: after the fork is registered, so a turn that fails
    /// at once finds it to remove.
    fn run_fork(
        &self,
        made: Made,
        session: String,
        prompt: String,
        go: tokio::sync::oneshot::Receiver<()>,
    ) -> LiveFork {
        let Made {
            process,
            agent,
            acp,
            healthy,
            ..
        } = made;
        let recorder = self.recorder.clone();
        let timeout = self.fork_timeout;
        let limit = self.feed_timeout;
        let live = self.live.clone();
        let stopped = self.stopped.clone();
        let (turn_agent, turn_acp, turn_session) = (agent.clone(), acp.clone(), session);
        let turn = tokio::spawn(async move {
            // A dropped sender means the spawn was abandoned: nothing runs.
            if go.await.is_err() {
                return;
            }
            let outcome = async {
                recorder.record_prompt(&turn_session, &prompt).await?;
                let turn = tokio::time::timeout(timeout, turn_agent.prompt(&turn_acp, &prompt))
                    .await
                    .map_err(|_| {
                        // Retired at the next spawn, not now: other forks
                        // of the process may still be running.
                        healthy.store(false, Ordering::SeqCst);
                        anyhow::anyhow!("the fork's turn did not end within {timeout:?}")
                    })??;
                recorder.record_turn(&turn_session, &turn).await
            }
            .await;
            let status = match outcome {
                Err(error) => {
                    tracing::warn!(session = %turn_session, "a Manager fork's turn failed: {error:#}");
                    // Ended now, so the evaluation reads the failure
                    // instead of waiting.
                    SessionStatus::Failed
                }
                Ok(()) => {
                    // The evaluation reads the reply and ends the fork
                    // (`end`, which aborts this task). One that has not
                    // within the feed limit has lost the fork: it is ended
                    // here, so it cannot keep a retired process running.
                    tokio::time::sleep(limit).await;
                    tracing::info!(
                        session = %turn_session,
                        "a Manager fork was not ended within {limit:?} of its turn; ending it"
                    );
                    SessionStatus::Completed
                }
            };
            release_fork(
                &live,
                &stopped,
                &*recorder,
                (&*turn_agent, &turn_acp, &turn_session),
                status,
                limit,
            )
            .await;
        });
        LiveFork {
            process,
            agent,
            acp,
            turn,
        }
    }
}

/// End the fork `session` (of `agent`, ACP session `acp`) from its own turn
/// task: remove it from the live forks, release its ACP session, end its
/// session with `status`, and stop the retired processes it was the last
/// fork of. Only when it is still registered: an evaluation that ended it
/// first has recorded its end, and the task is being aborted.
async fn release_fork(
    live: &Arc<std::sync::Mutex<Live>>,
    stopped: &Arc<tokio::sync::Notify>,
    recorder: &dyn ManagerSessionRecorder,
    (agent, acp, session): (&dyn ManagerAcpAgent, &str, &str),
    status: SessionStatus,
    limit: Duration,
) {
    let (removed, done) = {
        let mut guard = lock_live(live);
        let removed = guard.forks.remove(session);
        let done = if removed.is_some() {
            guard.take_unforked()
        } else {
            Vec::new()
        };
        (removed, Taken::new(done, live, stopped))
    };
    if removed.is_some() {
        close_fork(agent, acp, limit).await;
        recorder.close(session, status).await;
    }
    stop_taken(done, recorder, limit).await;
    // Holds the calling task's own handle: dropped last, it detaches.
    drop(removed);
}

/// The wall clock in Unix milliseconds, the clock the proxy stamps its
/// ledger records with.
fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[async_trait]
impl ManagerSessionHost for LongLivedAcpHost {
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String> {
        let wanted: Vec<&str> =
            std::iter::once(spawn.seed.start()).chain(spawn.seed.journal_items()).collect();
        let mut current = self.running.lock().await;
        if lock_live(&self.live).shut_down {
            anyhow::bail!("the Manager's ACP host was shut down");
        }
        // Given up when the host is shut down. A process started and not yet
        // made `Running` is then dropped, which kills its process group; its
        // Manager session row is ended as a leftover at the next install.
        let made = tokio::select! {
            made = self.up_to_date_fork(&mut current, &wanted) => made,
            () = self.shutting_down.cancelled() => {
                Err(anyhow::anyhow!("the Manager's ACP host was shut down"))
            }
        };
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                if let Some(old) = current.take() {
                    self.retire(old, SessionStatus::Failed).await;
                }
                return Err(error);
            }
        };
        // The fork exists: the baseline may be fed again. Counted first, so
        // a spawn that retires the process meanwhile does not stop it under
        // the fork.
        lock_live(&self.live).open(made.process);
        drop(current);
        let session = match self.recorder.open_fork(&made.manager_session, &made.acp).await {
            Ok(session) => session,
            Err(error) => {
                close_fork(&*made.agent, &made.acp, self.feed_timeout).await;
                let done = {
                    let mut live = lock_live(&self.live);
                    live.opened(made.process);
                    Taken::new(live.take_unforked(), &self.live, &self.stopped)
                };
                stop_taken(done, &*self.recorder, self.feed_timeout).await;
                return Err(error.context("could not record the Manager's fork as a session"));
            }
        };
        let process = made.process;
        let (go, ready) = tokio::sync::oneshot::channel();
        let fork = self.run_fork(made, session.clone(), spawn.event_part.clone(), ready);
        // Refused once shutdown has drained the forks, which it does under
        // this lock, so no fork outlives it.
        let refused = {
            let mut live = lock_live(&self.live);
            live.opened(process);
            if live.shut_down {
                Some(fork)
            } else {
                live.forks.insert(session.clone(), fork);
                None
            }
        };
        if let Some(fork) = refused {
            // The turn never starts: its task ends when `go` is dropped.
            drop(go);
            let _ = fork.turn.await;
            close_fork(&*fork.agent, &fork.acp, self.feed_timeout).await;
            self.recorder.close(&session, SessionStatus::Cancelled).await;
            anyhow::bail!("the Manager's ACP host was shut down");
        }
        // The receiver lives in the task, which is not aborted before it
        // is registered.
        let _ = go.send(());
        Ok(session)
    }

    /// End the fork: stop its turn if it is still running, release its ACP
    /// session, and end its session, `completed` once its turn ended and
    /// `cancelled` before. A fork whose turn failed was ended already.
    async fn end(&self, session: &str) {
        let (fork, done) = {
            let mut live = lock_live(&self.live);
            let Some(fork) = live.forks.remove(session) else {
                return;
            };
            (
                fork,
                Taken::new(live.take_unforked(), &self.live, &self.stopped),
            )
        };
        let LiveFork {
            agent, acp, turn, ..
        } = fork;
        turn.abort();
        // An aborted turn's error is expected; only its end is awaited.
        let _ = turn.await;
        close_fork(&*agent, &acp, self.feed_timeout).await;
        // Read from what was recorded, not from the task: an evaluation
        // ends its fork as soon as it reads the turn end, which may be
        // before the task that recorded it has returned.
        let replied = self
            .recorder
            .events(session)
            .await
            .map(|events| {
                matches!(
                    crate::inbox::WaitFold::of(&events).waiting().map(|waiting| waiting.kind),
                    Some(ah_inbox::InboxItemKind::EndedTurn)
                )
            })
            .unwrap_or(false);
        let status = if replied {
            SessionStatus::Completed
        } else {
            SessionStatus::Cancelled
        };
        self.recorder.close(session, status).await;
        // The process this fork kept alive, once retired, stops after the
        // fork's session is released.
        stop_taken(done, &*self.recorder, self.feed_timeout).await;
    }

    /// The fork session's own events: its prompt, its turn and its end. The
    /// history it inherits from the baseline is not replayed into them.
    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.recorder.events(session).await
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        self.recorder.status(session).await
    }

    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.recorder.subscribe(session).await
    }

    fn now_ms(&self) -> u64 {
        self.recorder.now_ms()
    }
}

#[cfg(test)]
#[path = "manager_acp_host_tests.rs"]
mod tests;
