// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The opt-in IMAP-read fallback (`specs/Email-Login-Link-Forwarding.md`
//! § 6, "Opt-in IMAP read (not least privilege)"; Credential-Automation M23
//! part T2C).
//!
//! When no provider-side rule can scope forwarding, the operator may let
//! Agent Harbor read the login mail itself over IMAP. **This is not least
//! privilege**: the app password it needs can read the whole mailbox. What
//! Agent Harbor's code does with it is narrow:
//!
//! * **Consent** ([`plan_imap_read`], [`confirm_consent`]):
//!   `--accept-whole-mailbox-read` is required, and at a terminal the
//!   operator reads the risks ([`IMAP_READ_RISKS`]) and types the account
//!   name. Without the flag nothing is stored.
//! * **Credential** ([`setup_imap_read`]): the password comes from a file,
//!   never an argument, and is never echoed; it is checked with one `LOGIN`
//!   and `LOGOUT` and sealed in the vault as the account's local-only factor
//!   [`IMAP_FACTOR_LABEL`] (operator decision 8: not synced). Implicit TLS is
//!   required; plaintext only to a loopback server.
//! * **Scoped reads** ([`ImapLoginLinkInbox`]): it connects only while a
//!   pending login is open (when it opens, it notes the matches already in
//!   the mailbox, which are never that login's mail), opens each folder with `EXAMINE`, runs
//!   `UID SEARCH SINCE <date> FROM "<domain>"` per sender domain of the
//!   pending login, fetches at most [`MAX_FETCHED_PER_READ`] of the newest
//!   matches with `BODY.PEEK[]`, and accepts a message only after whole-body
//!   DKIM and DMARC alignment (`ah-bot-manager`'s authenticator), a signed
//!   `To:` naming the account's own address when the inbox is scoped to one
//!   ([`ImapLoginLinkInbox::with_recipient`], which the CLI always sets), and
//!   the login mailboxes' acceptance rules
//!   ([`ah_credentials::email_link::accept_for_request`]). It never stores,
//!   moves, deletes or flags, never lists folders, never runs an unscoped
//!   search. Fetched buffers are wiped.
//! * **Gate**: the inbox is `pending-verification` until the positive probe
//!   finds the login mail over IMAP (`verify --imap-read`); until then it
//!   opens probes only. The negative probe does not apply (the search, not a
//!   provider rule, does the scoping).
//! * **Audit** ([`ImapReadAudit`]): each read records the account, the
//!   folders, the numbers of matches and fetched messages and the outcome;
//!   never a subject, address, body, link or code.
//! * **Revocation** ([`revoke_imap_read`]): the factor is deleted; the
//!   operator revokes the app password at the provider.
//!
//! The inbox runs in the credential broker on the operator's side, never in a
//! coding agent's sandbox.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator;
use ah_bot_manager::adapters::email::imap::{
    ImapEndpoint, ImapMailboxSession, ImapTls, PeekedMessage, SearchCriteria,
};
use ah_credentials::email_imap_source::parse_inbound_email;
use ah_credentials::email_link::{
    EmailLinkError, InboxError, LoginLinkInbox, PendingLinkRequest, ResolvedLink,
    accept_for_request,
};
use ah_credentials::login_sender_profiles::{
    LoginSenderProfiles, is_forwarding_confirmation_profile,
};
use ah_credentials::two_factor::VaultTwoFactorStore;
use ah_credentials::{
    LoginMailChannel, LoginMailChannelError, MailArrival, OpenRequest, PendingLogin,
    PendingLoginPurpose,
};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::email_forwarding_agent::OperatorTerminal;
use super::email_forwarding_playbook::resolve_sender_profiles;

/// The vault factor label (and kind) of the IMAP app password.
pub const IMAP_FACTOR_LABEL: &str = "imap-app-password";

/// At most this many messages are fetched per read.
pub const MAX_FETCHED_PER_READ: usize = 3;

/// At most this many `--imap-folder`s besides `INBOX`.
pub const MAX_EXTRA_FOLDERS: usize = 2;

/// The longest a pending login of the inbox stays open (as the server's).
pub const MAX_PENDING_TTL: Duration = Duration::from_secs(900);

/// How often a caller polls the inbox while a login is pending: an IMAP
/// search per poll on the one session the pending login holds.
pub const IMAP_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// The risks printed at setup (spec § 6, "Risks").
pub const IMAP_READ_RISKS: &str = "IMAP read is NOT least privilege. The app password can read \
     your whole mailbox, and usually send mail too, whatever Agent Harbor chooses to do with it:\n\
     - anyone who obtains this machine's vault key can read the whole mailbox;\n\
     - a bug in Agent Harbor's search would read mail it should not;\n\
     - providers may lock an account that logs in often (Agent Harbor connects once per pending \
     login);\n\
     - some providers require 2-step verification before they issue app passwords;\n\
     - OAuth (XOAUTH2) is not supported.\n\
     Agent Harbor opens folders read-only, searches only for the login sender's recent mail, \
     reads at most three matches per login and changes nothing. The app password stays on this \
     machine (it is not synced).";

/// The provider-side revocation hint `revoke` prints.
pub const IMAP_REVOKE_HINT: &str = "Revoke the app password at your mail provider too (its \
     security settings, \"App passwords\"): Agent Harbor cannot revoke it there.";

/// `--imap-tls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImapTlsArg {
    /// Implicit TLS (IMAPS, RFC 8314 §3.2; port 993).
    #[default]
    Implicit,
    /// Plaintext: only to a loopback server (a hermetic test, or a local
    /// TLS-terminating proxy).
    None,
}

/// The `setup --mode imap-read` options.
#[derive(Debug, Clone, Default)]
pub struct ImapReadOptions {
    /// `--accept-whole-mailbox-read`.
    pub accept_whole_mailbox_read: bool,
    /// `--imap-host`.
    pub host: Option<String>,
    /// `--imap-port`.
    pub port: Option<u16>,
    /// `--imap-user`.
    pub user: Option<String>,
    /// `--imap-password-file`.
    pub password_file: Option<PathBuf>,
    /// `--imap-folder` (besides `INBOX`).
    pub folders: Vec<String>,
    /// `--imap-tls`.
    pub tls: ImapTlsArg,
    /// `--sender-profile`.
    pub sender_profiles: Vec<String>,
}

impl ImapReadOptions {
    /// Whether any IMAP option was given (they belong to `--mode imap-read`).
    pub fn any(&self) -> bool {
        self.accept_whole_mailbox_read
            || self.host.is_some()
            || self.port.is_some()
            || self.user.is_some()
            || self.password_file.is_some()
            || !self.folders.is_empty()
            || self.tls != ImapTlsArg::Implicit
    }
}

/// The non-secret IMAP settings sealed with the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImapReadSettings {
    /// Server host.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// TLS or (loopback only) plaintext.
    pub tls: ImapTlsArg,
    /// Login user.
    pub user: String,
    /// The folders read, `INBOX` first.
    pub folders: Vec<String>,
    /// The login sender profiles whose mail is read.
    pub sender_profiles: Vec<String>,
}

/// The settings and the password (wiped when dropped). `Debug` omits the
/// password and the user.
pub struct ImapReadFactor {
    /// The settings.
    pub settings: ImapReadSettings,
    /// The app password.
    pub password: Zeroizing<String>,
}

impl std::fmt::Debug for ImapReadFactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapReadFactor")
            .field("host", &self.settings.host)
            .field("port", &self.settings.port)
            .field("folders", &self.settings.folders)
            .finish_non_exhaustive()
    }
}

/// A validated `setup --mode imap-read` request: the factor to check and
/// seal. Nothing is stored or connected yet.
#[derive(Debug)]
pub struct ImapReadPlan {
    /// What will be sealed.
    pub factor: ImapReadFactor,
}

/// Whether `host` is a loopback address (`localhost`, `127.0.0.0/8`, `::1`).
pub fn is_loopback(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Read the app password from `path`: the first line, without its line
/// terminator; never echoed. An empty file is refused.
pub fn read_password_file(path: &Path) -> Result<Zeroizing<String>> {
    let raw = Zeroizing::new(
        std::fs::read_to_string(path)
            .with_context(|| format!("read the IMAP password file {}", path.display()))?,
    );
    let password = Zeroizing::new(raw.lines().next().unwrap_or_default().to_string());
    if password.is_empty() {
        bail!("the IMAP password file {} is empty", path.display());
    }
    Ok(password)
}

/// Validate the options (module documentation). Every refusal comes before
/// anything is stored or connected.
pub fn plan_imap_read(options: &ImapReadOptions) -> Result<ImapReadPlan> {
    if !options.accept_whole_mailbox_read {
        bail!(
            "--mode imap-read lets Agent Harbor read your whole mailbox (it is not least \
             privilege) and needs --accept-whole-mailbox-read; nothing was stored"
        );
    }
    let host = options
        .host
        .clone()
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| anyhow!("--mode imap-read needs --imap-host"))?;
    if host.chars().any(|c| c.is_whitespace() || c.is_control() || c == '/') {
        bail!("--imap-host {host:?} is not a host name");
    }
    if options.tls == ImapTlsArg::None && !is_loopback(&host) {
        bail!(
            "--imap-tls none (plaintext) is accepted only for a loopback server; {host} needs \
             implicit TLS (port 993)"
        );
    }
    let user = options
        .user
        .clone()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| anyhow!("--mode imap-read needs --imap-user"))?;
    let password_file = options.password_file.as_deref().ok_or_else(|| {
        anyhow!(
            "--mode imap-read needs --imap-password-file (the app password is never an argument)"
        )
    })?;
    if options.folders.len() > MAX_EXTRA_FOLDERS {
        bail!("at most {MAX_EXTRA_FOLDERS} --imap-folder besides INBOX");
    }
    let mut folders = vec!["INBOX".to_string()];
    for folder in &options.folders {
        let folder = folder.trim();
        if folder.is_empty() || folder.chars().any(char::is_control) {
            bail!("--imap-folder {folder:?} is not a folder name");
        }
        if !folders.iter().any(|f| f.eq_ignore_ascii_case(folder)) {
            folders.push(folder.to_string());
        }
    }
    let (sender_profiles, _) = resolve_sender_profiles(&options.sender_profiles)?;
    let password = read_password_file(password_file)?;
    let port = options.port.unwrap_or(match options.tls {
        ImapTlsArg::Implicit => 993,
        ImapTlsArg::None => 143,
    });
    Ok(ImapReadPlan {
        factor: ImapReadFactor {
            settings: ImapReadSettings {
                host,
                port,
                tls: options.tls,
                user,
                folders,
                sender_profiles,
            },
            password,
        },
    })
}

/// At a terminal: show the risks and have the operator type the account
/// name. Without a terminal `--accept-whole-mailbox-read` is the consent.
pub fn confirm_consent(terminal: &dyn OperatorTerminal, account: &str) -> Result<()> {
    if !terminal.interactive() {
        return Ok(());
    }
    terminal.show(IMAP_READ_RISKS);
    let typed = terminal.ask(
        &format!("Type the account name ({account}) to let Agent Harbor read this mailbox:"),
        false,
    );
    if typed.as_deref().map(str::trim) != Some(account) {
        bail!("the account name was not typed; nothing was stored");
    }
    Ok(())
}

/// The endpoint of `folder` of `factor`.
fn endpoint(
    factor: &ImapReadFactor,
    tls: Option<&Arc<dyn ImapTls>>,
    folder: &str,
) -> Result<ImapEndpoint> {
    let tls = match factor.settings.tls {
        ImapTlsArg::Implicit => {
            Some(Arc::clone(tls.ok_or_else(|| {
                anyhow!("implicit TLS needs a TLS connector")
            })?))
        }
        ImapTlsArg::None if is_loopback(&factor.settings.host) => None,
        ImapTlsArg::None => bail!("plaintext IMAP is accepted only for a loopback server"),
    };
    Ok(ImapEndpoint {
        host: factor.settings.host.clone(),
        port: factor.settings.port,
        tls,
        username: factor.settings.user.clone(),
        password: factor.password.clone(),
        mailbox: folder.to_string(),
    })
}

/// The production TLS connector (the server's rustls IMAPS wrapper over the
/// platform roots).
pub fn production_tls() -> Arc<dyn ImapTls> {
    Arc::new(ah_rest_server::inbound_email::imap::RustlsImapTls)
}

/// Check the credential with one `LOGIN` / `LOGOUT` and seal it in `store`
/// as `account`'s local-only factor (module documentation). Returns the
/// JSON document of `setup --mode imap-read`.
pub async fn setup_imap_read(
    plan: ImapReadPlan,
    account: &str,
    store: &VaultTwoFactorStore,
    tls: Option<Arc<dyn ImapTls>>,
) -> Result<Value> {
    let factor = plan.factor;
    endpoint(&factor, tls.as_ref(), "INBOX")?
        .validate()
        .await
        .map_err(|e| anyhow!("the IMAP server refused the credential: {e}"))?;
    let mut payload = json!({
        "factor": IMAP_FACTOR_LABEL,
        "settings": factor.settings,
        "password": factor.password.as_str(),
    });
    let sealed = store
        .enroll_local_secret(account, IMAP_FACTOR_LABEL, IMAP_FACTOR_LABEL, &payload)
        .await
        .map_err(|e| anyhow!("seal the IMAP app password: {e}"));
    wipe_value(&mut payload);
    sealed?;
    Ok(json!({
        "action": "imap-read set up",
        "account": account,
        "host": factor.settings.host,
        "port": factor.settings.port,
        "tls": factor.settings.tls,
        "folders": factor.settings.folders,
        "senderProfiles": factor.settings.sender_profiles,
        "factor": IMAP_FACTOR_LABEL,
        "synced": false,
        "channelState": "pending-verification",
        "negativeProbe": "not-applicable",
    }))
}

/// Overwrite the strings of `value` before it is dropped (the sealed
/// payload's password).
fn wipe_value(value: &mut Value) {
    match value {
        Value::String(text) => zeroize::Zeroize::zeroize(text),
        Value::Array(items) => items.iter_mut().for_each(wipe_value),
        Value::Object(map) => map.values_mut().for_each(wipe_value),
        _ => {}
    }
}

/// `account`'s sealed factor, opened with `store`'s passphrase, and whether
/// its channel passed the positive probe.
pub async fn load_factor(
    store: &VaultTwoFactorStore,
    account: &str,
) -> Result<(ImapReadFactor, bool)> {
    let meta = store
        .metadata(account, IMAP_FACTOR_LABEL)
        .await
        .map_err(|e| anyhow!("read the IMAP factor: {e}"))?
        .ok_or_else(|| {
            anyhow!("account '{account}' has no IMAP read set up (`setup --mode imap-read`)")
        })?;
    let mut payload = store
        .open_secret(account, IMAP_FACTOR_LABEL)
        .await
        .map_err(|e| anyhow!("open the IMAP factor: {e}"))?;
    let settings: Result<ImapReadSettings> = serde_json::from_value(payload["settings"].clone())
        .map_err(|_| anyhow!("the sealed IMAP factor is malformed"));
    let password = payload["password"].as_str().map(|p| Zeroizing::new(p.to_string()));
    wipe_value(&mut payload);
    let password = password.ok_or_else(|| anyhow!("the sealed IMAP factor has no password"))?;
    Ok((
        ImapReadFactor {
            settings: settings?,
            password,
        },
        meta.verified_at.is_some(),
    ))
}

/// What `revoke` did with the IMAP factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImapRevoke {
    /// The factor existed and is deleted.
    Deleted,
    /// None was set up.
    None,
}

/// Delete `account`'s IMAP factor (no passphrase is needed to delete).
pub async fn revoke_imap_read(
    credentials_config: &ah_credentials::CredentialsConfig,
    account: &str,
) -> Result<ImapRevoke> {
    let store = VaultTwoFactorStore::new(credentials_config.clone(), String::new());
    let removed = store
        .remove(account, IMAP_FACTOR_LABEL)
        .await
        .map_err(|e| anyhow!("delete the IMAP factor: {e}"))?;
    Ok(if removed {
        ImapRevoke::Deleted
    } else {
        ImapRevoke::None
    })
}

// ---------------------------------------------------------------------------
// Audit
// ---------------------------------------------------------------------------

/// One read of the inbox (module documentation): counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImapReadAuditEvent {
    /// When.
    pub at: DateTime<Utc>,
    /// The account.
    pub account: String,
    /// The folders searched.
    pub folders: Vec<String>,
    /// How many UIDs the searches returned.
    pub matches: usize,
    /// How many messages were fetched.
    pub fetched: usize,
    /// `opened` (the baseline search when a pending login opens), `consumed`,
    /// `probe-taken`, `no-match` or `failed`.
    pub outcome: String,
}

/// Where the inbox audits its reads.
pub trait ImapReadAudit: Send + Sync {
    /// Record one read.
    fn record(&self, event: ImapReadAuditEvent);
}

/// An audit kept in memory (tests, and callers that forward it).
#[derive(Debug, Default)]
pub struct RecordingImapReadAudit(std::sync::Mutex<Vec<ImapReadAuditEvent>>);

impl RecordingImapReadAudit {
    /// The events so far.
    pub fn events(&self) -> Vec<ImapReadAuditEvent> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl ImapReadAudit for RecordingImapReadAudit {
    fn record(&self, event: ImapReadAuditEvent) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
    }
}

/// The audit file (`imap-read-audit.jsonl` in the credentials directory),
/// one JSON object per line, appended best effort.
#[derive(Debug, Clone)]
pub struct FileImapReadAudit {
    path: PathBuf,
}

impl FileImapReadAudit {
    /// The audit at `path`.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The audit file in `credentials_dir`.
    pub fn in_dir(credentials_dir: &Path) -> Self {
        Self::new(credentials_dir.join("imap-read-audit.jsonl"))
    }
}

impl ImapReadAudit for FileImapReadAudit {
    fn record(&self, event: ImapReadAuditEvent) {
        use std::io::Write;
        let Ok(line) = serde_json::to_string(&event) else {
            return;
        };
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            tracing::warn!(%error, "could not append to the IMAP read audit");
        }
    }
}

// ---------------------------------------------------------------------------
// The inbox
// ---------------------------------------------------------------------------

/// The pending login the inbox reads for.
#[derive(Debug, Clone)]
struct Pending {
    request: PendingLinkRequest,
    purpose: PendingLoginPurpose,
}

#[derive(Default)]
struct InboxState {
    pending: Option<Pending>,
    /// The examined folders of the open pending login: connected at its
    /// first read, logged out when it ends.
    sessions: Vec<(String, ImapMailboxSession)>,
    /// Messages already decided in this process (accepted or refused), by
    /// folder and UID, so a refused match is not fetched again.
    decided: HashSet<(String, u32)>,
    /// The matches already in the mailbox when the pending login was opened
    /// (folder, UID): mail that was there before the login was triggered is
    /// not its mail, so it is never fetched for it (an earlier login's or
    /// probe's sign-in mail, whose link is still valid, in particular).
    baseline: HashSet<(String, u32)>,
    /// Metadata of the fetched messages (the probe's DKIM reasoning).
    arrivals: Vec<MailArrival>,
}

/// A [`LoginLinkInbox`] (and [`LoginMailChannel`]) over one account's IMAP
/// mailbox (module documentation).
pub struct ImapLoginLinkInbox {
    account: String,
    factor: ImapReadFactor,
    tls: Option<Arc<dyn ImapTls>>,
    authenticator: InboundMailAuthenticator,
    profiles: LoginSenderProfiles,
    audit: Arc<dyn ImapReadAudit>,
    verified: bool,
    /// The account's own address: a login takes only mail whose signed
    /// `To:` names it ([`Self::with_recipient`]).
    recipient: Option<String>,
    state: tokio::sync::Mutex<InboxState>,
}

impl std::fmt::Debug for ImapLoginLinkInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapLoginLinkInbox")
            .field("account", &self.account)
            .field("factor", &self.factor)
            .field("verified", &self.verified)
            .finish_non_exhaustive()
    }
}

/// What one read found.
enum ReadResult {
    Accepted(ResolvedLink),
    Nothing,
}

impl ImapLoginLinkInbox {
    /// The inbox of `account` over `factor`. `verified`: the channel passed
    /// its positive probe (logins are opened only then). `tls` is required
    /// for an implicit-TLS factor.
    pub fn new(
        account: impl Into<String>,
        factor: ImapReadFactor,
        tls: Option<Arc<dyn ImapTls>>,
        authenticator: InboundMailAuthenticator,
        audit: Arc<dyn ImapReadAudit>,
        verified: bool,
    ) -> Self {
        Self {
            account: account.into(),
            factor,
            tls,
            authenticator,
            profiles: LoginSenderProfiles::built_in(),
            audit,
            verified,
            recipient: None,
            state: tokio::sync::Mutex::new(InboxState::default()),
        }
    }

    /// Scope every login to mail addressed (by a `To:` its DKIM signature
    /// covers) to `address`, the account's own: a mailbox that receives
    /// several accounts' sign-in mail then never hands one account's link
    /// to another (`specs/Email-Login-Link-Forwarding.md` § 6).
    #[must_use]
    pub fn with_recipient(mut self, address: &str) -> Self {
        self.recipient = Some(address.trim().to_ascii_lowercase());
        self
    }

    /// Open a pending login (`purpose`) with `profile` for `ttl` (at most
    /// [`MAX_PENDING_TTL`]). Supersedes an open one. A login (not a probe)
    /// needs a verified channel; a forwarding-confirmation profile is never
    /// opened (nothing is forwarded here).
    pub async fn open_pending(
        &self,
        profile: &str,
        ttl: Option<Duration>,
        purpose: PendingLoginPurpose,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        if is_forwarding_confirmation_profile(profile) {
            return Err(LoginMailChannelError::Rejected(format!(
                "{profile} is a forwarding-confirmation profile; IMAP read opens login senders only"
            )));
        }
        if purpose == PendingLoginPurpose::Login && !self.verified {
            return Err(LoginMailChannelError::Rejected(
                "the IMAP read channel is pending verification: run `ah credentials \
                 email-forwarding verify <ACCOUNT> --imap-read` first"
                    .to_string(),
            ));
        }
        let sender = self.profiles.get(profile).ok_or_else(|| {
            LoginMailChannelError::Rejected(format!("unknown sender profile {profile:?}"))
        })?;
        let now = Utc::now();
        let ttl = ttl.unwrap_or(MAX_PENDING_TTL).min(MAX_PENDING_TTL);
        let request = PendingLinkRequest {
            nonce: Uuid::now_v7(),
            account: self.account.clone(),
            allowed_sender_domains: sender.sender_domains.clone(),
            subject_contains: sender.subject_contains.clone(),
            recipient: self.recipient.clone(),
            issued_at: now,
            expires_at: now
                + chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::minutes(15)),
        };
        let opened = PendingLogin {
            nonce: request.nonce,
            profile: profile.to_string(),
            sender_domains: request.allowed_sender_domains.clone(),
            expires_at: request.expires_at,
        };
        let mut state = self.state.lock().await;
        state.pending = None;
        Self::end_sessions(&mut state).await;
        // Connect now (a pending login is open from here on) and note what
        // already matches: the baseline.
        let baseline = match self.connect(&mut state).await {
            Ok(()) => Self::matching(&mut state.sessions, &request).await,
            Err(error) => Err(error),
        };
        let baseline = match baseline {
            Ok(found) => found,
            Err(error) => {
                self.audit(&self.factor.settings.folders, 0, 0, "failed");
                Self::end_sessions(&mut state).await;
                return Err(LoginMailChannelError::Unavailable(format!("IMAP: {error}")));
            }
        };
        let matches = baseline.iter().map(|(_, uids)| uids.len()).sum();
        self.audit(&self.factor.settings.folders, matches, 0, "opened");
        state.baseline = baseline
            .into_iter()
            .flat_map(|(folder, uids)| uids.into_iter().map(move |uid| (folder.clone(), uid)))
            .collect();
        state.pending = Some(Pending { request, purpose });
        Ok(opened)
    }

    /// Close the pending login `nonce`: `false` when it was not open.
    pub async fn close_pending(&self, nonce: Uuid) -> bool {
        let mut state = self.state.lock().await;
        let open = state.pending.as_ref().is_some_and(|p| p.request.nonce == nonce);
        if open {
            state.pending = None;
            Self::end_sessions(&mut state).await;
        }
        open
    }

    /// Whether a pending login is open (tests: the inbox connects only then).
    pub async fn has_pending(&self) -> bool {
        self.state.lock().await.pending.is_some()
    }

    async fn end_sessions(state: &mut InboxState) {
        for (_, session) in state.sessions.drain(..) {
            session.logout().await;
        }
    }

    fn audit(&self, folders: &[String], matches: usize, fetched: usize, outcome: &str) {
        self.audit.record(ImapReadAuditEvent {
            at: Utc::now(),
            account: self.account.clone(),
            folders: folders.to_vec(),
            matches,
            fetched,
            outcome: outcome.to_string(),
        });
    }

    /// One read for the open pending login (module documentation). Connects
    /// only when one is open; the caller holds the state lock.
    async fn read(
        &self,
        state: &mut InboxState,
        now: DateTime<Utc>,
    ) -> std::result::Result<ReadResult, InboxError> {
        let Some(pending) = state.pending.clone() else {
            return Ok(ReadResult::Nothing);
        };
        if now > pending.request.expires_at {
            state.pending = None;
            Self::end_sessions(state).await;
            return Err(InboxError::Refused(EmailLinkError::Expired));
        }
        let folders = self.factor.settings.folders.clone();
        let outcome = self.search_and_fetch(state, &pending, now).await;
        match outcome {
            Ok((matches, fetched, result)) => {
                let label = match (&result, pending.purpose) {
                    (ReadResult::Accepted(_), PendingLoginPurpose::Probe) => "probe-taken",
                    (ReadResult::Accepted(_), _) => "consumed",
                    (ReadResult::Nothing, _) => "no-match",
                };
                self.audit(&folders, matches, fetched, label);
                if matches!(result, ReadResult::Accepted(_)) {
                    state.pending = None;
                    Self::end_sessions(state).await;
                }
                Ok(result)
            }
            Err(error) => {
                self.audit(&folders, 0, 0, "failed");
                // A failed session is not reused (its protocol state is
                // unknown); the next read reconnects.
                Self::end_sessions(state).await;
                Err(InboxError::Unavailable(error))
            }
        }
    }

    /// Examine every folder, unless the pending login's sessions are open.
    async fn connect(&self, state: &mut InboxState) -> std::result::Result<(), String> {
        if !state.sessions.is_empty() {
            return Ok(());
        }
        for folder in &self.factor.settings.folders {
            let session = endpoint(&self.factor, self.tls.as_ref(), folder)
                .map_err(|e| e.to_string())?
                .examine()
                .await
                .map_err(|e| e.to_string())?;
            state.sessions.push((folder.clone(), session));
        }
        Ok(())
    }

    /// The UIDs, per folder, of `request`'s sender domains since the day
    /// before it was opened (`SINCE` is a date on the server's clock; a day
    /// earlier covers any time zone, and the window is checked per message).
    async fn matching(
        sessions: &mut [(String, ImapMailboxSession)],
        request: &PendingLinkRequest,
    ) -> std::result::Result<Vec<(String, Vec<u32>)>, String> {
        let since = (request.issued_at - chrono::Duration::days(1)).date_naive();
        let mut criteria = Vec::new();
        for domain in &request.allowed_sender_domains {
            criteria.push(SearchCriteria::since_from(since, domain).map_err(|e| e.to_string())?);
        }
        let mut found = Vec::with_capacity(sessions.len());
        for (folder, session) in sessions.iter_mut() {
            let mut uids: Vec<u32> = Vec::new();
            for criterion in &criteria {
                for uid in session.search_uids(criterion).await.map_err(|e| e.to_string())? {
                    if !uids.contains(&uid) {
                        uids.push(uid);
                    }
                }
            }
            found.push((folder.clone(), uids));
        }
        Ok(found)
    }

    /// Search each folder for each sender domain, fetch at most
    /// [`MAX_FETCHED_PER_READ`] of the newest matches that are neither in
    /// the baseline nor already decided, and accept the first that passes.
    /// Returns the match and fetch counts.
    async fn search_and_fetch(
        &self,
        state: &mut InboxState,
        pending: &Pending,
        now: DateTime<Utc>,
    ) -> std::result::Result<(usize, usize, ReadResult), String> {
        self.connect(state).await?;
        let found = Self::matching(&mut state.sessions, &pending.request).await?;
        let mut matches = 0;
        let mut fetched = 0;
        let mut budget = MAX_FETCHED_PER_READ;
        let InboxState {
            sessions,
            decided,
            arrivals,
            baseline,
            ..
        } = state;
        for ((folder, session), (_, mut uids)) in sessions.iter_mut().zip(found) {
            matches += uids.len();
            uids.retain(|uid| {
                let key = (folder.clone(), *uid);
                !decided.contains(&key) && !baseline.contains(&key)
            });
            // The newest first (UIDs grow with arrival).
            uids.sort_unstable_by(|a, b| b.cmp(a));
            uids.truncate(budget);
            if uids.is_empty() {
                continue;
            }
            let messages = session.fetch_peek(&uids).await.map_err(|e| e.to_string())?;
            fetched += messages.len();
            budget = budget.saturating_sub(messages.len());
            for message in messages {
                if let Some(resolved) =
                    self.decide(folder, message, &pending.request, now, decided, arrivals).await
                {
                    return Ok((matches, fetched, ReadResult::Accepted(resolved)));
                }
            }
            if budget == 0 {
                break;
            }
        }
        Ok((matches, fetched, ReadResult::Nothing))
    }

    /// Authenticate and accept one fetched message for `request`; its raw
    /// bytes are wiped when it is dropped here.
    async fn decide(
        &self,
        folder: &str,
        message: PeekedMessage,
        request: &PendingLinkRequest,
        now: DateTime<Utc>,
        decided: &mut HashSet<(String, u32)>,
        arrivals: &mut Vec<MailArrival>,
    ) -> Option<ResolvedLink> {
        let authentication = match self.authenticator.authenticate(&message.raw).await {
            Ok(authentication) => authentication,
            // A transient DNS failure is retried at the next read.
            Err(ah_bot_manager::adapters::email::authentication::MailAuthError::TempError(_)) => {
                return None;
            }
            Err(_) => {
                decided.insert((folder.to_string(), message.uid));
                return None;
            }
        };
        let authenticated = authentication.authenticated_domain().map(str::to_string);
        arrivals.push(MailArrival {
            arrived_at: message.internal_date.unwrap_or(now),
            sender_domain: authenticated
                .clone()
                .or_else(|| authentication.from_domain.clone())
                .unwrap_or_default(),
            authenticated: authenticated.is_some(),
            outcome: "fetched".to_string(),
        });
        decided.insert((folder.to_string(), message.uid));
        // Without the server's arrival time the window cannot be checked.
        let received_at = message.internal_date?;
        let email = parse_inbound_email(&message.raw, authenticated, received_at)?;
        accept_for_request(request, &email, now).ok()
    }
}

#[async_trait::async_trait]
impl LoginLinkInbox for ImapLoginLinkInbox {
    /// Take the login link of the open pending login of `account`: one read
    /// (module documentation). [`InboxError::Empty`] when nothing is pending
    /// (no connection is made) or nothing matched yet.
    async fn take_link(
        &self,
        account: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, InboxError> {
        if account != self.account {
            return Err(InboxError::Refused(EmailLinkError::Uncorrelated));
        }
        let mut state = self.state.lock().await;
        if state.pending.as_ref().is_some_and(|p| p.purpose != PendingLoginPurpose::Login) {
            // A probe's mail is taken through `LoginMailChannel::take`.
            return Err(InboxError::Empty);
        }
        match self.read(&mut state, now).await? {
            ReadResult::Accepted(resolved) => Ok(resolved),
            ReadResult::Nothing => Err(InboxError::Empty),
        }
    }
}

#[async_trait::async_trait]
impl LoginMailChannel for ImapLoginLinkInbox {
    async fn open(
        &self,
        profile: &str,
        ttl: Option<Duration>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        self.open_pending(profile, ttl, PendingLoginPurpose::Login).await
    }

    async fn open_with(
        &self,
        request: &OpenRequest<'_>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        if request.confirmation_sender_domain.is_some() {
            return Err(LoginMailChannelError::Rejected(
                "IMAP read opens no forwarding confirmation".to_string(),
            ));
        }
        self.open_pending(request.profile, request.ttl, request.purpose).await
    }

    /// One read for the pending login `nonce`. A probe's link or code is
    /// wiped here and never returned.
    async fn take(
        &self,
        nonce: Uuid,
    ) -> std::result::Result<Option<ResolvedLink>, LoginMailChannelError> {
        let mut state = self.state.lock().await;
        let Some(pending) = state.pending.clone().filter(|p| p.request.nonce == nonce) else {
            return Err(LoginMailChannelError::Gone {
                reason: "pending-login-gone".to_string(),
            });
        };
        match self.read(&mut state, Utc::now()).await {
            Ok(ReadResult::Accepted(resolved)) => {
                if pending.purpose == PendingLoginPurpose::Probe {
                    let sender_domain = resolved.sender_domain.clone();
                    drop(resolved);
                    return Ok(Some(ResolvedLink {
                        nonce,
                        url: None,
                        code: None,
                        sender_domain,
                    }));
                }
                Ok(Some(resolved))
            }
            Ok(ReadResult::Nothing) => Ok(None),
            Err(InboxError::Refused(EmailLinkError::Expired)) => Err(LoginMailChannelError::Gone {
                reason: "pending-login-expired".to_string(),
            }),
            Err(error) => Err(LoginMailChannelError::Unavailable(error.to_string())),
        }
    }

    async fn close(&self, nonce: Uuid) -> std::result::Result<bool, LoginMailChannelError> {
        Ok(self.close_pending(nonce).await)
    }

    /// The metadata of the messages this inbox fetched since `since`.
    async fn arrivals(
        &self,
        since: DateTime<Utc>,
    ) -> std::result::Result<Vec<MailArrival>, LoginMailChannelError> {
        Ok(self
            .state
            .lock()
            .await
            .arrivals
            .iter()
            .filter(|a| a.arrived_at >= since)
            .cloned()
            .collect())
    }
}

/// The IMAP channel's verification (`verify --imap-read`): the positive
/// probe over the inbox, then the factor is marked verified. The negative
/// probe does not apply. Returns the JSON document.
pub async fn verify_imap_read(
    inbox: &ImapLoginLinkInbox,
    store: &VaultTwoFactorStore,
    account: &str,
    sender_domains: &[String],
    operator: &dyn ah_credentials::forwarding_setup::OperatorPrompter,
    probes: &ah_credentials::forwarding_setup::gate::ProbeConfig,
    account_email: Option<&str>,
) -> Result<Value> {
    use ah_credentials::forwarding_setup::SetupCancel;
    use ah_credentials::forwarding_setup::agent::AgentSetupError;
    use ah_credentials::forwarding_setup::gate::{ProbeTarget, run_positive_probe};

    let profile = inbox
        .factor
        .settings
        .sender_profiles
        .first()
        .cloned()
        .unwrap_or_else(|| "claude".to_string());
    let target = ProbeTarget {
        login_profile: &profile,
        sender_domains,
        expected_domains: sender_domains.to_vec(),
        account_email,
        site: "your mail provider",
    };
    match run_positive_probe(inbox, operator, &SetupCancel::new(), probes, &target).await {
        Ok(record) => {
            store
                .mark_verified(account, IMAP_FACTOR_LABEL, record.completed_at)
                .await
                .map_err(|e| anyhow!("record the verification: {e}"))?;
            Ok(json!({
                "action": "verified",
                "account": account,
                "channel": "imap-read",
                "gate": {
                    "readBack": null,
                    "positiveProbe": { "outcome": "passed", "reason": null },
                    "negativeProbe": "not-applicable",
                    "channelState": "active",
                },
            }))
        }
        Err(error) => {
            let error = AgentSetupError::from(error);
            let reason = match &error {
                AgentSetupError::DeliveryProbeFailed(reason) => Some(reason.code()),
                _ => None,
            };
            Err(anyhow!(
                "{error} ({}{}); the IMAP read channel of '{account}' stays pending verification",
                error.code(),
                reason.map(|r| format!(": {r}")).unwrap_or_default()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(dir: &Path) -> ImapReadOptions {
        let file = dir.join("app-password");
        std::fs::write(&file, "fixture-app-password\n").expect("write");
        ImapReadOptions {
            accept_whole_mailbox_read: true,
            host: Some("imap.mail.example.test".into()),
            user: Some("alice@mail.example.test".into()),
            password_file: Some(file),
            ..ImapReadOptions::default()
        }
    }

    /// Consent, TLS off loopback, the password file and the folder limit
    /// are checked before anything is stored or connected.
    #[test]
    #[serial_test::parallel(env)]
    fn imap_read_options_are_refused_before_anything_is_stored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plan = plan_imap_read(&options(dir.path())).expect("plan");
        assert_eq!(plan.factor.settings.port, 993);
        assert_eq!(plan.factor.settings.folders, ["INBOX"]);
        assert_eq!(plan.factor.password.as_str(), "fixture-app-password");
        assert!(!format!("{:?}", plan.factor).contains("fixture-app-password"));

        let refused = |options: ImapReadOptions, expected: &str| {
            let error = plan_imap_read(&options).expect_err(expected).to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("fixture-app-password"));
        };
        refused(
            ImapReadOptions {
                accept_whole_mailbox_read: false,
                ..options(dir.path())
            },
            "--accept-whole-mailbox-read",
        );
        refused(
            ImapReadOptions {
                tls: ImapTlsArg::None,
                ..options(dir.path())
            },
            "loopback",
        );
        refused(
            ImapReadOptions {
                folders: vec!["Spam".into(), "Junk".into(), "Other".into()],
                ..options(dir.path())
            },
            "at most 2",
        );
        refused(
            ImapReadOptions {
                password_file: None,
                ..options(dir.path())
            },
            "--imap-password-file",
        );
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "").expect("write");
        refused(
            ImapReadOptions {
                password_file: Some(empty),
                ..options(dir.path())
            },
            "is empty",
        );
        let loopback = plan_imap_read(&ImapReadOptions {
            tls: ImapTlsArg::None,
            host: Some("127.0.0.1".into()),
            folders: vec!["Spam".into(), "inbox".into()],
            ..options(dir.path())
        })
        .expect("loopback plaintext");
        assert_eq!(loopback.factor.settings.port, 143);
        assert_eq!(loopback.factor.settings.folders, ["INBOX", "Spam"]);
        for (host, expected) in [
            ("localhost", true),
            ("127.0.0.1", true),
            ("::1", true),
            ("[::1]", true),
            ("imap.example.test", false),
            ("10.0.0.1", false),
        ] {
            assert_eq!(is_loopback(host), expected, "{host}");
        }
    }
}
