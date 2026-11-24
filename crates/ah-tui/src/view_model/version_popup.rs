// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version popup's rows and the requests behind them
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ12, § Version popup and
//! § The version item).
//!
//! Three groups, each under a heading:
//!
//! 1. **Agent Harbor**: the version of the `ah` binary that draws the viewer,
//!    which that binary hands to the viewer ([`LocalVersion`], read from
//!    `ah --version`'s line by `crates/ah-cli/src/version.rs`); this crate
//!    never works it out itself, so a viewer no `ah` binary started reads
//!    `unknown`.
//! 2. **Hubs**: the rows of the running daemon's `GetServerConnections`
//!    control-socket request (`specs/Remote-Mode.md` §3.1), each with the
//!    `version` its `GET /api/v1/version` answers
//!    (`specs/REST-Service/API.md` § Health and Version).
//! 3. **Agentic software**: the agent CLI's version the session recorded at
//!    launch (the launcher's `--version` probe, `RecordArgs::agent_version`),
//!    and the model of the session's last main-conversation request. The
//!    live recorder reads the value its launch was given; the `.ahr` replay
//!    viewer reads the recording's `session_metadata` event
//!    (`crate::replay::recorded_agent`); the attach viewer reads the session
//!    record its server answers (`ah session attach`).
//!
//! A value no source gives reads [`UNKNOWN`], never a guess. In a replay the
//! popup opens with [`REPLAY_NOTE`].
//!
//! ## Requests
//!
//! Nothing is asked until the popup opens ([`VersionPopupModel::open`]).
//! Opening starts one task on the current Tokio runtime: it connects to the
//! daemon the PID file names (never starting one) and asks for its hub
//! connections, at most [`VERSION_REQUEST_TIMEOUT`] for the two together;
//! then it asks every listed hub for its version at once, each request at
//! most [`VERSION_REQUEST_TIMEOUT`], and writes each answer into the shared
//! state as it arrives, so the popup draws each hub's row the moment its
//! hub answers ([`VersionPopupModel::changed`] tells the viewer to redraw).
//! Each opening gets a state of its own and closing aborts the task
//! ([`VersionPopupModel::close`]): an answer to an earlier opening is never
//! drawn, and nothing is asked while the popup stays open or is closed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::AgentSoftware;
use ah_server::rpc::client::RunningDaemon;
use ah_server::server_pool::{ConnectionState, ServerConnectionStatus};

use crate::view_model::context_breakdown::SessionUsage;

/// What a value no source gives reads (SVSB-AREQ12).
pub const UNKNOWN: &str = "unknown";

/// What a hub's value (or the hubs' row) reads while its answer is awaited.
pub const CHECKING: &str = "checking\u{2026}";

/// The most time one request takes: the daemon's hub list (connecting and
/// asking together), and each hub's `GET /api/v1/version`
/// (§ Version popup: "at most 5 seconds each").
pub const VERSION_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The most characters of a hub's reported version shown; a longer one is
/// cut with `…`.
pub const MAX_REPORTED_VERSION_CHARS: usize = 64;

/// The most bytes of a hub's `GET /api/v1/version` answer read: the
/// documented answer (`specs/REST-Service/API.md` § Health and Version) is a
/// few hundred bytes, and a hub is not trusted to bound what it sends, so a
/// longer body is not a version answer and is not read further.
pub const MAX_VERSION_ANSWER_BYTES: usize = 64 * 1024;

/// The group headings, in order.
pub const AGENT_HARBOR_HEADING: &str = "Agent Harbor";
pub const HUBS_HEADING: &str = "Hubs";
pub const AGENTIC_SOFTWARE_HEADING: &str = "Agentic software";

/// The local row's label.
pub const THIS_MACHINE_LABEL: &str = "This machine";

/// The notes of the hubs group without hub rows.
pub const NO_DAEMON_NOTE: &str = "no daemon is running, so no hub is connected";
pub const NO_HUB_NOTE: &str = "no hub is connected";
pub const DAEMON_DID_NOT_ANSWER_NOTE: &str = "the daemon did not answer";

/// The note a replay's popup opens with, above the `Agent Harbor` heading
/// (§ Version popup, "In a replay").
pub const REPLAY_NOTE: &str = "Agent and model: as recorded. Agent Harbor and hubs: now.";

/// What joins the parts of a hub's note: its URL, its connection state and
/// the reason its version is unknown.
pub const NOTE_SEPARATOR: &str = " \u{b7} ";

/// The version of the `ah` binary that draws the viewer, as `ah --version`
/// prints it (`crates/ah-cli/src/version.rs`, `long_version_string`): the
/// version, then its build details in parentheses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVersion {
    /// The first word after `ah`: `0.6.17`, or
    /// `0.6.17-dev+a1b2c3d.status-bar` for a development build.
    pub version: String,
    /// The rest of the line without the parentheses
    /// (`debug, 2026-11-15, channel dev, checkout 0123456789ab`); `None` when
    /// the line has none.
    pub details: Option<String>,
}

impl LocalVersion {
    /// Read `ah --version`'s line after `ah ` (`long_version_string`'s
    /// value): `0.6.17-dev+a1b2.main (debug, 2026-11-15, channel dev)`.
    pub fn from_version_line(line: &str) -> Self {
        let line = line.trim();
        match line.split_once(' ') {
            Some((version, rest)) => {
                let rest = rest.trim();
                let details = rest
                    .strip_prefix('(')
                    .and_then(|inner| inner.strip_suffix(')'))
                    .unwrap_or(rest)
                    .trim();
                Self {
                    version: version.to_string(),
                    details: (!details.is_empty()).then(|| details.to_string()),
                }
            }
            None => Self {
                version: line.to_string(),
                details: None,
            },
        }
    }

    /// The version without its SemVer build metadata (the `+` and what
    /// follows it, <https://semver.org/#spec-item-10>): what the leader-mode
    /// row's version item shows (§ The version item).
    pub fn without_build_metadata(&self) -> &str {
        version_without_build_metadata(&self.version)
    }
}

/// `version` without its SemVer build metadata: `0.6.17-dev` for
/// `0.6.17-dev+a1b2c3d.status-bar`.
pub fn version_without_build_metadata(version: &str) -> &str {
    version.split_once('+').map_or(version, |(base, _)| base)
}

/// Why a hub's version is unknown: the reason its note gives after the URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubVersionFailure {
    /// Refused, unreachable or out of time.
    NoAnswer,
    /// The hub answered with this status, not `2xx`.
    Http(u16),
    /// A body without a non-empty string `version`.
    NotAVersionAnswer,
}

impl HubVersionFailure {
    /// The reason in words.
    pub fn reason(self) -> String {
        match self {
            Self::NoAnswer => "no answer".to_string(),
            Self::Http(status) => format!("HTTP {status}"),
            Self::NotAVersionAnswer => "not a version answer".to_string(),
        }
    }
}

/// A hub's version as the popup knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubVersion {
    /// Its answer is awaited.
    Checking,
    /// The `version` it reported, its control characters removed and cut to
    /// [`MAX_REPORTED_VERSION_CHARS`].
    Reported(String),
    /// No version, and why.
    Unknown(HubVersionFailure),
}

/// One hub the daemon keeps a connection to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRow {
    /// Its catalog name (`[servers.<name>]`).
    pub name: String,
    /// Its base URL, as the daemon reports it (without userinfo).
    pub url: String,
    /// Its connection state when it is not `online`.
    pub state: Option<&'static str>,
    /// Its version.
    pub version: HubVersion,
}

impl HubRow {
    fn from_status(status: &ServerConnectionStatus) -> Self {
        Self {
            name: status.name.clone(),
            url: status.url.clone(),
            state: match status.state {
                ConnectionState::Online => None,
                ConnectionState::Connecting => Some("connecting"),
                ConnectionState::Offline => Some("offline"),
                ConnectionState::LoginRequired => Some("login required"),
            },
            version: HubVersion::Checking,
        }
    }
}

/// The hubs group as the popup knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HubsState {
    #[default]
    /// Nothing was asked: the popup is not open in a view that asks (the
    /// replay viewer's popup content). Reads as the daemon not answering.
    NotAsked,
    /// The daemon's list is awaited.
    Checking,
    /// No daemon is running.
    NoDaemon,
    /// The daemon did not answer the request: its socket refused the
    /// connection, it answered an error, or it took longer than
    /// [`VERSION_REQUEST_TIMEOUT`].
    DaemonDidNotAnswer,
    /// The daemon's rows, in its order; empty when it has no enabled server.
    Hubs(Vec<HubRow>),
}

/// The values the viewer's launch knows: everything but the hubs, which are
/// asked when the popup opens.
#[derive(Debug, Clone, Default)]
pub struct VersionSources {
    /// The local version, handed to the viewer by the `ah` binary that runs
    /// it; `None` when no `ah` binary did.
    pub local: Option<LocalVersion>,
    /// The PID file of the daemon whose hubs are listed; `None` for this
    /// process's daemon (`ah_server::paths::resolve_active_pid_file_path`).
    pub daemon_pid_file: Option<PathBuf>,
    /// The session's third-party agent, when the launch names it.
    pub agent_software: Option<AgentSoftware>,
    /// The agent CLI's version the launch recorded (the launcher's
    /// `--version` probe); a stand-in or `None` reads [`UNKNOWN`].
    pub agent_version: Option<String>,
    /// The agent's record is still awaited (the attach viewer asks its
    /// server for the session record in the background): the agent row's
    /// value reads [`CHECKING`] whatever `agent_version` says.
    pub agent_pending: bool,
    /// The viewer shows a recording (the `.ahr` replay viewer): the popup's
    /// first row is [`REPLAY_NOTE`], since its agent and model rows are the
    /// recording's while its Agent Harbor and hub rows are the versions in
    /// use now (§ Version popup, "In a replay").
    pub replay: bool,
}

/// The version popup's state in a viewer: its sources and its requests. See
/// the module documentation.
#[derive(Debug, Default)]
pub struct VersionPopupModel {
    sources: VersionSources,
    hubs: Arc<Mutex<HubsState>>,
    changed: Arc<AtomicBool>,
    /// How many times the popup asked: a test reads it to show that nothing
    /// is asked while the popup stays open or is closed.
    asks: Arc<AtomicUsize>,
    task: Option<tokio::task::AbortHandle>,
}

impl Drop for VersionPopupModel {
    fn drop(&mut self) {
        self.close();
    }
}

impl VersionPopupModel {
    /// A model over `sources`.
    pub fn new(sources: VersionSources) -> Self {
        Self {
            sources,
            hubs: Arc::default(),
            changed: Arc::default(),
            asks: Arc::default(),
            task: None,
        }
    }

    /// The sources the rows read.
    pub fn sources(&self) -> &VersionSources {
        &self.sources
    }

    /// Replace the sources (the recorder sets them once its launch is
    /// known).
    pub fn set_sources(&mut self, sources: VersionSources) {
        self.sources = sources;
    }

    /// The local version, if the `ah` binary handed one.
    pub fn local(&self) -> Option<&LocalVersion> {
        self.sources.local.as_ref()
    }

    /// The version item's version (§ The version item): the local version
    /// without its build metadata, [`UNKNOWN`] without one.
    pub fn item_version(&self) -> String {
        self.local().map_or(UNKNOWN, LocalVersion::without_build_metadata).to_string()
    }

    /// How many times the popup's opening asked the daemon.
    pub fn asks(&self) -> usize {
        self.asks.load(Ordering::Acquire)
    }

    /// Whether an answer arrived since the last call: a redraw is due.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// The hubs group as it stands now.
    pub fn hubs(&self) -> HubsState {
        self.hubs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The popup opened: ask the daemon for its hubs and every hub for its
    /// version, on a state of this opening's own. Without a Tokio runtime to
    /// ask on, the daemon reads as not answering.
    pub fn open(&mut self) {
        self.close();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.hubs = Arc::new(Mutex::new(HubsState::DaemonDidNotAnswer));
            return;
        };
        let hubs = Arc::new(Mutex::new(HubsState::Checking));
        self.hubs = Arc::clone(&hubs);
        self.asks.fetch_add(1, Ordering::AcqRel);
        let pid_file = self
            .sources
            .daemon_pid_file
            .clone()
            .unwrap_or_else(ah_server::paths::resolve_active_pid_file_path);
        let changed = Arc::clone(&self.changed);
        let task = handle.spawn(ask_hubs(pid_file, hubs, changed));
        self.task = Some(task.abort_handle());
    }

    /// The popup closed: whatever it still awaits is not asked for any more.
    pub fn close(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    /// The popup's rows, in the order of § Version popup, with `usage` the
    /// view's usage source (the model of its last main request).
    pub fn rows(&self, usage: &SessionUsage) -> Vec<VersionRow> {
        let mut rows = Vec::new();
        if self.sources.replay {
            rows.push(VersionRow::Note(REPLAY_NOTE.to_string()));
        }
        rows.push(VersionRow::Heading(AGENT_HARBOR_HEADING.to_string()));
        match self.local() {
            Some(local) => {
                rows.push(VersionRow::figure(THIS_MACHINE_LABEL, &local.version));
                if let Some(details) = &local.details {
                    rows.push(VersionRow::Note(details.clone()));
                }
            }
            None => rows.push(VersionRow::figure(THIS_MACHINE_LABEL, UNKNOWN)),
        }

        rows.push(VersionRow::Heading(HUBS_HEADING.to_string()));
        match self.hubs() {
            HubsState::Checking => rows.push(VersionRow::figure(HUBS_HEADING, CHECKING)),
            HubsState::NoDaemon => rows.push(VersionRow::Note(NO_DAEMON_NOTE.to_string())),
            HubsState::NotAsked | HubsState::DaemonDidNotAnswer => {
                rows.push(VersionRow::figure(HUBS_HEADING, UNKNOWN));
                rows.push(VersionRow::Note(DAEMON_DID_NOT_ANSWER_NOTE.to_string()));
            }
            HubsState::Hubs(hubs) if hubs.is_empty() => {
                rows.push(VersionRow::Note(NO_HUB_NOTE.to_string()));
            }
            HubsState::Hubs(hubs) => {
                for hub in hubs {
                    let (value, reason) = match &hub.version {
                        HubVersion::Checking => (CHECKING.to_string(), None),
                        HubVersion::Reported(version) => (version.clone(), None),
                        HubVersion::Unknown(failure) => (UNKNOWN.to_string(), Some(failure)),
                    };
                    rows.push(VersionRow::figure(&hub.name, &value));
                    let mut note = vec![hub.url.clone()];
                    note.extend(hub.state.map(str::to_string));
                    note.extend(reason.map(|failure| failure.reason()));
                    rows.push(VersionRow::Note(note.join(NOTE_SEPARATOR)));
                }
            }
        }

        rows.push(VersionRow::Heading(AGENTIC_SOFTWARE_HEADING.to_string()));
        let agent_label = self.sources.agent_software.map_or("Agent", |agent| agent.display_name());
        let agent_version = if self.sources.agent_pending {
            CHECKING
        } else {
            self.sources
                .agent_version
                .as_deref()
                .and_then(ah_rest_api_contract::reported_agent_detail)
                .unwrap_or(UNKNOWN)
        };
        rows.push(VersionRow::figure(agent_label, agent_version));
        rows.push(VersionRow::figure("Model", &last_main_model(usage)));
        rows
    }
}

/// The model of the session's last main-conversation request, as its usage
/// record names it (the request `N% ctx` measures); [`UNKNOWN`] before one
/// completed and in a view with no usage source.
fn last_main_model(usage: &SessionUsage) -> String {
    if !usage.attached() {
        return UNKNOWN.to_string();
    }
    usage
        .breakdown()
        .occupancy
        .as_ref()
        .map(|occupancy| occupancy.model.trim())
        .filter(|model| !model.is_empty())
        .unwrap_or(UNKNOWN)
        .to_string()
}

/// One row of the version popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionRow {
    /// A group's heading.
    Heading(String),
    /// A label and its value, right-aligned.
    Figure { label: String, value: String },
    /// A note under the row before it, muted.
    Note(String),
}

impl VersionRow {
    fn figure(label: &str, value: &str) -> Self {
        Self::Figure {
            label: label.to_string(),
            value: value.to_string(),
        }
    }
}

/// The daemon's hub list, then every hub's version at once, written into
/// `hubs` as each answer arrives.
async fn ask_hubs(pid_file: PathBuf, hubs: Arc<Mutex<HubsState>>, changed: Arc<AtomicBool>) {
    let set = |state: HubsState| {
        *hubs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
        changed.store(true, Ordering::Release);
    };
    let listed = tokio::time::timeout(VERSION_REQUEST_TIMEOUT, list_hubs(pid_file))
        .await
        .unwrap_or(HubsState::DaemonDidNotAnswer);
    let urls: Vec<String> = match &listed {
        HubsState::Hubs(rows) => rows.iter().map(|row| row.url.clone()).collect(),
        _ => Vec::new(),
    };
    set(listed);
    if urls.is_empty() {
        return;
    }
    // One client per hub: each hub's catalog entry may name its own CA
    // (`ca_cert_file`), which a client shared by every hub could not trust for
    // that hub alone. No redirect is followed: the popup asks only the URLs
    // the daemon lists, and a redirect answer is its `HTTP <status>`.
    let requests = urls.into_iter().enumerate().map(|(index, url)| {
        let (hubs, changed) = (Arc::clone(&hubs), Arc::clone(&changed));
        async move {
            let version = probe_hub_version(&url).await;
            let mut guard = hubs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let HubsState::Hubs(rows) = &mut *guard {
                if let Some(row) = rows.get_mut(index) {
                    row.version = version;
                }
            }
            drop(guard);
            changed.store(true, Ordering::Release);
        }
    });
    futures::future::join_all(requests).await;
}

/// The daemon's hub connections, or why there are none.
async fn list_hubs(pid_file: PathBuf) -> HubsState {
    match ah_server::rpc::client::connect_running_daemon(&pid_file).await {
        RunningDaemon::NotRunning => HubsState::NoDaemon,
        RunningDaemon::Unreachable(error) => {
            tracing::debug!(%error, "version popup: the daemon's control socket does not answer");
            HubsState::DaemonDidNotAnswer
        }
        RunningDaemon::Connected(mut stream) => {
            match ah_server::rpc::client::server_connections_on_stream(&mut stream).await {
                Ok(rows) => HubsState::Hubs(rows.iter().map(HubRow::from_status).collect()),
                Err(error) => {
                    tracing::debug!(%error, "version popup: the daemon did not list its hubs");
                    HubsState::DaemonDidNotAnswer
                }
            }
        }
    }
}

/// The URL of the version endpoint of the hub at `base_url`.
pub fn version_endpoint(base_url: &str) -> String {
    format!("{}/api/v1/version", base_url.trim_end_matches('/'))
}

/// Ask one hub for its version with a client of its own: the hub's catalog
/// entry may name a CA (`ca_cert_file`), trusted for that hub alone through
/// [`ah_rest_client::trust`], which a client shared by every hub could not do.
/// No redirect is followed: the popup asks only the URLs the daemon lists, and
/// a redirect answer is its `HTTP <status>`.
pub async fn probe_hub_version(base_url: &str) -> HubVersion {
    match ah_rest_client::trust::client_builder(base_url)
        .timeout(VERSION_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => hub_version(&client, base_url).await,
        Err(error) => {
            tracing::warn!(%error, "version popup: cannot build an HTTP client");
            HubVersion::Unknown(HubVersionFailure::NoAnswer)
        }
    }
}

/// Ask the hub at `base_url` for its version: `GET /api/v1/version`, which
/// needs no credential, at most [`VERSION_REQUEST_TIMEOUT`] in all.
pub async fn hub_version(client: &reqwest::Client, base_url: &str) -> HubVersion {
    let endpoint = version_endpoint(base_url);
    let asked = async {
        let response = match client.get(&endpoint).send().await {
            Ok(response) => response,
            Err(error) => {
                tracing::debug!(%error, %endpoint, "version popup: no answer");
                return HubVersion::Unknown(HubVersionFailure::NoAnswer);
            }
        };
        let status = response.status();
        if !status.is_success() {
            return HubVersion::Unknown(HubVersionFailure::Http(status.as_u16()));
        }
        match bounded_body(response).await {
            Ok(Some(body)) => reported_version(&body),
            Ok(None) => HubVersion::Unknown(HubVersionFailure::NotAVersionAnswer),
            Err(error) => {
                // The body did not arrive whole: the hub did not answer.
                tracing::debug!(%error, %endpoint, "version popup: the answer was cut off");
                HubVersion::Unknown(HubVersionFailure::NoAnswer)
            }
        }
    };
    tokio::time::timeout(VERSION_REQUEST_TIMEOUT, asked)
        .await
        .unwrap_or(HubVersion::Unknown(HubVersionFailure::NoAnswer))
}

/// `response`'s body, read chunk by chunk and given up as soon as it passes
/// [`MAX_VERSION_ANSWER_BYTES`] (`Ok(None)`), so a hostile or broken hub
/// cannot make the viewer buffer an unbounded answer.
async fn bounded_body(mut response: reqwest::Response) -> reqwest::Result<Option<Vec<u8>>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_VERSION_ANSWER_BYTES as u64)
    {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_VERSION_ANSWER_BYTES {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// The version a `GET /api/v1/version` body reports: its `version` string
/// with control characters and escape sequences removed, at most
/// [`MAX_REPORTED_VERSION_CHARS`] characters (a longer one cut with `…`);
/// "not a version answer" for a body without a non-empty string `version`.
pub fn reported_version(body: &[u8]) -> HubVersion {
    let version = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("version").and_then(|v| v.as_str()).map(str::to_string));
    let Some(version) = version else {
        return HubVersion::Unknown(HubVersionFailure::NotAVersionAnswer);
    };
    let clean: String = crate::view::text_utils::sanitize_single_line(&version, None)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return HubVersion::Unknown(HubVersionFailure::NotAVersionAnswer);
    }
    if clean.chars().count() <= MAX_REPORTED_VERSION_CHARS {
        return HubVersion::Reported(clean.to_string());
    }
    let mut cut: String = clean.chars().take(MAX_REPORTED_VERSION_CHARS - 1).collect();
    cut.push('\u{2026}');
    HubVersion::Reported(cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ah --version`'s line: the version, then its details without the
    /// parentheses (§ Version popup, group 1).
    #[test]
    fn the_local_version_is_read_from_the_version_line() {
        let local = LocalVersion::from_version_line(
            "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev, checkout 0123456789ab)",
        );
        assert_eq!(local.version, "0.6.17-dev+a1b2c3d.status-bar");
        assert_eq!(
            local.details.as_deref(),
            Some("debug, 2026-11-15, channel dev, checkout 0123456789ab")
        );
        assert_eq!(local.without_build_metadata(), "0.6.17-dev");
        let release = LocalVersion::from_version_line("0.6.17 (channel release)");
        assert_eq!(release.version, "0.6.17");
        assert_eq!(release.details.as_deref(), Some("channel release"));
        assert_eq!(release.without_build_metadata(), "0.6.17");
        let bare = LocalVersion::from_version_line("0.6.17");
        assert_eq!(bare.details, None);
    }

    /// A reported version is cleaned and cut; a body without a string
    /// `version` is not a version answer.
    #[test]
    fn a_reported_version_is_cleaned_and_bounded() {
        assert_eq!(
            reported_version(br#"{"version":"0.6.17","build_info":{}}"#),
            HubVersion::Reported("0.6.17".to_string())
        );
        assert_eq!(
            reported_version(b"{\"version\":\"0.6\\u001b[31m.17\\u0007\"}"),
            HubVersion::Reported("0.6.17".to_string())
        );
        let long = "9".repeat(100);
        let HubVersion::Reported(cut) =
            reported_version(format!(r#"{{"version":"{long}"}}"#).as_bytes())
        else {
            panic!("a long version is still a version");
        };
        assert_eq!(cut.chars().count(), MAX_REPORTED_VERSION_CHARS);
        assert!(cut.ends_with('\u{2026}'));
        for body in [
            &br#"{"version":17}"#[..],
            br#"{"name":"hub"}"#,
            br#"{"version":"  "}"#,
            b"<html>not json</html>",
        ] {
            assert_eq!(
                reported_version(body),
                HubVersion::Unknown(HubVersionFailure::NotAVersionAnswer),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    /// A body up to [`MAX_VERSION_ANSWER_BYTES`] is read whole; a longer one
    /// is given up, whether or not it declares its length.
    #[tokio::test]
    async fn an_answer_longer_than_the_bound_is_not_read() {
        fn response(body: Vec<u8>, declared: bool) -> reqwest::Response {
            let mut builder = axum::http::Response::builder();
            if declared {
                builder = builder.header("content-length", body.len());
            }
            reqwest::Response::from(builder.body(reqwest::Body::from(body)).expect("response"))
        }
        let fits = vec![b' '; MAX_VERSION_ANSWER_BYTES];
        assert_eq!(
            bounded_body(response(fits.clone(), true)).await.expect("read"),
            Some(fits.clone())
        );
        assert_eq!(
            bounded_body(response(fits.clone(), false)).await.expect("read"),
            Some(fits)
        );
        let over = vec![b' '; MAX_VERSION_ANSWER_BYTES + 1];
        assert_eq!(
            bounded_body(response(over.clone(), true)).await.expect("read"),
            None
        );
        assert_eq!(
            bounded_body(response(over, false)).await.expect("read"),
            None
        );
    }

    #[test]
    fn the_version_endpoint_is_under_the_base_url() {
        assert_eq!(
            version_endpoint("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080/api/v1/version"
        );
        assert_eq!(
            version_endpoint("https://hub.example.com"),
            "https://hub.example.com/api/v1/version"
        );
    }
}
