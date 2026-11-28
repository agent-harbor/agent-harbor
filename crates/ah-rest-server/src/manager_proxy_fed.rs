// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy-fed baseline Manager mechanism for Claude Code
//! (`specs/Manager-Agent.md` § The seed, "the proxy-fed baseline host";
//! `FM-AREQ36`; the proxy's side is `specs/Active-Proxy.md` § Journal-feed
//! turns).
//!
//! One baseline conversation S holds the seed. It is started with the seed's
//! journal-free start ([`ah_manager_agent::seed::Seed::start`]) and then fed
//! each journal item as a turn of its own, which the session's capture proxy
//! answers itself with no model call, so S holds exactly the journal. Each
//! evaluation is a fork of S whose prompt is the event part, and whose
//! requests the proxy forwards: the provider reads the journal from its
//! cache, written once by the first fork that carried it.
//!
//! Every process is an ordinary task launched as the fresh spawn launches
//! one ([`ManagerLauncher`]), in the same fixed directory, `in_place`, on one
//! account, with the agent-entry setting `managerFeed` naming S and how the
//! launch joins it (start, resume, fork); the executor renders it as Claude
//! Code's own `--session-id S`, `--resume S`, `--resume S --fork-session
//! --session-id F`, where F is a new conversation id for each fork.
//! The starts and feeds are labelled [`FEED_ROLE`], so they are never inbox
//! items, and each is ended once its turn is answered.
//!
//! Feeds run one at a time: two processes resuming one conversation would
//! interleave its file. ☐ Open: a fork is launched under the same lock, but
//! the lock is released once its task exists, not once Claude Code has read
//! S, so the next spawn's feed may append to S while that fork reads it. A spawn first brings the baseline up to the seed it
//! was handed, then forks it. A seed whose start or fed items differ from
//! what S holds (a rolling restart, or a journal rewritten under it) starts
//! a new conversation. Any failure (a launch, a feed the proxy did not
//! answer, a fork) ends the baseline: the next spawn starts a new one, as
//! Claude Code refuses `--session-id S` once S exists.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::manager_feed_launch::{
    MANAGER_FORK_ROLE_ENV, ManagerFeedLaunch, ManagerFeedLaunchKind, ManagerLaunchConfig,
    SETTING_MANAGER_FEED,
};
use ah_manager_agent::spawn::ManagerSpawn;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::manager_session::{EVALUATION_ROLE, FEED_ROLE, ManagerSessionHost, Turn, turn_of};

/// How long one start or feed turn may take before the baseline is given
/// up. The proxy answers it without a model call, so it takes about as long
/// as Claude Code's start-up; a turn that takes far longer has stuck, and
/// every spawn waits behind it.
pub const FEED_TURN_TIMEOUT: Duration = Duration::from_secs(300);

/// The ledger record `kind` of a turn the proxy's feed stage answered
/// (`llm_api_proxy::manager_feed::FeedStage::record_answer`).
pub const FEED_LEDGER_KIND: &str = "manager_feed_turn";

/// What launches the Manager's sessions: the fresh spawn host in
/// production, a scripted stand-in in tests.
#[async_trait]
pub trait ManagerLauncher: ManagerSessionHost {
    /// Launch `prompt` as a Manager session labelled `role`, with
    /// `settings` on its agent entry, as a sub-agent session of `parent`
    /// when one is given; returns its session id.
    async fn launch(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> anyhow::Result<String>;
}

/// Where the proxy records the feed turns it answered.
pub trait FeedLedger: Send + Sync {
    /// Whether the proxy answered a feed turn of `conversation` in the ah
    /// session `session` at or after `since_ms` (Unix milliseconds): a
    /// ledger that also holds earlier sessions' records (a shared capture
    /// directory) must not answer for a feed it did not see.
    fn answered(&self, session: &str, conversation: &str, since_ms: u64) -> anyhow::Result<bool>;
}

/// The synthesized-turn ledger a local launch's capture wrapper writes, in
/// the session's capture directory
/// ([`ah_domain_types::capture_dir::session_out_dir`]).
///
/// ☐ Fleet mode keeps the ledger in the fleet proxy's capture-session
/// directory, which this does not read.
pub struct CaptureDirLedger {
    /// The launch's agent as its capture directory names it
    /// ([`ah_domain_types::AgentSoftware::cli_arg`]).
    agent: &'static str,
}

impl CaptureDirLedger {
    /// The ledger of a Claude Code launch (`--agent claude`): the proxy-fed
    /// baseline's.
    pub fn claude() -> Self {
        Self {
            agent: ah_domain_types::AgentSoftware::Claude.cli_arg(),
        }
    }

    /// The ledger of an `--agent acp` launch: the long-lived ACP host's,
    /// whose launch's session is the Manager session.
    pub fn acp() -> Self {
        Self {
            agent: ah_domain_types::AgentSoftware::Acp.cli_arg(),
        }
    }
}

impl FeedLedger for CaptureDirLedger {
    fn answered(&self, session: &str, conversation: &str, since_ms: u64) -> anyhow::Result<bool> {
        let path = ah_domain_types::capture_dir::session_out_dir(self.agent, session)
            .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                anyhow::bail!("cannot read the feed ledger {}: {error}", path.display())
            }
        };
        Ok(ledger_answers(&text, conversation, since_ms))
    }
}

/// Whether the ledger `text` (one JSON record per line) records a feed turn
/// of `conversation` at or after `since_ms` (its `at_ms`). A line that does
/// not parse is skipped: the ledger is appended to while it is read, so its
/// last line may be partial.
pub fn ledger_answers(text: &str, conversation: &str, since_ms: u64) -> bool {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|record| {
            record["kind"] == FEED_LEDGER_KIND
                && record["conversation"] == conversation
                && record["at_ms"].as_u64().is_some_and(|at| at >= since_ms)
        })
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

/// A baseline the server did not start: one `ah manager tui` seeded in the
/// operator's directory and registered with this server
/// (`POST /api/v1/manager/baseline`; `specs/Manager-Agent.md` § "The seed
/// script"). Its forks run with its launch configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedBaseline {
    /// S.
    pub conversation: String,
    /// S's feed-stage state directory, which its forks name too.
    pub state_dir: PathBuf,
    /// The directory, environment and system prompt file S runs with.
    pub launch_config: ManagerLaunchConfig,
}

/// The server's adopted baseline, shared by the registration route and the
/// default organization's proxy-fed host. Empty until one is registered.
#[derive(Debug, Clone, Default)]
pub struct AdoptedBaselineSlot(Arc<std::sync::Mutex<Option<AdoptedBaseline>>>);

impl AdoptedBaselineSlot {
    /// Adopt `baseline`, returning the one it replaces.
    pub fn adopt(&self, baseline: AdoptedBaseline) -> Option<AdoptedBaseline> {
        self.lock().replace(baseline)
    }

    /// The adopted baseline, if any.
    pub fn get(&self) -> Option<AdoptedBaseline> {
        self.lock().clone()
    }

    /// Let go of `conversation` if it is still the adopted one (a later
    /// registration is kept).
    pub fn let_go(&self, conversation: &str) {
        let mut slot = self.lock();
        if slot.as_ref().is_some_and(|adopted| adopted.conversation == conversation) {
            *slot = None;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<AdoptedBaseline>> {
        // A panic while holding it cannot leave a half-written value: the
        // only writes are whole replacements.
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The baseline conversation and what it holds.
struct Baseline {
    /// Its id, S.
    conversation: String,
    /// The feed stage's state directory, one per conversation.
    state_dir: PathBuf,
    /// The prompts it was fed, in order: the seed's start, then each
    /// journal item.
    fed: Vec<String>,
    /// The Manager session: the session of S's start (`--session-id S`),
    /// once it was launched. Every later feed and every fork of S is a
    /// sub-agent session of it (`specs/Manager-Agent.md` § Mechanism
    /// selection follows the session UI style), so the session list shows
    /// the Manager with its feeds and evaluations under it.
    manager_session: Option<String>,
}

/// The proxy-fed baseline mechanism for Claude Code launched directly. It
/// launches through Claude Code's own `--session-id`, `--resume` and
/// `--fork-session`, and reads Claude Code's capture directory; claude-code-acp,
/// which declares the same mechanism, launches over ACP and needs a host of
/// its own.
pub struct ProxyFedBaselineHost {
    launcher: Arc<dyn ManagerLauncher>,
    ledger: Arc<dyn FeedLedger>,
    /// The directory each conversation's feed-stage state directory is made
    /// under, absolute.
    state_root: PathBuf,
    /// The account every launch names, when one is configured
    /// (`manager.account`).
    account: Option<String>,
    /// How long a start or feed turn may take.
    feed_timeout: Duration,
    /// The current baseline; held while it is brought up to date and
    /// forked, so feeds run one at a time.
    baseline: tokio::sync::Mutex<Option<Baseline>>,
    /// A baseline launched from the command line, forked instead of the
    /// host's own while one is adopted.
    adopted: Option<AdoptedBaselineSlot>,
}

impl ProxyFedBaselineHost {
    /// The mechanism launching through `launcher`, checking each feed in
    /// `ledger`, keeping each conversation's feed-stage state under
    /// `state_root` (absolute), and naming `account` on every launch when it
    /// is set.
    pub fn new(
        launcher: Arc<dyn ManagerLauncher>,
        ledger: Arc<dyn FeedLedger>,
        state_root: PathBuf,
        account: Option<String>,
    ) -> anyhow::Result<Self> {
        if !state_root.is_absolute() {
            anyhow::bail!(
                "the Manager's feed state directory {} is not an absolute path",
                state_root.display()
            );
        }
        Ok(Self {
            launcher,
            ledger,
            state_root,
            account,
            feed_timeout: FEED_TURN_TIMEOUT,
            baseline: tokio::sync::Mutex::new(None),
            adopted: None,
        })
    }

    /// This host, forking the baseline in `slot` at events while one is
    /// adopted.
    pub fn with_adopted(mut self, slot: AdoptedBaselineSlot) -> Self {
        self.adopted = Some(slot);
        self
    }

    /// The agent-entry settings of an event's fork of `adopted`: a fork of
    /// its own conversation, in its launch configuration, told its part.
    fn adopted_fork_settings(
        &self,
        adopted: &AdoptedBaseline,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut launch_config = adopted.launch_config.clone();
        launch_config.env.insert(MANAGER_FORK_ROLE_ENV.to_string(), "event".to_string());
        let launch = ManagerFeedLaunch {
            conversation: adopted.conversation.clone(),
            launch: ManagerFeedLaunchKind::Fork,
            state_dir: adopted.state_dir.clone(),
            fork_conversation: Some(uuid::Uuid::new_v4().hyphenated().to_string()),
            launch_config: Some(launch_config),
        };
        let mut settings = serde_json::Map::new();
        settings.insert(SETTING_MANAGER_FEED.to_string(), launch.to_setting());
        if let Some(account) = &self.account {
            settings.insert("account".to_string(), account.clone().into());
        }
        settings
    }

    /// This host with `timeout` as the limit on a start or feed turn.
    pub fn with_feed_timeout(mut self, timeout: Duration) -> Self {
        self.feed_timeout = timeout;
        self
    }

    /// The agent-entry settings of a launch that joins `baseline` as
    /// `kind`.
    ///
    /// A fork is named a conversation of its own, `F`, a new UUID for each
    /// fork: Claude Code starts it with `--session-id F` beside
    /// `--fork-session`, so it writes its transcript as `F.jsonl`, which its
    /// recorder knows to follow before the fork starts
    /// (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
    /// rule 4, the fork exception). Without that, the fork's transcript opens
    /// with the baseline's copied history and its recorder follows nothing,
    /// so the Manager never reads the fork's reply.
    fn settings(
        &self,
        baseline: &Baseline,
        kind: ManagerFeedLaunchKind,
    ) -> serde_json::Map<String, serde_json::Value> {
        let launch = ManagerFeedLaunch {
            conversation: baseline.conversation.clone(),
            launch: kind,
            state_dir: baseline.state_dir.clone(),
            fork_conversation: (kind == ManagerFeedLaunchKind::Fork)
                .then(|| uuid::Uuid::new_v4().hyphenated().to_string()),
            // The host's own baselines run in its fixed directory with the
            // server's environment; a baseline launched from the command
            // line names its launch configuration.
            launch_config: None,
        };
        let mut settings = serde_json::Map::new();
        settings.insert(SETTING_MANAGER_FEED.to_string(), launch.to_setting());
        if let Some(account) = &self.account {
            settings.insert("account".to_string(), account.clone().into());
        }
        settings
    }

    /// A new baseline conversation, with its state directory made.
    fn new_baseline(&self) -> anyhow::Result<Baseline> {
        let conversation = uuid::Uuid::new_v4().hyphenated().to_string();
        let state_dir = self.state_root.join(&conversation);
        std::fs::create_dir_all(&state_dir).map_err(|error| {
            anyhow::anyhow!(
                "cannot create the Manager's feed state directory {}: {error}",
                state_dir.display()
            )
        })?;
        Ok(Baseline {
            conversation,
            state_dir,
            fed: Vec::new(),
            manager_session: None,
        })
    }

    /// Feed `prompt` to `baseline` as a start (its first) or a resume, wait
    /// for its turn, end its session, and check that the proxy answered it.
    async fn feed(&self, baseline: &mut Baseline, prompt: &str) -> anyhow::Result<()> {
        let kind = if baseline.fed.is_empty() {
            ManagerFeedLaunchKind::Start
        } else {
            ManagerFeedLaunchKind::Resume
        };
        let conversation = &baseline.conversation;
        let launched_ms = wall_clock_ms();
        let session = self
            .launcher
            .launch(
                prompt.to_string(),
                FEED_ROLE,
                self.settings(baseline, kind),
                baseline.manager_session.as_deref(),
            )
            .await?;
        // The start's session is the Manager session, even when its turn
        // then fails: it was launched, and is listed.
        if baseline.manager_session.is_none() {
            baseline.manager_session = Some(session.clone());
        }
        let turn =
            tokio::time::timeout(self.feed_timeout, turn_of(self.launcher.as_ref(), &session))
                .await;
        // A feed session that completed without parking and without text:
        // a native `--resume S` launch exits right after its turn, and as
        // S's transcript existed before the launch its recorder records no
        // text. Its answer is the proxy's ledger record, checked below, not
        // its reply. Read before it is ended, which may change its status.
        let completed = matches!(turn, Ok(Err(_)))
            && matches!(
                self.launcher.status(&session).await,
                Ok(Some(SessionStatus::Completed))
            );
        // Ended whatever happened: an answered feed has nothing more to
        // do, and a failed one ends its baseline.
        self.launcher.end(&session).await;
        match turn {
            Err(_) => anyhow::bail!(
                "the feed session {session} of the Manager's baseline {conversation} did not end \
                 its turn within {:?}",
                self.feed_timeout
            ),
            Ok(Err(_)) if completed => {}
            Ok(Err(error)) => anyhow::bail!(
                "the feed session {session} of the Manager's baseline {conversation} failed: \
                 {error}"
            ),
            Ok(Ok(Turn::Asked(kind))) => anyhow::bail!(
                "the feed session {session} of the Manager's baseline {conversation} asked the \
                 operator ({kind:?}) instead of being answered by the proxy"
            ),
            Ok(Ok(Turn::Replied(_))) => {}
        }
        if !self.ledger.answered(&session, conversation, launched_ms)? {
            anyhow::bail!(
                "the proxy did not answer the feed session {session} of the Manager's baseline \
                 {conversation}: its turn was forwarded to the model or refused"
            );
        }
        Ok(())
    }

    /// Bring the baseline up to `wanted` (the seed's start, then its journal
    /// items): keep the current one when what it was fed is the start of
    /// `wanted`, else start a new one; then feed it what it lacks.
    async fn bring_up_to_date(
        &self,
        current: &mut Option<Baseline>,
        wanted: &[&str],
    ) -> anyhow::Result<()> {
        let extends = current.as_ref().is_some_and(|baseline| {
            baseline.fed.len() <= wanted.len()
                && baseline.fed.iter().zip(wanted).all(|(fed, want)| fed == want)
        });
        if !extends {
            if let Some(old) = current.as_ref() {
                tracing::info!(
                    conversation = %old.conversation,
                    "the Manager's seed no longer extends its baseline; starting a new one"
                );
            }
            *current = Some(self.new_baseline()?);
        }
        let baseline = current.as_mut().expect("a baseline was just made");
        for prompt in &wanted[baseline.fed.len()..] {
            self.feed(baseline, prompt).await?;
            baseline.fed.push((*prompt).to_string());
        }
        Ok(())
    }
}

#[async_trait]
impl ManagerSessionHost for ProxyFedBaselineHost {
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String> {
        // A baseline seeded by `ah manager tui` already holds the Manager's
        // context: the event forks it directly. ☐ No journal items are fed to
        // it; the event part still carries the standing state and the
        // uncommitted entries, and a relaunch re-seeds.
        //
        // An adopted S whose state directory is gone (its launch ended and
        // was cleaned up) is let go, and so is one whose fork fails to
        // launch: the next event then runs on the host's own baseline rather
        // than failing until the server restarts (FM14 review, 2026-11-26).
        if let Some(slot) = &self.adopted {
            if let Some(adopted) = slot.get() {
                if adopted.state_dir.is_dir() {
                    let fork = self
                        .launcher
                        .launch(
                            spawn.event_part.clone(),
                            EVALUATION_ROLE,
                            self.adopted_fork_settings(&adopted),
                            None,
                        )
                        .await;
                    if fork.is_err() {
                        tracing::warn!(
                            conversation = %adopted.conversation,
                            "a fork of the adopted Manager baseline failed to launch; letting it go"
                        );
                        slot.let_go(&adopted.conversation);
                    }
                    return fork;
                }
                tracing::warn!(
                    conversation = %adopted.conversation,
                    state_dir = %adopted.state_dir.display(),
                    "the adopted Manager baseline's state directory is gone; letting it go"
                );
                slot.let_go(&adopted.conversation);
            }
        }
        let wanted: Vec<&str> =
            std::iter::once(spawn.seed.start()).chain(spawn.seed.journal_items()).collect();
        let mut current = self.baseline.lock().await;
        if let Err(error) = self.bring_up_to_date(&mut current, &wanted).await {
            *current = None;
            return Err(error);
        }
        let baseline = current.as_ref().expect("the baseline is up to date");
        let fork = self
            .launcher
            .launch(
                spawn.event_part.clone(),
                EVALUATION_ROLE,
                self.settings(baseline, ManagerFeedLaunchKind::Fork),
                baseline.manager_session.as_deref(),
            )
            .await;
        if fork.is_err() {
            *current = None;
        }
        fork
    }

    async fn end(&self, session: &str) {
        self.launcher.end(session).await;
    }

    /// A fork is a session of its own, launched through the launcher, so a
    /// further turn is delivered to it the way the launcher delivers one.
    async fn continue_turn(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        self.launcher.continue_turn(session, prompt).await
    }

    /// The fork session's own events. A fork must not replay the
    /// baseline's feed turns into them, or a fed turn's end would be read as
    /// the evaluation's reply. ☐ Assumed, not yet shown: that a
    /// `--resume S --fork-session` launch records only the turns it runs
    /// (the live end-to-end run checks it).
    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.launcher.events(session).await
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        self.launcher.status(session).await
    }

    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.launcher.subscribe(session).await
    }

    fn now_ms(&self) -> u64 {
        self.launcher.now_ms()
    }
}

#[cfg(test)]
#[path = "manager_proxy_fed_tests.rs"]
mod tests;
