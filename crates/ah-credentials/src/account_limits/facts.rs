// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential expiry facts from local metadata (`specs/Account-Limits-Dashboard.md`
//! § `account_credential_facts`; milestone AL6).
//!
//! For each registry account this module derives one
//! [`ah_account_limits::CredentialFacts`] row for this device, with no network
//! call:
//!
//! * **Soft expiries** from the stored credential: the Claude OAuth
//!   `claudeAiOauth.expiresAt` (and `refreshTokenExpiresAt` when present),
//!   Gemini's `expiry_date`, the `exp` claim of a Codex/OpenAI access-token JWT
//!   (decoded without verification), the `expires_at` of a minted
//!   `claude setup-token`, and the earliest persistent cookie expiry of a
//!   browser session (or the caller's `BrowserSessionView.expiry_hint`).
//! * **Hard credentials**: the enrolled factors, from the non-secret
//!   `keys/{account}/two-factor/{label}.meta.json` sidecars
//!   ([`crate::two_factor::FactorMetadata`]). The sealed `.enc` seed beside
//!   each sidecar is never opened.
//! * The **plan tier**, **last verification** and the **signed-in state**,
//!   from the registry's telemetry (and the plan names the stored credential
//!   itself carries), and the **refresh urgency** of
//!   [`crate::refresh::compute_refresh_urgency`].
//!
//! # Secrets
//!
//! A stored credential is read only when it is stored in the clear, and only
//! to extract the timestamps and plan name above into
//! [`StoredCredentialMetadata`], which has no field a token, cookie value or
//! seed could travel in. A credential encrypted at rest is never decrypted:
//! its expiry comes from the registry's `telemetry.expires_at` instead
//! ([`CredentialMetadata::Sealed`]). A JWT's claims are decoded in memory to
//! read `exp` (and the ChatGPT plan name of an id token) and are dropped; the
//! token, its claims and the payload are never stored, logged or returned.

use std::path::Path;

use ah_account_limits::{
    CredentialFacts, CredentialKindFact, FactorFact, LimitSource, ObservationId,
    RefreshUrgencyFact, SignedInState, VerifyResultFact, account_id,
};
use base64::Engine as _;
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use serde_json::Value;

use crate::config::CredentialsConfig;
use crate::error::Result;
use crate::kind::{CredentialKind, RefreshTokenSemantics};
use crate::refresh::{LineageObservation, RefreshUrgency, compute_refresh_urgency};
use crate::two_factor::FactorMetadata;
use crate::types::{Account, AccountStatus, AgentSoftware, VerifyResult};
use crate::vault_payload::parse_timestamp;

/// How long before a re-login expiry the refresh urgency becomes
/// `expiry-re-login`; the daemon's default scheduling lead, as in the
/// credentials REST provider (`ah-rest-server` `credentials_provider.rs`).
pub const RELOGIN_LEAD_TIME_MINUTES: i64 = 30;

/// The largest stored credential this module reads (a browser session with
/// many cookies is the largest legitimate payload). A bigger file is treated
/// as unreadable rather than loaded.
pub(crate) const MAX_CREDENTIAL_BYTES: u64 = 16 * 1024 * 1024;

/// The largest factor sidecar read; sidecars are a few hundred bytes.
const MAX_FACTOR_SIDECAR_BYTES: u64 = 64 * 1024;

/// The longest JWT whose claims are decoded.
const MAX_JWT_BYTES: usize = 16 * 1024;

/// The longest plan name kept; anything longer is not a plan name.
const MAX_PLAN_TIER_CHARS: usize = 32;

/// The non-secret metadata of a stored credential payload: the expiries it
/// states and the plan it names. It has no field for token, cookie or seed
/// bytes, so nothing secret can leave [`StoredCredentialMetadata::from_payload`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredCredentialMetadata {
    /// The credential kind the payload's shape implies
    /// ([`CredentialKind::classify_deep`]); the registry's declared kind wins.
    pub kind: Option<CredentialKind>,
    /// Whether the payload carries a refresh token, so that an expired access
    /// token can be renewed without a login.
    pub renewable: bool,
    /// OAuth access-token expiry.
    pub access_expires_at: Option<DateTime<Utc>>,
    /// Refresh-token expiry, when the credential states one.
    pub refresh_expires_at: Option<DateTime<Utc>>,
    /// Long-lived issued token (`claude setup-token`) expiry.
    pub issued_token_expires_at: Option<DateTime<Utc>>,
    /// Earliest persistent cookie expiry of a browser session.
    pub session_expires_at: Option<DateTime<Utc>>,
    /// The plan the credential names (Claude `subscriptionType`, the ChatGPT
    /// plan of a Codex id token).
    pub plan_tier: Option<String>,
    /// What a browser-session payload says about its cookies, without their
    /// names or values; `None` for every other payload.
    pub cookies: Option<StoredCookieSummary>,
}

/// The non-secret shape of a browser session's cookie list: how many cookies
/// it carries and the origins they are scoped to (the credentials REST API's
/// `BrowserSessionView`). A cookie's name and value are never read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredCookieSummary {
    /// Number of cookies in the list.
    pub count: usize,
    /// `https://<host>` of every distinct cookie domain that is a plausible
    /// host name, sorted, at most [`MAX_COOKIE_ORIGINS`] of them.
    pub origins: Vec<String>,
}

/// The most origins a [`StoredCookieSummary`] lists: a login session spans a
/// few sites, so this bounds what a hostile payload can put on a surface.
pub const MAX_COOKIE_ORIGINS: usize = 32;

/// What this device knows about an account's stored credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialMetadata {
    /// No credential is stored for the account.
    Missing,
    /// The credential is encrypted at rest and was not decrypted.
    Sealed,
    /// The credential is stored in the clear but is not a JSON document this
    /// module can read (or is implausibly large).
    Unreadable,
    /// The credential was read.
    Readable(StoredCredentialMetadata),
}

/// The metadata of a captured browser session (`BrowserSessionView` of the
/// credentials REST API): only its soonest cookie expiry is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserSessionMetadata {
    /// Soonest persistent cookie expiry, when known.
    pub expiry_hint: Option<DateTime<Utc>>,
}

impl StoredCredentialMetadata {
    /// Extract the metadata of `agent`'s stored credential `payload`.
    ///
    /// Recognized shapes (`specs/Account-Limits-Dashboard.md`
    /// § `account_credential_facts`):
    ///
    /// * Claude Code OAuth, `claudeAiOauth.{expiresAt, refreshTokenExpiresAt,
    ///   subscriptionType}`;
    /// * a minted setup token (`CLAUDE_CODE_OAUTH_TOKEN` or `setup_token`, or
    ///   `token_kind: "setup-token"`), whose `expires_at` is the issued-token
    ///   expiry;
    /// * Codex/OpenAI OAuth (`tokens.access_token`, `oauth.access_token`,
    ///   `access_token`), whose access token is a JWT with an `exp` claim
    ///   ([RFC 7519 §4.1.4](https://www.rfc-editor.org/rfc/rfc7519#section-4.1.4));
    ///   the ChatGPT plan comes from the id token's
    ///   `https://api.openai.com/auth.chatgpt_plan_type` claim;
    /// * Gemini OAuth, `oauth_creds.json.expiry_date` or a bare `expiry_date`;
    /// * agy (Antigravity) OAuth, `token.expiry`;
    /// * a browser session (`cookies` or `session_cookies`), whose earliest
    ///   persistent cookie expiry (`expires`, `expiry` or `expirationDate`)
    ///   is the session expiry, or a top-level `expiry_hint`;
    /// * any other payload with a top-level `expiresAt`/`expires_at`: an
    ///   access expiry for an OAuth payload, else an issued-token expiry.
    ///
    /// An API key states no expiry, so every column stays `None`.
    pub fn from_payload(agent: AgentSoftware, payload: &Value) -> Self {
        let kind = CredentialKind::classify_deep(&agent, payload);
        let mut metadata = StoredCredentialMetadata {
            kind: Some(kind),
            renewable: has_refresh_token(payload),
            plan_tier: plan_tier_of(payload),
            ..StoredCredentialMetadata::default()
        };

        if let Some(oauth) = payload.get("claudeAiOauth") {
            metadata.access_expires_at = timestamp_at(oauth, &["expiresAt"])
                .or_else(|| timestamp_at(oauth, &["expires_at"]));
            metadata.refresh_expires_at = timestamp_at(oauth, &["refreshTokenExpiresAt"])
                .or_else(|| timestamp_at(oauth, &["refresh_token_expires_at"]));
            return metadata;
        }

        let top_level_expiry = timestamp_at(payload, &["expiresAt"])
            .or_else(|| timestamp_at(payload, &["expires_at"]));
        if is_setup_token(payload) {
            metadata.issued_token_expires_at = top_level_expiry;
            return metadata;
        }

        if let Some(cookies) = payload.get("cookies").or_else(|| payload.get("session_cookies")) {
            metadata.cookies = Some(cookie_summary(cookies));
            metadata.session_expires_at = earliest_cookie_expiry(cookies)
                .into_iter()
                .chain(timestamp_at(payload, &["expiry_hint"]))
                .chain(top_level_expiry)
                .min();
            return metadata;
        }

        metadata.access_expires_at = timestamp_at(payload, &["oauth_creds.json", "expiry_date"])
            .or_else(|| timestamp_at(payload, &["expiry_date"]))
            // agy (Antigravity) keeps a Go `oauth2.Token` under `token`; its
            // `expiry` (RFC 3339) is the access token's.
            .or_else(|| timestamp_at(payload, &["token", "expiry"]))
            .or_else(|| access_token_jwt(payload).and_then(jwt_expiry));
        metadata.refresh_expires_at = timestamp_at(payload, &["refresh_token_expires_at"])
            .or_else(|| timestamp_at(payload, &["refreshTokenExpiresAt"]))
            .or_else(|| timestamp_at(payload, &["tokens", "refresh_token_expires_at"]));
        if metadata.access_expires_at.is_none() {
            if let Some(expiry) = top_level_expiry {
                if metadata.renewable || has_access_token(payload) {
                    metadata.access_expires_at = Some(expiry);
                } else {
                    metadata.issued_token_expires_at = Some(expiry);
                }
            }
        }
        metadata
    }
}

/// Derive the credential facts of `account` on `device_id` at `now`.
///
/// * `credential`: the stored credential's metadata
///   ([`read_credential_metadata`]);
/// * `factors`: the account's enrolled factors ([`read_factor_metadata`]);
/// * `browser_session`: a captured browser session's metadata, when the
///   caller holds one; its expiry hint and the payload's cookies give the
///   earlier of the two.
///
/// The registry is only read. `last_verified`, `last_verify_result` and
/// `plan_tier` are copied from `account.telemetry`; `telemetry.expires_at`
/// stands in for the payload's expiries when the payload could not be read
/// (encrypted at rest, or unreadable). Every expiry the provider does not
/// state stays `None`.
///
/// **Signed-in state**, first match wins: no stored credential is
/// `signed_out`; a re-login expiry (refresh token, issued token or browser
/// session, or the access token of a credential with no refresh token) in the
/// past is `signed_out`; then the last verification (`success` is
/// `signed_in`, `invalid` is `invalid`, `expired` is `signed_out`); then an
/// account whose registry status is `expired` is `signed_out`; else
/// `unknown`.
pub fn derive_credential_facts(
    account: &Account,
    credential: &CredentialMetadata,
    factors: &[FactorMetadata],
    browser_session: Option<&BrowserSessionMetadata>,
    device_id: &str,
    now: DateTime<Utc>,
) -> CredentialFacts {
    let telemetry = &account.telemetry;
    let stored = match credential {
        CredentialMetadata::Readable(stored) => Some(stored),
        _ => None,
    };
    let kind = account.credential_kind.or_else(|| stored.and_then(|stored| stored.kind));

    let mut expiries = Expiries::default();
    let mut renewable = None;
    match stored {
        Some(stored) => {
            expiries = Expiries {
                access: stored.access_expires_at,
                refresh: stored.refresh_expires_at,
                issued_token: stored.issued_token_expires_at,
                session: stored.session_expires_at,
            };
            renewable = Some(stored.renewable);
        }
        None => {
            if !matches!(credential, CredentialMetadata::Missing) {
                expiries.place_telemetry_expiry(account.agent, kind, telemetry.expires_at);
            }
        }
    }
    if let Some(hint) = browser_session.and_then(|session| session.expiry_hint) {
        expiries.session = Some(expiries.session.map_or(hint, |session| session.min(hint)));
    }

    let relogin_expiry = expiries.relogin(renewable);
    let signed_in = signed_in_state(account, credential, relogin_expiry, now);
    let refresh_urgency = kind.map(|kind| {
        let observation = LineageObservation {
            kind,
            reactive_unauthorized: telemetry.last_verify_result == Some(VerifyResult::Invalid),
            expires_at: relogin_expiry,
            rotation_policy: None,
        };
        urgency_fact(compute_refresh_urgency(
            &observation,
            now,
            Duration::minutes(RELOGIN_LEAD_TIME_MINUTES),
        ))
    });

    let id = account_id(account.agent, &account.name);
    let observed_at_ms = now.timestamp_millis();
    let seed = format!("credential_metadata/facts\0{id}\0{device_id}\0{observed_at_ms}");
    let mut factors: Vec<FactorFact> = factors
        .iter()
        .map(|factor| FactorFact {
            kind: factor.kind.clone(),
            label: factor.label.clone(),
            enrolled_at: factor.enrolled_at.timestamp_millis(),
        })
        .collect();
    factors.sort_by(|a, b| a.label.cmp(&b.label));

    CredentialFacts {
        account_id: id,
        device_id: device_id.to_string(),
        signed_in,
        credential_kind: kind.map(kind_fact),
        access_expires_at_ms: expiries.access.map(|at| at.timestamp_millis()),
        refresh_expires_at_ms: expiries.refresh.map(|at| at.timestamp_millis()),
        issued_token_expires_at_ms: expiries.issued_token.map(|at| at.timestamp_millis()),
        session_expires_at_ms: expiries.session.map(|at| at.timestamp_millis()),
        plan_tier: telemetry
            .plan_tier
            .clone()
            .or_else(|| stored.and_then(|stored| stored.plan_tier.clone())),
        last_verified_at_ms: telemetry.last_verified.map(|at| at.timestamp_millis()),
        last_verify_result: telemetry.last_verify_result.as_ref().map(verify_result_fact),
        refresh_urgency,
        factors,
        observed_at_ms,
        source: LimitSource::CredentialMetadata,
        observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
    }
}

/// Whether two derived facts say the same thing: every column except when
/// they were observed and their observation id. A recomputation that changes
/// nothing is not stored, so the dashboard's stream stays quiet.
pub fn same_facts(a: &CredentialFacts, b: &CredentialFacts) -> bool {
    let normalize = |facts: &CredentialFacts| CredentialFacts {
        observed_at_ms: 0,
        observation_id: ObservationId::derived(0, b""),
        ..facts.clone()
    };
    normalize(a) == normalize(b)
}

/// Read the metadata of `account`'s stored credential. An encrypted
/// credential is not opened ([`CredentialMetadata::Sealed`]); a credential in
/// the clear is parsed only to extract [`StoredCredentialMetadata`].
pub async fn read_credential_metadata(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<CredentialMetadata> {
    let path = crate::storage::credential_file_path(
        config,
        &account.name,
        &account.agent,
        account.encrypted,
    )?;
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CredentialMetadata::Missing);
        }
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Ok(CredentialMetadata::Unreadable);
    }
    if account.encrypted {
        return Ok(CredentialMetadata::Sealed);
    }
    if metadata.len() > MAX_CREDENTIAL_BYTES {
        return Ok(CredentialMetadata::Unreadable);
    }
    // The raw bytes hold the secret and are wiped when dropped; the parsed
    // `Value` lives only until `from_payload` has extracted the metadata.
    let bytes = zeroize::Zeroizing::new(tokio::fs::read(&path).await?);
    Ok(match serde_json::from_slice::<Value>(&bytes) {
        Ok(payload) => CredentialMetadata::Readable(StoredCredentialMetadata::from_payload(
            account.agent,
            &payload,
        )),
        Err(_) => CredentialMetadata::Unreadable,
    })
}

/// The plan tier `account` is recorded with on this host, as
/// [`derive_credential_facts`] takes it: the registry telemetry's, else the
/// one its stored credential names (Claude's `subscriptionType`, the ChatGPT
/// plan of a Codex id token). `Ok(None)` when neither states one, or the
/// credential is missing, sealed or not a document this module reads: the
/// account has no tier this host can state. `Err` only when the credential
/// file could not be read (an I/O error): the tier is then unknown, not
/// absent, so a caller that already knows the account's plan keeps it. The
/// remote proxy labels its `ah_llm_proxy_account_tokens_total` series with
/// the plan this resolves to (`specs/Remote-LLM-Proxy.md` § Metrics).
pub async fn account_plan_tier(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<Option<String>> {
    if let Some(tier) = account.telemetry.plan_tier.clone() {
        return Ok(Some(tier));
    }
    Ok(match read_credential_metadata(config, account).await? {
        CredentialMetadata::Readable(stored) => stored.plan_tier,
        CredentialMetadata::Missing
        | CredentialMetadata::Sealed
        | CredentialMetadata::Unreadable => None,
    })
}

/// The enrolled factors of the account named `account_name`, from the
/// non-secret `keys/{account}/two-factor/{label}.meta.json` sidecars, sorted
/// by label. The sealed `.enc` beside each one is never read. A sidecar that
/// does not parse is listed with kind `unknown` and its file's modification
/// time, so an enrolled factor is never hidden and the result stays the same
/// from one call to the next.
pub async fn read_factor_metadata(
    config: &CredentialsConfig,
    account_name: &str,
) -> Result<Vec<FactorMetadata>> {
    crate::validation::validate_account_name(account_name)?;
    let directory = config.keys_dir()?.join(account_name).join("two-factor");
    let mut entries = match tokio::fs::read_dir(&directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut factors = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let file_name = entry.file_name();
        let Some(label) = file_name.to_str().and_then(|name| name.strip_suffix(".meta.json"))
        else {
            continue;
        };
        let metadata = entry.metadata().await?;
        if !metadata.is_file() {
            continue;
        }
        factors.push(read_factor_sidecar(&entry.path(), label, &metadata).await?);
    }
    factors.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(factors)
}

async fn read_factor_sidecar(
    path: &Path,
    label: &str,
    metadata: &std::fs::Metadata,
) -> Result<FactorMetadata> {
    if metadata.len() <= MAX_FACTOR_SIDECAR_BYTES {
        let bytes = tokio::fs::read(path).await?;
        if let Ok(factor) = serde_json::from_slice::<FactorMetadata>(&bytes) {
            return Ok(factor);
        }
    }
    let enrolled_at = metadata
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    Ok(FactorMetadata {
        kind: "unknown".to_string(),
        label: label.to_string(),
        enrolled_at,
        credential_id: None,
        public_key_sec1: None,
        rp_id: None,
        origin: None,
        local_only: false,
        verified_at: None,
    })
}

/// The credential facts of every account of the registry `config` names, on
/// `device_id` at `now`. Fails only when the registry cannot be loaded; an
/// account whose credential or factors cannot be read is derived as far as
/// its metadata allows ([`CredentialMetadata::Unreadable`], no factors).
///
/// No captured browser session is consulted beyond the stored credential's
/// own cookies: the daemon keeps no `BrowserSessionView` of its own yet.
pub async fn derive_registry_credential_facts(
    config: &CredentialsConfig,
    device_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<CredentialFacts>> {
    let registry = crate::storage::load_registry(config).await?;
    let mut facts = Vec::with_capacity(registry.accounts.len());
    for account in &registry.accounts {
        let id = account_id(account.agent, &account.name);
        let credential = read_credential_metadata(config, account).await.unwrap_or_else(|_| {
            // The error is not logged: a path is all it could add, and the
            // account id says which credential it was.
            tracing::debug!(account_id = %id, "account limits: stored credential unreadable");
            CredentialMetadata::Unreadable
        });
        let factors = read_factor_metadata(config, &account.name).await.unwrap_or_else(|_| {
            tracing::debug!(account_id = %id, "account limits: factor sidecars unreadable");
            Vec::new()
        });
        facts.push(derive_credential_facts(
            account,
            &credential,
            &factors,
            None,
            device_id,
            now,
        ));
    }
    Ok(facts)
}

// ---------------------------------------------------------------------------
// Derivation helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Expiries {
    access: Option<DateTime<Utc>>,
    refresh: Option<DateTime<Utc>>,
    issued_token: Option<DateTime<Utc>>,
    session: Option<DateTime<Utc>>,
}

impl Expiries {
    /// Place the registry's `telemetry.expires_at` (set by verification from
    /// the credential or the provider) of `agent`'s credential in the column
    /// `kind` implies.
    ///
    /// A long-lived issued token of a provider whose refresh tokens are
    /// reusable ([`RefreshTokenSemantics::Reusable`]: Gemini CLI, agy) is an
    /// OAuth login rather than a minted token: `classify_deep` gives it that
    /// kind because its refresh token may be shared, and its stated expiry is
    /// the hour-long access token's. In the issued-token column it would
    /// become the re-login expiry and show a refreshable login as signed out
    /// an hour after its last refresh.
    fn place_telemetry_expiry(
        &mut self,
        agent: AgentSoftware,
        kind: Option<CredentialKind>,
        expires_at: Option<DateTime<Utc>>,
    ) {
        let Some(expires_at) = expires_at else {
            return;
        };
        match kind {
            Some(CredentialKind::BrowserSession) => self.session = Some(expires_at),
            Some(CredentialKind::LongLivedIssuedToken)
                if RefreshTokenSemantics::of(&agent) == RefreshTokenSemantics::Reusable =>
            {
                self.access = Some(expires_at)
            }
            Some(CredentialKind::LongLivedIssuedToken | CredentialKind::StaticKey) => {
                self.issued_token = Some(expires_at)
            }
            Some(CredentialKind::RotatingToken) | None => self.access = Some(expires_at),
        }
    }

    /// The expiry after which only a new login restores the credential: the
    /// refresh token's, else the issued token's, else the browser session's,
    /// else the access token's when the credential is known to carry no
    /// refresh token.
    fn relogin(&self, renewable: Option<bool>) -> Option<DateTime<Utc>> {
        self.refresh
            .or(self.issued_token)
            .or(self.session)
            .or(if renewable == Some(false) {
                self.access
            } else {
                None
            })
    }
}

fn signed_in_state(
    account: &Account,
    credential: &CredentialMetadata,
    relogin_expiry: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> SignedInState {
    if matches!(credential, CredentialMetadata::Missing) {
        return SignedInState::SignedOut;
    }
    if relogin_expiry.is_some_and(|expiry| expiry <= now) {
        return SignedInState::SignedOut;
    }
    match account.telemetry.last_verify_result {
        Some(VerifyResult::Success) => return SignedInState::SignedIn,
        Some(VerifyResult::Invalid) => return SignedInState::Invalid,
        Some(VerifyResult::Expired) => return SignedInState::SignedOut,
        Some(VerifyResult::Error | VerifyResult::Skipped) | None => {}
    }
    if account.status == AccountStatus::Expired {
        return SignedInState::SignedOut;
    }
    SignedInState::Unknown
}

pub(crate) fn kind_fact(kind: CredentialKind) -> CredentialKindFact {
    match kind {
        CredentialKind::StaticKey => CredentialKindFact::StaticKey,
        CredentialKind::LongLivedIssuedToken => CredentialKindFact::LongLivedIssuedToken,
        CredentialKind::RotatingToken => CredentialKindFact::RotatingToken,
        CredentialKind::BrowserSession => CredentialKindFact::BrowserSession,
    }
}

pub(super) fn verify_result_fact(result: &VerifyResult) -> VerifyResultFact {
    match result {
        VerifyResult::Success => VerifyResultFact::Success,
        VerifyResult::Expired => VerifyResultFact::Expired,
        VerifyResult::Invalid => VerifyResultFact::Invalid,
        VerifyResult::Error => VerifyResultFact::Error,
        VerifyResult::Skipped => VerifyResultFact::Skipped,
    }
}

fn urgency_fact(urgency: RefreshUrgency) -> RefreshUrgencyFact {
    match urgency {
        RefreshUrgency::None => RefreshUrgencyFact::None,
        RefreshUrgency::RotationDue => RefreshUrgencyFact::RotationDue,
        RefreshUrgency::ExpiryReLogin => RefreshUrgencyFact::ExpiryReLogin,
        RefreshUrgency::ReactiveInvalidation => RefreshUrgencyFact::ReactiveInvalidation,
    }
}

// ---------------------------------------------------------------------------
// Payload helpers: each returns a timestamp, a flag or a plan name, never a
// secret value.
// ---------------------------------------------------------------------------

fn value_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |cursor, key| cursor.get(*key))
}

fn timestamp_at(value: &Value, path: &[&str]) -> Option<DateTime<Utc>> {
    value_at(value, path).and_then(parse_timestamp)
}

fn non_empty_string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    value_at(value, path).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn is_setup_token(payload: &Value) -> bool {
    payload.get("CLAUDE_CODE_OAUTH_TOKEN").is_some()
        || payload.get("setup_token").is_some()
        || payload
            .get("token_kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.eq_ignore_ascii_case("setup-token"))
}

/// Whether the payload carries a non-empty refresh token where the agents
/// keep one.
fn has_refresh_token(payload: &Value) -> bool {
    const PATHS: [&[&str]; 7] = [
        &["refresh_token"],
        &["refreshToken"],
        &["claudeAiOauth", "refreshToken"],
        &["tokens", "refresh_token"],
        &["oauth", "refresh_token"],
        &["oauth_creds.json", "refresh_token"],
        &["token", "refresh_token"],
    ];
    PATHS.iter().any(|path| non_empty_string_at(payload, path).is_some())
}

fn has_access_token(payload: &Value) -> bool {
    access_token_jwt(payload).is_some()
}

/// The access token of an OpenAI-style OAuth payload, where Codex and the
/// generic OAuth shapes keep it.
fn access_token_jwt(payload: &Value) -> Option<&str> {
    const PATHS: [&[&str]; 4] = [
        &["tokens", "access_token"],
        &["oauth", "access_token"],
        &["access_token"],
        &["accessToken"],
    ];
    PATHS.iter().find_map(|path| non_empty_string_at(payload, path))
}

/// The claims of a JWS compact serialization
/// ([RFC 7515 §7.1](https://www.rfc-editor.org/rfc/rfc7515#section-7.1)),
/// decoded without verifying the signature: only times and a plan name are
/// read from them, and nothing is trusted for access.
pub fn jwt_claims(token: &str) -> Option<Value> {
    if token.len() > MAX_JWT_BYTES {
        return None;
    }
    let mut parts = token.split('.');
    let (_header, claims, _signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let decoded = zeroize::Zeroizing::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(claims.trim_end_matches('='))
            .ok()?,
    );
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    claims.is_object().then_some(claims)
}

/// The `exp` claim (NumericDate, seconds) of a JWT.
fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    let claims = jwt_claims(token)?;
    let exp = claims.get("exp")?;
    let seconds = exp.as_i64().or_else(|| exp.as_f64().map(|seconds| seconds as i64))?;
    Utc.timestamp_opt(seconds, 0).single()
}

/// The finer Claude plan a stored `rateLimitTier` names, beside a
/// `subscriptionType` of `max` that spans both Max plans (milestone AL48;
/// `specs/Account-Limits-Dashboard.md` § "Accounts with no 5-hour limit",
/// the plan tier table): Max 20x, renamed Ultra on 2026-10-30, and Max 5x,
/// renamed Max. `default_claude_max_20x` is the spelling the existing
/// fixtures show; the 5x spelling is its counterpart. Any other value keeps
/// the plain `max`.
const CLAUDE_MAX_RATE_LIMIT_TIERS: &[(&str, &str)] = &[
    ("default_claude_max_20x", "max_20x"),
    ("default_claude_max_5x", "max_5x"),
];

/// The plan the payload names: Claude's `claudeAiOauth.subscriptionType`
/// (made `max_20x` or `max_5x` by a known `rateLimitTier`, AL48), or the
/// ChatGPT plan of a Codex id token.
fn plan_tier_of(payload: &Value) -> Option<String> {
    let claude = non_empty_string_at(payload, &["claudeAiOauth", "subscriptionType"]).map(|plan| {
        let rate_limit_tier = non_empty_string_at(payload, &["claudeAiOauth", "rateLimitTier"]);
        match (plan, rate_limit_tier) {
            ("max", Some(tier)) => CLAUDE_MAX_RATE_LIMIT_TIERS
                .iter()
                .find(|(known, _)| *known == tier)
                .map_or(plan, |&(_, finer)| finer),
            _ => plan,
        }
        .to_string()
    });
    let chatgpt = || {
        let id_token = non_empty_string_at(payload, &["tokens", "id_token"])?;
        let claims = jwt_claims(id_token)?;
        non_empty_string_at(
            &claims,
            &["https://api.openai.com/auth", "chatgpt_plan_type"],
        )
        .map(str::to_string)
    };
    claude.or_else(chatgpt).filter(|plan| plausible_plan_name(plan))
}

/// A plan name is a short lowercase identifier (`max`, `pro`, `plus`,
/// `team`, `enterprise`, …). Anything else is not stored, so a field that
/// unexpectedly holds a secret never reaches the store.
fn plausible_plan_name(plan: &str) -> bool {
    !plan.is_empty()
        && plan.chars().count() <= MAX_PLAN_TIER_CHARS
        && plan
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The earliest persistent cookie expiry of a cookie list. Session cookies
/// (no expiry, `-1`, `0` or `"Session"`) are skipped.
fn earliest_cookie_expiry(cookies: &Value) -> Option<DateTime<Utc>> {
    cookies.as_array()?.iter().filter_map(cookie_expiry).min()
}

/// The count and origins of a cookie list (see [`StoredCookieSummary`]). Only
/// each cookie's `domain` is read, and only a value made of host-name
/// characters becomes an origin ([`is_host_name`]), so a malformed or hostile
/// field cannot carry other bytes onto a surface.
fn cookie_summary(cookies: &Value) -> StoredCookieSummary {
    let Some(list) = cookies.as_array() else {
        return StoredCookieSummary::default();
    };
    let mut origins: Vec<String> = list
        .iter()
        .filter_map(|cookie| cookie.get("domain")?.as_str())
        .map(|domain| domain.trim_start_matches('.').to_ascii_lowercase())
        .filter(|host| is_host_name(host))
        .map(|host| format!("https://{host}"))
        .collect();
    origins.sort();
    origins.dedup();
    origins.truncate(MAX_COOKIE_ORIGINS);
    StoredCookieSummary {
        count: list.len(),
        origins,
    }
}

/// Whether `host` is a plausible DNS host name: dot-separated labels of ASCII
/// letters, digits and inner hyphens, at most 63 bytes each and 253 in all
/// ([RFC 1123 §2.1](https://www.rfc-editor.org/rfc/rfc1123#section-2.1)).
fn is_host_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn cookie_expiry(cookie: &Value) -> Option<DateTime<Utc>> {
    // Chromium's `expires_utc` (microseconds since 1601) is not read: no stored
    // payload carries it, and its epoch differs.
    const FIELDS: [&str; 3] = ["expires", "expiry", "expirationDate"];
    let raw = FIELDS.iter().find_map(|field| cookie.get(*field))?;
    // `browser-credentials-migration`'s `CookieExpiry` serializes as
    // `"Session"` or `{"AtUnixSeconds": n}`.
    let raw = raw.get("AtUnixSeconds").unwrap_or(raw);
    match raw {
        Value::Number(number) if number.as_f64().is_some_and(|seconds| seconds > 0.0) => {
            parse_timestamp(raw)
        }
        Value::String(_) => parse_timestamp(raw),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(value: &Value) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
    }

    fn token(claims: &Value) -> String {
        format!("{}.{}.sig", encode(&json!({"alg": "none"})), encode(claims))
    }

    #[test]
    fn jwt_expiry_reads_exp_and_refuses_anything_else() {
        let exp = 1_900_000_000_i64;
        assert_eq!(
            jwt_expiry(&token(&json!({"exp": exp}))),
            Utc.timestamp_opt(exp, 0).single()
        );
        assert_eq!(
            jwt_expiry(&token(&json!({"exp": 1_900_000_000.75}))),
            Utc.timestamp_opt(exp, 0).single(),
            "a fractional NumericDate is truncated"
        );
        assert_eq!(jwt_expiry(&token(&json!({"sub": "no-exp"}))), None);
        assert_eq!(jwt_expiry(&token(&json!({"exp": "soon"}))), None);
        assert_eq!(jwt_expiry("not-a-jwt"), None);
        assert_eq!(jwt_expiry("a.b"), None, "two segments are not a JWS");
        assert_eq!(
            jwt_expiry(&format!("{}.extra", token(&json!({"exp": exp})))),
            None,
            "a JWE-like five-part token is not read"
        );
        assert_eq!(jwt_expiry("a.%%%.c"), None, "invalid base64url");
        assert_eq!(
            jwt_expiry(&format!("h.{}.s", encode(&json!([1, 2])))),
            None,
            "claims must be an object"
        );
        let oversized = format!("h.{}.s", "A".repeat(MAX_JWT_BYTES));
        assert_eq!(jwt_expiry(&oversized), None);
    }

    #[test]
    fn plan_names_are_short_lowercase_identifiers() {
        for plan in [
            "max",
            "pro",
            "plus",
            "team",
            "enterprise",
            "max_5x",
            "free-tier",
        ] {
            assert!(plausible_plan_name(plan), "{plan}");
        }
        for plan in [
            "",
            "Max",
            "sk-ant-oat01-ABCDEF",
            "a plan",
            "abcdefghijklmnopqrstuvwxyz0123456789",
        ] {
            assert!(!plausible_plan_name(plan), "{plan}");
        }
        let payload = json!({"claudeAiOauth": {
            "accessToken": "fixture",
            "subscriptionType": "sk-ant-oat01-NOT-A-PLAN"
        }});
        assert_eq!(
            StoredCredentialMetadata::from_payload(AgentSoftware::Claude, &payload).plan_tier,
            None
        );
    }

    /// AL48: a Claude `max` login's `rateLimitTier` tells the two Max plans
    /// apart (Max 20x is now Ultra, Max 5x is now Max); without one, or with
    /// one this version does not know, the plan stays `max`, and another
    /// plan is not touched.
    #[test]
    fn test_al48_a_claude_max_plan_is_refined_by_its_rate_limit_tier() {
        let plan = |subscription: &str, tier: Option<&str>| {
            let mut oauth = json!({"accessToken": "fixture", "subscriptionType": subscription});
            if let Some(tier) = tier {
                oauth["rateLimitTier"] = json!(tier);
            }
            StoredCredentialMetadata::from_payload(
                AgentSoftware::Claude,
                &json!({"claudeAiOauth": oauth}),
            )
            .plan_tier
        };
        assert_eq!(
            plan("max", Some("default_claude_max_20x")).as_deref(),
            Some("max_20x")
        );
        assert_eq!(
            plan("max", Some("default_claude_max_5x")).as_deref(),
            Some("max_5x")
        );
        assert_eq!(plan("max", None).as_deref(), Some("max"));
        assert_eq!(
            plan("max", Some("default_claude_invented")).as_deref(),
            Some("max")
        );
        assert_eq!(
            plan("pro", Some("default_claude_max_20x")).as_deref(),
            Some("pro")
        );
    }

    #[test]
    fn cookie_expiries_skip_session_cookies_and_read_every_spelling() {
        let at = |seconds: i64| Utc.timestamp_opt(seconds, 0).single();
        let cookies = json!([
            {"expires": -1},
            {"expires": 0},
            {"expiry": "Session"},
            {"expires": "Session"},
            {"expirationDate": 1_900_000_500.5},
            {"expires": {"AtUnixSeconds": 1_900_000_400_i64}},
            {"expiry": 1_900_000_600_i64},
            {"name": "no-expiry"}
        ]);
        assert_eq!(earliest_cookie_expiry(&cookies), at(1_900_000_400));
        assert_eq!(earliest_cookie_expiry(&json!([{"expires": -1}])), None);
        assert_eq!(earliest_cookie_expiry(&json!({"not": "a list"})), None);
    }

    #[test]
    fn cookie_summaries_count_cookies_and_keep_only_host_name_origins() {
        let payload = json!({"cookies": [
            {"domain": ".example.com", "name": "sid", "value": "COOKIE-VALUE-MARKER"},
            {"domain": "example.com", "name": "other"},
            {"domain": "Login.Example.ORG"},
            {"domain": "evil.example.com/path?x=COOKIE-VALUE-MARKER"},
            {"domain": "-bad-.example.com"},
            {"domain": ""},
            {"domain": 42},
            {"name": "no-domain"}
        ]});
        let metadata = StoredCredentialMetadata::from_payload(AgentSoftware::Claude, &payload);
        let summary = metadata.cookies.expect("a browser session has a cookie summary");
        assert_eq!(summary.count, 8);
        assert_eq!(
            summary.origins,
            ["https://example.com", "https://login.example.org"]
        );
        assert!(!format!("{summary:?}").contains("COOKIE-VALUE-MARKER"));

        // Bounded however many domains the payload names.
        let many: Vec<Value> =
            (0..100).map(|i| json!({"domain": format!("h{i:03}.example.com")})).collect();
        let summary = cookie_summary(&Value::Array(many));
        assert_eq!(summary.count, 100);
        assert_eq!(summary.origins.len(), MAX_COOKIE_ORIGINS);

        // Not a browser session: no summary at all.
        let oauth = json!({"claudeAiOauth": {"expiresAt": 1_900_000_000_000_i64}});
        assert_eq!(
            StoredCredentialMetadata::from_payload(AgentSoftware::Claude, &oauth).cookies,
            None
        );
        assert_eq!(
            cookie_summary(&json!({"not": "a list"})),
            StoredCookieSummary::default()
        );
    }

    #[test]
    fn top_level_expiries_follow_the_payload_shape() {
        let at = Utc.timestamp_opt(1_900_000_000, 0).single();
        // A PAT with an expiry and no refresh token: an issued token.
        let pat = StoredCredentialMetadata::from_payload(
            AgentSoftware::Copilot,
            &json!({"token": "fixture", "expires_at": "2030-03-17T17:46:40Z"}),
        );
        assert_eq!(pat.issued_token_expires_at, at);
        assert_eq!(pat.access_expires_at, None);
        // A generic OAuth payload: an access token.
        let oauth = StoredCredentialMetadata::from_payload(
            AgentSoftware::Opencode,
            &json!({"access_token": "fixture", "expiresAt": 1_900_000_000_000_i64}),
        );
        assert_eq!(oauth.access_expires_at, at);
        assert!(!oauth.renewable);
        // agy's Go `oauth2.Token`: an access expiry, renewable.
        let agy = StoredCredentialMetadata::from_payload(
            AgentSoftware::AntiGravity,
            &json!({"auth_method": "consumer", "token": {"access_token": "fixture",
                    "refresh_token": "fixture", "expiry": "2030-03-17T17:46:40Z"}}),
        );
        assert_eq!(agy.access_expires_at, at);
        assert_eq!(agy.issued_token_expires_at, None);
        assert!(agy.renewable);
        // An API key states nothing.
        let key = StoredCredentialMetadata::from_payload(
            AgentSoftware::Claude,
            &json!({"ANTHROPIC_API_KEY": "fixture"}),
        );
        assert_eq!(key.kind, Some(CredentialKind::StaticKey));
        assert_eq!(
            (
                key.access_expires_at,
                key.refresh_expires_at,
                key.issued_token_expires_at,
                key.session_expires_at
            ),
            (None, None, None, None)
        );
    }

    /// A sealed login's `telemetry.expires_at` goes to the column its kind
    /// implies. A Gemini OAuth login is a long-lived issued token (Google
    /// refresh tokens are reusable) whose stated expiry is the access
    /// token's: past it, the login is not signed out, because the refresh
    /// token renews it. A minted Claude setup token's expiry is the
    /// issued-token expiry, and past it the account is signed out.
    #[test]
    fn sealed_expiries_follow_the_kind_and_the_refresh_semantics() {
        let now = Utc.timestamp_opt(1_900_000_000, 0).single().expect("now");
        let expired = now - Duration::minutes(10);
        let sealed = |name: &str, agent| {
            let mut account = Account::new(name.to_string(), agent);
            account.encrypted = true;
            account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
            account.telemetry.expires_at = Some(expired);
            account
        };
        let derive = |account: &Account| {
            derive_credential_facts(
                account,
                &CredentialMetadata::Sealed,
                &[],
                None,
                "dev-unit",
                now,
            )
        };

        let gemini = derive(&sealed("gemini-login", AgentSoftware::Gemini));
        assert_eq!(
            gemini.access_expires_at_ms,
            Some(expired.timestamp_millis())
        );
        assert_eq!(gemini.issued_token_expires_at_ms, None);
        assert_eq!(gemini.signed_in, SignedInState::Unknown);

        let setup = derive(&sealed("claude-setup", AgentSoftware::Claude));
        assert_eq!(
            setup.issued_token_expires_at_ms,
            Some(expired.timestamp_millis())
        );
        assert_eq!(setup.access_expires_at_ms, None);
        assert_eq!(setup.signed_in, SignedInState::SignedOut);
    }
}
