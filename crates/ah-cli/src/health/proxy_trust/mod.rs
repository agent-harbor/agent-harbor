// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **proxy trust** checks of `ah health` and the repair command
//! `ah health fix-proxy-trust` (RLP-AREQ2, RLP-AREQ3, RLP-AREQ4).
//!
//! Normative text: `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key
//! custody (what each check means and what the repair does) and
//! `specs/CLI/repo.md` § ah health and § ah health fix-proxy-trust (the
//! interface, the JSON shape and the exit codes).
//!
//! The module is split so that everything but the OS calls runs, and is
//! tested, on every host:
//!
//! - this file: the state of each proxy CA ([`CaState`], read by [`inspect`])
//!   and the check `ah health` reports for it ([`CaCheck`]);
//! - [`record`]: the CAs Agent Harbor itself added to the system trust
//!   settings, so a stale one can be found and only Agent Harbor's own are
//!   ever removed;
//! - [`system_trust`]: the system trust settings behind a trait
//!   ([`system_trust::SystemTrust`]); the macOS implementation reads them
//!   through `ah-macos-keychain` and changes them with `security` under
//!   administrator rights;
//! - [`repair`]: the plan of changes, the explain-then-confirm conversation
//!   and their execution, over a [`ProxyTrustContext`] and a
//!   [`repair::Conversation`] that tests replace with fakes;
//! - [`production`]: the context of this device and the CLI entry points;
//! - `test_seam` (debug builds only): the fakes the CLI tests point the
//!   command at.
//!
//! No key material is ever printed: a check carries fingerprints, paths and
//! storage kinds only.

pub mod production;
pub mod record;
pub mod repair;
#[cfg(test)]
mod report_tests;
pub mod system_trust;
#[cfg(debug_assertions)]
pub mod test_seam;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_proxy_ca_custody::{
    BuildPartition, CA_KEY_CREDENTIAL_NAME, CaKeyStore, CaKeyStoreError, CustodyPlatform,
    FIX_PROXY_TRUST_COMMAND, KeyAccess, SystemdCredential,
};
use llm_api_proxy::device_ca::{device_ca_dir, device_ca_state, platform_uses_device_ca};
use llm_api_proxy::remote::ca;
use llm_api_proxy::remote::{CaStateDir, CredentialEvidence, KeyLocation};
use serde::Serialize;

pub use production::{FixProxyTrustArgs, collect_for_health, run_fix_proxy_trust};
use system_trust::{SystemTrust, TrustState};

/// Which proxy CA an entry is about (`ca` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaRole {
    /// The local capture proxy's device CA (macOS).
    Local,
    /// The remote proxy's CA of the configured `[llm-proxy]` server.
    Remote,
    /// The CA of a `serve-remote --state-dir` on this host.
    ServeRemote,
}

impl CaRole {
    /// The role in a sentence.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Local => "the local proxy's device CA",
            Self::Remote => "the remote proxy's CA",
            Self::ServeRemote => "the serve-remote CA",
        }
    }
}

/// Where an entry's private key is (`key_storage` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyStorage {
    /// In the OS secret store only.
    OsStore,
    /// In the systemd credential `agent-harbor.llm-proxy-ca-key` only
    /// (decision Q62; a serve-remote CA on a headless Linux host).
    SystemdCredential,
    /// In a key file (alone, or still beside a copy in the store or the
    /// systemd credential).
    File,
    /// Nowhere.
    Missing,
    /// This device holds no key for the CA (the remote proxy's CA).
    None,
}

/// One entry of the **Proxy trust** section (`proxy_trust` in
/// `ah health --json`; `checks` in `fix-proxy-trust --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaCheck {
    /// Which CA.
    pub ca: CaRole,
    /// Its fingerprint (lowercase hex SHA-256 of the DER), when there is a
    /// certificate.
    pub sha256: Option<String>,
    /// Whether it carries the name constraints a proxy CA must; `None` when
    /// there is no certificate.
    pub name_constrained: Option<bool>,
    /// Where its private key is.
    pub key_storage: KeyStorage,
    /// Whether the system trust settings trust it for SSL (macOS); `None`
    /// where trust is per process (Linux) or not needed (serve-remote).
    pub trusted: Option<bool>,
    /// A CA Agent Harbor trusted earlier that is no longer current.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// A remote proxy CA Agent Harbor trusted earlier whose currency cannot
    /// be told, because the server's CA report is unavailable: why
    /// (decision Q105). Its trust is kept. Not a problem: the entry passes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_unavailable: Option<String>,
    /// What is wrong; empty when the entry passes.
    pub problems: Vec<String>,
}

impl CaCheck {
    /// Whether the entry passes.
    pub fn passes(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Everything known about one proxy CA, from which its [`CaCheck`] and the
/// repair plan are derived.
#[derive(Debug, Clone)]
pub struct CaState {
    /// Which CA.
    pub role: CaRole,
    /// The state directory (local, serve-remote).
    pub dir: Option<PathBuf>,
    /// The certificate, PEM.
    pub cert_pem: Option<String>,
    /// Its fingerprint.
    pub sha256: Option<String>,
    /// `Ok` when name-constrained as a proxy CA must be; the reason
    /// otherwise.
    pub name_constrained: Option<Result<(), String>>,
    /// Where the key is (`None`: this device holds none, the remote CA).
    pub key: Option<KeyLocation>,
    /// Why the OS store could not be asked.
    pub store_problem: Option<CaKeyStoreError>,
    /// Who may read the stored key.
    pub access: Option<KeyAccess>,
    /// Why this build cannot read the stored key without a dialog, as a
    /// launch reads it (decision Q108); the device CA only.
    pub key_unreadable: Option<String>,
    /// The Keychain partition this build creates items in, when it cannot
    /// read the key ([`Self::key_unreadable`]): whether re-creating the item
    /// ends the per-upgrade approval (a team-signed build) or not.
    pub build_partition: Option<BuildPartition>,
    /// Why the key is believed to be in the systemd credential (Q62).
    pub credential: Option<CredentialEvidence>,
    /// What is wrong with the systemd credential this process can see.
    pub credential_problem: Option<String>,
    /// The SSL trust setting (macOS, local and remote only).
    pub trust: Option<Result<TrustState, String>>,
    /// Agent Harbor trusted this CA earlier and it is no longer current.
    pub stale: bool,
    /// Agent Harbor trusted this remote CA earlier, and whether it is still
    /// current cannot be told: why the server's CA report is unavailable
    /// (decision Q105).
    pub report_unavailable: Option<String>,
    /// The server's report names another CA than the configured `ca-sha256`
    /// pin: the problem to report. Never a removal (decision Q105).
    pub report_refused: Option<String>,
    /// The directory or certificate could not be read.
    pub inspect_error: Option<String>,
}

impl CaState {
    fn empty(role: CaRole, dir: Option<PathBuf>) -> Self {
        Self {
            role,
            dir,
            cert_pem: None,
            sha256: None,
            name_constrained: None,
            key: None,
            store_problem: None,
            access: None,
            key_unreadable: None,
            build_partition: None,
            credential: None,
            credential_problem: None,
            trust: None,
            stale: false,
            report_unavailable: None,
            report_refused: None,
            inspect_error: None,
        }
    }

    /// The key file path of this entry's state directory.
    pub fn key_file(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(llm_api_proxy::remote::state::CA_KEY_FILE))
    }

    /// Whether the OS store is missing on this host altogether.
    pub fn store_unavailable(&self) -> bool {
        self.store_problem.as_ref().is_some_and(CaKeyStoreError::is_unavailable)
    }

    /// The `ah health` entry.
    pub fn check(&self, store_name: &str) -> CaCheck {
        let mut problems = Vec::new();
        if let Some(error) = &self.inspect_error {
            problems.push(error.clone());
        }
        if let Some(refusal) = &self.report_refused {
            problems.push(refusal.clone());
        }
        if self.stale {
            problems.push(
                "Agent Harbor trusted this CA earlier and it is no longer current".to_string(),
            );
        } else if self.cert_pem.is_none() && self.inspect_error.is_none() {
            problems.push(match self.role {
                CaRole::Local => "there is no device CA for the local proxy".to_string(),
                CaRole::Remote => {
                    "the remote proxy's CA has not been fetched and verified on this device yet"
                        .to_string()
                }
                CaRole::ServeRemote => format!(
                    "{} holds no CA certificate",
                    self.dir
                        .as_deref()
                        .map(Path::display)
                        .map(|d| d.to_string())
                        .unwrap_or_default()
                ),
            });
        }
        if let Some(Err(reason)) = &self.name_constrained {
            problems.push(format!(
                "the CA does not carry the required name constraints: {reason}"
            ));
        }
        let key_file = self.key_file().map(|path| path.display().to_string()).unwrap_or_default();
        let key_storage = match self.key {
            // A CA this device would hold the key of, but no certificate yet.
            None if self.role != CaRole::Remote && !self.stale => KeyStorage::Missing,
            None => KeyStorage::None,
            Some(KeyLocation::OsStore) => KeyStorage::OsStore,
            Some(KeyLocation::SystemdCredential) => KeyStorage::SystemdCredential,
            Some(
                KeyLocation::File
                | KeyLocation::OsStoreAndFile
                | KeyLocation::SystemdCredentialAndFile,
            ) => KeyStorage::File,
            Some(KeyLocation::Missing) => KeyStorage::Missing,
        };
        if !self.stale && self.cert_pem.is_some() {
            match self.key {
                // The cause names whether this build links no Secret Service
                // or the host has none (decision Q52).
                Some(KeyLocation::File) if self.store_unavailable() => problems.push(format!(
                    "the private key is kept in {key_file}, which any process of this user can \
                     read, because the OS secret store is not available ({}); on a headless \
                     Linux host, keep it in the encrypted systemd credential \
                     {CA_KEY_CREDENTIAL_NAME} instead (decision Q62)",
                    self.store_problem.as_ref().map(ToString::to_string).unwrap_or_default()
                )),
                Some(KeyLocation::File) => problems.push(format!(
                    "the private key is kept in {key_file}, which any process of this user can \
                     read, instead of in {store_name}"
                )),
                Some(KeyLocation::OsStoreAndFile) => problems.push(format!(
                    "the private key is in {store_name}, and a copy remains in {key_file}"
                )),
                Some(KeyLocation::SystemdCredentialAndFile) => problems.push(format!(
                    "the private key is in the systemd credential {CA_KEY_CREDENTIAL_NAME}, and \
                     a copy remains in {key_file}, which any process of this user can read"
                )),
                Some(KeyLocation::Missing) => problems.push(match &self.store_problem {
                    Some(error) => format!(
                        "the private key is not in {key_file}, and the OS secret store could not \
                         be asked: {error}"
                    ),
                    None => "the private key is missing: it is neither in the OS secret store \
                             nor in a key file"
                        .to_string(),
                }),
                Some(KeyLocation::OsStore | KeyLocation::SystemdCredential) | None => {}
            }
            if let Some(problem) = &self.credential_problem {
                problems.push(problem.clone());
            }
            if let Some(problem) = self.access.as_ref().and_then(KeyAccess::problem) {
                problems.push(problem);
            }
            if let Some(error) = &self.key_unreadable {
                problems.push(key_unreadable_problem(error, self.build_partition.as_ref()));
            }
            if let (Some(KeyLocation::OsStore), Some(error)) = (self.key, &self.store_problem) {
                problems.push(format!("the OS secret store could not be asked: {error}"));
            }
        }
        let trusted = match &self.trust {
            None => None,
            Some(Ok(state)) => Some(*state == TrustState::Trusted),
            Some(Err(_)) => Some(false),
        };
        if !self.stale {
            match &self.trust {
                Some(Ok(TrustState::NotTrusted)) if self.cert_pem.is_some() => problems.push(
                    "the CA is not trusted for SSL in the system trust settings, so agents that \
                     verify only against them (Go agents such as agy) refuse the proxy"
                        .to_string(),
                ),
                Some(Ok(TrustState::Denied)) => problems.push(
                    "the CA is explicitly distrusted in the system trust settings".to_string(),
                ),
                Some(Err(error)) => {
                    problems.push(format!(
                        "the system trust settings could not be read: {error}"
                    ));
                }
                _ => {}
            }
        }
        CaCheck {
            ca: self.role,
            sha256: self.sha256.clone(),
            name_constrained: self.name_constrained.as_ref().map(Result::is_ok),
            key_storage,
            trusted,
            stale: self.stale,
            report_unavailable: self.report_unavailable.clone(),
            problems,
        }
    }
}

/// The source of the remote proxy's CA certificate on an enrolled device.
#[async_trait::async_trait]
pub trait RemoteCaSource: Send + Sync {
    /// The proxy's origin, for messages.
    fn proxy_url(&self) -> String;

    /// The verified certificate cached by an earlier launch (PEM), without
    /// any network access; `None` when none is cached.
    fn cached(&self) -> Option<String>;

    /// The certificate fetched and verified now against the server's
    /// fingerprint report and the name constraints a device accepts (PEM).
    async fn verified(&self) -> Result<String, String>;

    /// The server's CA report, asked now (decision Q105). Contacts only the
    /// server and changes nothing. A source that cannot ask a server answers
    /// unavailable.
    async fn ca_report(&self) -> ServerCaReport {
        ServerCaReport::Unavailable("this source has no server to ask".to_string())
    }
}

/// The server's CA report as the proxy trust checks read it (decision Q105,
/// `specs/Remote-LLM-Proxy-Trust.md` § The server's CA report is
/// unavailable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCaReport {
    /// A valid report: the fingerprint of the remote proxy's current CA.
    Current(String),
    /// No valid report could be obtained: why.
    Unavailable(String),
    /// The server reports `reported`, which the configured `ca-sha256` pin
    /// `pinned` refuses (Q14). Either the pin is out of date or the server is
    /// not the one the pin was taken from, so the report cannot say which CA
    /// is current. Unlike [`Self::Unavailable`] it is a problem: launches
    /// through the remote proxy are refused while it lasts.
    PinRefused {
        /// The configured pin.
        pinned: String,
        /// The fingerprint the server reports.
        reported: String,
    },
}

/// What the evidence says about a remote CA Agent Harbor trusted earlier
/// that is not the device's cached CA.
enum Currency {
    /// A valid report names another CA: it was replaced.
    Replaced,
    /// A valid report names this CA: it is current.
    Current,
    /// No valid report: unknown, and why.
    Unknown(String),
    /// The configured pin refuses the report: unknown, and a problem.
    PinRefused {
        /// Why the currency is unknown.
        reason: String,
        /// The problem the entry reports.
        problem: String,
    },
}

/// What the proxy trust checks and the repair run against.
#[derive(Clone)]
pub struct ProxyTrustContext {
    /// The host's key-storage policy family.
    pub platform: CustodyPlatform,
    /// The OS secret store of proxy CA keys.
    pub key_store: Arc<dyn CaKeyStore>,
    /// The same store as a launch reads it: never with a dialog (decision
    /// Q108). The device CA check reads its key through it.
    pub launch_key_store: Arc<dyn CaKeyStore>,
    /// The system trust settings (macOS); `None` where trust is per process.
    pub system_trust: Option<Arc<dyn SystemTrust>>,
    /// The LLM proxy state directory (`$XDG_STATE_HOME/agent-harbor/llm-proxy`):
    /// the device CA and the trust record live under it.
    pub state_dir: PathBuf,
    /// The configured `[llm-proxy]` server's CA, when remote mode is
    /// configured.
    pub remote: Option<Arc<dyn RemoteCaSource>>,
    /// `--proxy-state-dir`: a `serve-remote` state directory on this host.
    pub serve_remote_dir: Option<PathBuf>,
    /// The CA key credential of the unit this command runs in, when it runs
    /// with a `$CREDENTIALS_DIRECTORY` (decision Q62). Otherwise only
    /// `serve-remote`'s own record (`ca-key-source.json`) tells that its key
    /// is in a credential.
    pub systemd_credential: Option<SystemdCredential>,
}

impl ProxyTrustContext {
    /// The device CA directory.
    pub fn device_ca_dir(&self) -> PathBuf {
        device_ca_dir(&self.state_dir)
    }

    /// The device CA state directory, keyed in the OS store.
    pub fn device_ca(&self) -> CaStateDir {
        device_ca_state(self.device_ca_dir(), self.key_store.clone())
    }

    /// The serve-remote state directory, keyed in the OS store with the
    /// platform's file fallback.
    pub fn serve_remote(&self) -> Option<CaStateDir> {
        self.serve_remote_dir.as_ref().map(|dir| {
            CaStateDir::new(dir)
                .with_key_store(
                    self.key_store.clone(),
                    self.platform.allows_key_file_fallback(),
                )
                .with_systemd_credential(self.systemd_credential.clone())
        })
    }

    /// The trust record path.
    pub fn record_path(&self) -> PathBuf {
        record::TrustRecord::path_in(&self.state_dir)
    }
}

/// Why there is no report when no remote proxy can be asked about.
const NO_REMOTE_PROXY: &str = "no remote LLM proxy is configured, or the server that vouches for \
                               it cannot be resolved from the configuration";

/// Read the state of every proxy CA of this device: the device CA (on a
/// platform that has one), the remote proxy's CA (when `[llm-proxy]` is
/// configured), the serve-remote CA (with `--proxy-state-dir`) and every
/// stale CA Agent Harbor trusted earlier. Shows no dialog and asks no
/// server. The only key it reads is the device CA's, as a launch reads it
/// (with no dialog, through [`ProxyTrustContext::launch_key_store`],
/// decision Q108), to tell whether this build may use it. A remote CA Agent
/// Harbor trusted earlier is judged against the CA this device last
/// verified against the server's report (its cache), as [`inspect_with`]
/// describes.
pub fn inspect(ctx: &ProxyTrustContext) -> Vec<CaState> {
    inspect_with(ctx, None)
}

/// [`inspect`], judging each remote CA Agent Harbor trusted earlier, other
/// than the device's cached one, by `report` (decision Q105):
///
/// - a valid report naming another CA marks it stale, so the repair offers
///   to remove its trust;
/// - a valid report naming it means it is current: it is not listed;
/// - an unavailable report leaves it as it is: listed with
///   [`CaState::report_unavailable`], never stale.
///
/// Without `report` (`ah health`, which asks no server) the CA the device
/// last verified against the server's report stands in for a valid report;
/// with none cached, or no remote proxy configured, the report is
/// unavailable. A local or serve-remote CA Agent Harbor trusted earlier is
/// stale whenever it is not current, as the device decides that itself.
pub fn inspect_with(ctx: &ProxyTrustContext, report: Option<&ServerCaReport>) -> Vec<CaState> {
    let mut states = Vec::new();
    if platform_uses_device_ca(ctx.platform) {
        let mut state = custody_state(CaRole::Local, &ctx.device_ca(), Some(&[]));
        state.key_unreadable = launch_read_problem(ctx, &state);
        if state.key_unreadable.is_some() {
            state.build_partition = Some(ctx.launch_key_store.build_partition());
        }
        state.trust = trust_of(ctx, state.cert_pem.as_deref());
        states.push(state);
    }
    if let Some(remote) = &ctx.remote {
        let mut state = CaState::empty(CaRole::Remote, None);
        if let Some(pem) = remote.cached() {
            match ca::inspect(&pem) {
                Ok(inspected) => {
                    state.sha256 = Some(inspected.sha256.clone());
                    state.name_constrained = Some(name_constraints_of(&inspected, None));
                    state.cert_pem = Some(pem);
                }
                Err(error) => {
                    state.inspect_error = Some(format!(
                        "the cached CA of {} does not parse: {error}",
                        remote.proxy_url()
                    ));
                }
            }
        }
        state.trust = trust_of(ctx, state.cert_pem.as_deref());
        states.push(state);
    }
    if let Some(serve_remote) = ctx.serve_remote() {
        states.push(custody_state(CaRole::ServeRemote, &serve_remote, None));
    }
    if let Some(trust) = &ctx.system_trust {
        let current: Vec<String> = states.iter().filter_map(|state| state.sha256.clone()).collect();
        let remote_report = match report {
            Some(report) => report.clone(),
            None => last_verified_report(ctx, &states),
        };
        let record = record::TrustRecord::load(&ctx.record_path()).unwrap_or_default();
        for entry in record.entries() {
            if current.contains(&entry.sha256) {
                continue;
            }
            let Ok(der) = pem_to_der(&entry.cert_pem) else {
                continue;
            };
            // Only a stale CA that is still trusted needs anything done.
            if matches!(trust.state(&der), Ok(TrustState::Trusted)) {
                let mut state = CaState::empty(entry.role, None);
                state.sha256 = Some(entry.sha256.clone());
                state.cert_pem = Some(entry.cert_pem.clone());
                state.trust = Some(Ok(TrustState::Trusted));
                if entry.role == CaRole::Remote {
                    match currency(&entry.sha256, &remote_report) {
                        Currency::Replaced => state.stale = true,
                        Currency::Current => continue,
                        Currency::Unknown(reason) => state.report_unavailable = Some(reason),
                        Currency::PinRefused { reason, problem } => {
                            state.report_unavailable = Some(reason);
                            state.report_refused = Some(problem);
                        }
                    }
                } else {
                    state.stale = true;
                }
                states.push(state);
            }
        }
    }
    states
}

/// What `report` says about the remote CA `sha256` (decision Q105).
fn currency(sha256: &str, report: &ServerCaReport) -> Currency {
    match report {
        ServerCaReport::Current(current) if current == sha256 => Currency::Current,
        ServerCaReport::Current(_) => Currency::Replaced,
        ServerCaReport::Unavailable(reason) => Currency::Unknown(reason.clone()),
        ServerCaReport::PinRefused { pinned, reported } => Currency::PinRefused {
            reason: format!(
                "the configured llm-proxy ca-sha256 pin {pinned} disagrees with the fingerprint \
                 the server reports ({reported})"
            ),
            problem: format!(
                "the server reports the remote proxy CA {reported}, which the configured \
                 llm-proxy ca-sha256 pin {pinned} refuses: the pin is out of date, or the server \
                 is not the one it was taken from. Launches through the remote proxy are refused \
                 until they agree; no trust was removed"
            ),
        },
    }
}

/// The report `ah health` judges by without asking the server: the CA the
/// device last verified against the server's report (the remote entry of
/// `states`, read from the cache).
fn last_verified_report(ctx: &ProxyTrustContext, states: &[CaState]) -> ServerCaReport {
    if ctx.remote.is_none() {
        return ServerCaReport::Unavailable(NO_REMOTE_PROXY.to_string());
    }
    match states.iter().find(|state| state.role == CaRole::Remote) {
        Some(CaState {
            sha256: Some(sha256),
            ..
        }) => ServerCaReport::Current(sha256.clone()),
        Some(CaState {
            inspect_error: Some(error),
            ..
        }) => ServerCaReport::Unavailable(error.clone()),
        _ => ServerCaReport::Unavailable(
            "this device holds no CA verified against it (`ah health` does not ask the server; \
             `ah health fix-proxy-trust` does)"
                .to_string(),
        ),
    }
}

/// The server's CA report for `ah health fix-proxy-trust`, asked only when
/// it decides something: when a remote CA Agent Harbor trusted earlier, and
/// still trusted, is not the CA the device last verified (decision Q105).
/// `None` when nothing needs it; [`ServerCaReport::Unavailable`] when no
/// remote proxy is configured to ask about.
pub async fn server_report(ctx: &ProxyTrustContext) -> Option<ServerCaReport> {
    let trust = ctx.system_trust.as_ref()?;
    let cached = ctx
        .remote
        .as_ref()
        .and_then(|remote| remote.cached())
        .and_then(|pem| ca::inspect(&pem).ok())
        .map(|inspected| inspected.sha256);
    let record = record::TrustRecord::load(&ctx.record_path()).unwrap_or_default();
    let undecided = record.entries().iter().any(|entry| {
        entry.role == CaRole::Remote
            && cached.as_deref() != Some(entry.sha256.as_str())
            && pem_to_der(&entry.cert_pem)
                .is_ok_and(|der| matches!(trust.state(&der), Ok(TrustState::Trusted)))
    });
    if !undecided {
        return None;
    }
    Some(match &ctx.remote {
        None => ServerCaReport::Unavailable(NO_REMOTE_PROXY.to_string()),
        Some(remote) => remote.ca_report().await,
    })
}

/// Why this build cannot read the device CA's stored key as a launch reads
/// it, with no dialog (decision Q108), or `None` when it can or the check
/// does not apply.
///
/// Only a store that binds items to applications is asked (the macOS
/// Keychain): there a new build is refused until it is approved, and its
/// access list may still name the same paths (an upgrade in place), so the
/// access-list comparison alone cannot tell. The key read is dropped
/// (zeroed) at once; nothing shows a dialog.
fn launch_read_problem(ctx: &ProxyTrustContext, state: &CaState) -> Option<String> {
    let binds = matches!(
        state.access,
        Some(KeyAccess::Restricted | KeyAccess::OtherApplications { .. })
    );
    if !binds || state.key != Some(KeyLocation::OsStore) {
        return None;
    }
    let sha256 = state.sha256.as_deref()?;
    match ctx.launch_key_store.get(sha256) {
        Ok(_) => None,
        Err(error) => Some(error.to_string()),
    }
}

/// The problem `ah health` reports for a device CA key this build cannot
/// read as a launch reads it (`error`), worded by the partition this build
/// creates Keychain items in (decision Q108,
/// `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade):
///
/// - **Team-signed** (`teamid:<team>`): the item is not in the team's
///   partition, so a build that was not team-signed (or another team's)
///   created it. One re-creation by this build moves it there, and later
///   builds signed by the team read it with no approval, so the advice is to
///   repair *once*.
/// - **This build only** (ad hoc, every unsigned Nix build): the repair
///   helps until the next upgrade, which needs it again; the way out is to
///   install signed binaries.
/// - Otherwise (not determined): the repair alone.
fn key_unreadable_problem(error: &str, partition: Option<&BuildPartition>) -> String {
    let base = format!(
        "this build of Agent Harbor cannot read the private key without an approval ({error})"
    );
    let consequence = "launches sign with a per-session CA and agents that verify only against \
                       the system trust settings (agy) are refused";
    match partition {
        Some(BuildPartition::Team(team)) => format!(
            "{base}: this build is signed by the Apple team {team}, but the key's Keychain item \
             is not in that team's partition (teamid:{team}); an earlier build that was not \
             signed by the team created it, in a partition of that build alone. Until the item \
             is re-created, {consequence}. Run `{FIX_PROXY_TRUST_COMMAND}` once, in a terminal \
             at the Mac's screen, and choose \"Always Allow\": it re-creates the item under the \
             team, and later builds signed by the team read it with no approval (decision Q108)"
        ),
        Some(BuildPartition::ThisBuildOnly) => format!(
            "{base}: until it is approved, {consequence}; run `{FIX_PROXY_TRUST_COMMAND}` in a \
             terminal at the Mac's screen and choose \"Always Allow\". This build is not signed \
             by an Apple team (it is signed ad hoc), so the Keychain binds the key to this build \
             alone and the next upgrade needs the approval again, until the installed `ah` is \
             signed with the team's identity (`just sign-macos-cli`, decision Q108)"
        ),
        Some(BuildPartition::NotApplicable | BuildPartition::Unknown(_)) | None => format!(
            "{base}: until it is approved, {consequence}; run `{FIX_PROXY_TRUST_COMMAND}` in a \
             terminal at the Mac's screen and choose \"Always Allow\" (decision Q108)"
        ),
    }
}

/// The [`CaState`] of a CA state directory.
fn custody_state(
    role: CaRole,
    dir: &CaStateDir,
    public_names: Option<&[ca::PublicName]>,
) -> CaState {
    let mut state = CaState::empty(role, Some(dir.dir().to_path_buf()));
    match dir.inspect_custody(public_names) {
        Ok(None) => {}
        Ok(Some(custody)) => {
            state.sha256 = Some(custody.inspected.sha256.clone());
            state.name_constrained = Some(custody.name_constrained.clone());
            state.key = Some(custody.key);
            state.store_problem = custody.store_problem.clone();
            state.access = custody.access.clone();
            state.credential = custody.credential.clone();
            state.credential_problem = custody.credential_problem.clone();
            state.cert_pem = Some(custody.cert_pem);
        }
        Err(error) => state.inspect_error = Some(error.to_string()),
    }
    state
}

/// The name-constraint check of a proxy CA: `public_names` beyond the
/// intercepted hosts, or (`None`) the names it declares itself.
fn name_constraints_of(
    inspected: &ca::InspectedCa,
    public_names: Option<&[ca::PublicName]>,
) -> Result<(), String> {
    let declared = match public_names {
        Some(names) => names.to_vec(),
        None => inspected
            .name_constraints
            .as_ref()
            .map(|extension| ca::declared_public_names(&extension.constraints))
            .unwrap_or_default(),
    };
    ca::require_name_constrained(inspected, &declared).map_err(|error| error.to_string())
}

fn trust_of(ctx: &ProxyTrustContext, cert_pem: Option<&str>) -> Option<Result<TrustState, String>> {
    let trust = ctx.system_trust.as_ref()?;
    let Some(pem) = cert_pem else {
        return Some(Ok(TrustState::NotTrusted));
    };
    Some(pem_to_der(pem).and_then(|der| trust.state(&der)))
}

/// The DER of a PEM holding one certificate.
pub fn pem_to_der(pem: &str) -> Result<Vec<u8>, String> {
    rustls_pemfile::certs(&mut pem.as_bytes())
        .next()
        .and_then(Result::ok)
        .map(|der| der.as_ref().to_vec())
        .ok_or_else(|| "the certificate PEM does not parse".to_string())
}

/// The checks of `states`.
pub fn checks(ctx: &ProxyTrustContext, states: &[CaState]) -> Vec<CaCheck> {
    states.iter().map(|state| state.check(ctx.key_store.store_name())).collect()
}

/// The human-readable **Proxy trust** section of `ah health`.
pub fn format_human(checks: &[CaCheck]) -> String {
    let mut out = String::from("\nProxy trust:");
    if checks.is_empty() {
        out.push_str(" no proxy CA on this device\n");
        return out;
    }
    let failing = checks.iter().any(|check| !check.passes());
    // An unavailable CA report fails no check (decision Q105), so it does not
    // make the section a WARNING, which goes with `fix-proxy-trust`'s exit
    // `1` (Q102); the summary still says it.
    let unknown = checks.iter().any(|check| check.report_unavailable.is_some());
    out.push_str(match (failing, unknown) {
        (true, _) => " WARNING\n",
        (false, true) => " OK, but the server's CA report is unavailable (see below)\n",
        (false, false) => " OK\n",
    });
    for check in checks {
        let sha = check.sha256.as_deref().map(|sha| &sha[..sha.len().min(16)]).unwrap_or("none");
        let key = match check.key_storage {
            KeyStorage::OsStore => "key in the OS secret store",
            KeyStorage::SystemdCredential => "key in a systemd credential",
            KeyStorage::File => "key in a file",
            KeyStorage::Missing => "key missing",
            KeyStorage::None => "no key on this device",
        };
        let trusted = match check.trusted {
            Some(true) => ", trusted for SSL",
            Some(false) => ", not trusted for SSL",
            None => "",
        };
        let stale = if check.stale { " (stale)" } else { "" };
        out.push_str(&format!(
            "  {}{stale}: sha256 {sha}…, {key}{trusted}: {}\n",
            check.ca.describe(),
            if check.passes() { "OK" } else { "FAILING" }
        ));
        for problem in &check.problems {
            out.push_str(&format!("    - {problem}\n"));
        }
        if let Some(reason) = &check.report_unavailable {
            out.push_str(&format!(
                "    - Agent Harbor trusted this CA earlier; whether it is still current is \
                 unknown: the server's CA report is unavailable ({reason}). Its trust is kept.\n"
            ));
        }
    }
    if failing {
        out.push_str(&format!("  Run `{FIX_PROXY_TRUST_COMMAND}` to repair.\n"));
    }
    out
}
