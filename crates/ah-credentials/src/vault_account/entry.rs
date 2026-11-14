// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault objects of the two-level model (`specs/Vault-Account-Credentials.md`
//! § Data model and vault objects, decisions Q83 and Q87):
//!
//! | Object | One per | Written by | Secret |
//! | --- | --- | --- | --- |
//! | Account entry `acct/<name>/<agent>` | account | any device (lifecycle, descriptive) | the primary reusable credential, if any |
//! | Credential entry `cred/<name>/<agent>/<id>` ([`CredentialEntry`]) | credential | its holder (custody); any device (lifecycle) | never a non-reusable one |
//! | Credential status `credstatus/<name>/<agent>/<id>` ([`CredentialStatus`]) | non-reusable credential | its holder only | none |
//!
//! The account entry keeps the wire shape older releases read
//! ([`crate::RegistryVaultPayload`], format `ah-registry-credential/v1`) and
//! gains [`AccountEntryMeta`] under `entry`. Older releases parse the
//! envelope without `deny_unknown_fields`, so they ignore `entry`, and they
//! filter vault objects by the `acct_` prefix, so they never open a `cred_`
//! or `credstatus_` object at all.

use chrono::{DateTime, Utc};
use rand::RngCore as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::identity::AccountIdentity;
use crate::kind::CredentialKind;
use crate::types::{AgentSoftware, HolderRecord};

/// The `format` of a credential entry.
pub const ACCOUNT_CREDENTIAL_FORMAT: &str = "ah-account-credential/v1";

/// The `format` of a credential status object.
pub const CREDENTIAL_STATUS_FORMAT: &str = "ah-credential-status/v1";

/// How many recent refresh-token hashes a status object keeps (Q87).
pub const RECENT_REFRESH_TOKEN_HASHES: usize = 8;

/// `secret_in` of the primary reusable credential: its secret is the account
/// entry's `credential`.
pub const SECRET_IN_ACCOUNT_ENTRY: &str = "account-entry";

/// The lifecycle state of an account or credential entry. The order is the
/// lifecycle merge order of decision Q71: a later state wins within one
/// generation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum EntryState {
    /// In use.
    Active,
    /// Listed, with no secret anywhere (`ah credentials retire`).
    Retired,
    /// Gone (a deletion tombstone).
    Removed,
}

impl EntryState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
            Self::Removed => "removed",
        }
    }
}

/// What a holder does with a non-reusable credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HolderServes {
    /// The custodian's remote LLM proxy serves it; no local launch uses it.
    LlmProxy,
    /// The holder's own agents use it.
    Device,
}

impl HolderServes {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlmProxy => "llm-proxy",
            Self::Device => "device",
        }
    }
}

/// The custody state of a holder record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HolderCustody {
    /// The holder has it.
    Held,
    /// A handover to the named holder is in flight (Q72).
    HandoverPending,
}

impl HolderCustody {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::HandoverPending => "handover-pending",
        }
    }
}

/// Whether several devices may use a credential at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialReuse {
    /// A rotating token family: exactly one holder (`RefreshTokenSemantics::Rotating`).
    NonReusable,
    /// An API key, setup token or Google login: sealed for every device.
    Reusable,
}

impl CredentialReuse {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NonReusable => "non-reusable",
            Self::Reusable => "reusable",
        }
    }
}

/// How a credential came to be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MintedBy {
    /// The agent's own login, run by `add`, `mint` or `login`.
    SignIn,
    /// The device-code flow (`mint --device-code`).
    DeviceCode,
    /// An unattended login (Credential-Automation, stored factors).
    UnattendedLogin,
    /// `ah credentials import`.
    Import,
    /// Adoption on the custodian (Q77, Q80).
    Adoption,
    /// Recorded from a login that existed before this design (Q91).
    Migration,
    /// A handover (kept from the first record; a handover changes the
    /// holder, not this).
    Handover,
}

impl MintedBy {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign-in",
            Self::DeviceCode => "device-code",
            Self::UnattendedLogin => "unattended-login",
            Self::Import => "import",
            Self::Adoption => "adoption",
            Self::Migration => "migration",
            Self::Handover => "handover",
        }
    }
}

/// What the two-level model adds to an account entry's envelope (the
/// `entry` object; `specs/Vault-Account-Credentials.md` § The account entry).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountEntryMeta {
    /// A counter inside the sealed plaintext (Q71): a device never installs
    /// a lower one than it has recorded, so the relay cannot roll an entry
    /// back.
    pub revision: u64,
    /// The lifecycle state.
    pub state: EntryState,
    /// When it was retired.
    #[serde(default)]
    pub retired_at: Option<DateTime<Utc>>,
    /// When this version was written, and by which device.
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub updated_by: String,
    /// When the descriptive fields (`aliases`) last changed.
    #[serde(default)]
    pub descriptive_updated_at: Option<DateTime<Utc>>,
    /// The account's identity (Q82); set once.
    #[serde(default)]
    pub identity: Option<AccountIdentity>,
    /// The credential whose secret the envelope carries (the primary
    /// reusable credential), or `None`.
    #[serde(default)]
    pub primary_credential: Option<String>,
    /// Set on the removed entry of an account merged into another (Q82
    /// rule 5).
    #[serde(default)]
    pub merged_into: Option<String>,
}

impl AccountEntryMeta {
    /// The first version of an active account's entry, written by `device`.
    pub fn first(device: &str, identity: AccountIdentity, now: DateTime<Utc>) -> Self {
        Self {
            revision: 1,
            state: EntryState::Active,
            retired_at: None,
            updated_at: now,
            updated_by: device.to_string(),
            descriptive_updated_at: None,
            identity: Some(identity),
            primary_credential: None,
            merged_into: None,
        }
    }
}

/// The account a credential entry belongs to: its name, agent and
/// generation (`created`; a credential of an earlier generation is never
/// listed under a re-added account).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialAccountRef {
    pub name: String,
    pub agent: AgentSoftware,
    pub created: DateTime<Utc>,
}

/// What a credential is (fixed when it is recorded; decision Q88).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialInfo {
    /// `c-` and 12 random hex digits; never reused.
    pub id: String,
    /// Unique among the account's credentials; what the CLI shows and a
    /// credential selector names.
    pub label: String,
    /// `non-reusable` or `reusable`.
    pub kind: CredentialReuse,
    /// The recorded kind, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
    pub minted_at: DateTime<Utc>,
    /// The vault device it was recorded on.
    #[serde(default)]
    pub minted_on: String,
    pub minted_by: MintedBy,
    /// SHA-256 of the refresh token it had when it was first recorded: it
    /// identifies a copy taken at that moment (Q84). Never updated by a
    /// refresh. Empty for a reusable credential.
    #[serde(default)]
    pub family_sha256: String,
    /// The credential's own identity hash (Q82), empty when unknown.
    #[serde(default)]
    pub provider_account_sha256: String,
}

/// The lifecycle of a credential entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialEntryMeta {
    pub revision: u64,
    pub state: EntryState,
    #[serde(default)]
    pub retired_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub updated_by: String,
}

/// A credential entry `cred/<name>/<agent>/<id>`
/// (`specs/Vault-Account-Credentials.md` § The credential entry).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialEntry {
    /// Always [`ACCOUNT_CREDENTIAL_FORMAT`].
    pub format: String,
    pub account: CredentialAccountRef,
    pub credential: CredentialInfo,
    /// The holder record of a non-reusable credential (custody fields only;
    /// [`HolderRecord::custody_only`]); `None` for a reusable one.
    #[serde(default)]
    pub holder: Option<HolderRecord>,
    /// A non-primary reusable credential's sealed secret; always `None` for
    /// a non-reusable one.
    #[serde(default)]
    pub secret: Option<Value>,
    /// [`SECRET_IN_ACCOUNT_ENTRY`] for the primary reusable credential.
    #[serde(default)]
    pub secret_in: Option<String>,
    pub entry: CredentialEntryMeta,
}

impl CredentialEntry {
    /// Parse sealed plaintext; `None` for anything that is not a credential
    /// entry, or that carries a non-reusable secret (which no shared object
    /// may carry: such an object is never read).
    pub fn parse(plaintext: &[u8]) -> Option<Self> {
        let entry: Self = serde_json::from_slice(plaintext).ok()?;
        (entry.format == ACCOUNT_CREDENTIAL_FORMAT
            && !(entry.credential.kind == CredentialReuse::NonReusable && entry.secret.is_some()))
        .then_some(entry)
    }

    /// The bytes that get sealed.
    pub fn to_bytes(&self) -> crate::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// The vault object id of this entry.
    pub fn object_id(&self) -> String {
        credential_entry_id(&self.account.name, self.account.agent, &self.credential.id)
    }

    /// Whether this is a non-reusable credential.
    pub fn is_non_reusable(&self) -> bool {
        self.credential.kind == CredentialReuse::NonReusable
    }

    /// Whether `device` is its holder.
    pub fn is_held_by(&self, device: &str) -> bool {
        self.holder.as_ref().is_some_and(|holder| holder.device == device)
    }
}

/// The vault object id `cred/<name>/<agent>/<id>`, sanitized as
/// [`ah_vault`] sanitizes every id (`credential_object_id` there; the
/// spelling is repeated here because this crate does not depend on the vault
/// crate, and a test pins the two together on the CLI side).
pub fn credential_entry_id(name: &str, agent: AgentSoftware, credential: &str) -> String {
    sanitize(&format!("cred/{name}/{}/{credential}", agent.cli_arg()))
}

/// The vault object id `credstatus/<name>/<agent>/<id>`.
pub fn credential_status_id(name: &str, agent: AgentSoftware, credential: &str) -> String {
    sanitize(&format!(
        "credstatus/{name}/{}/{credential}",
        agent.cli_arg()
    ))
}

/// Whether `id` is the object id of a credential entry or a status object of
/// the account `(name, agent)`. Credential ids have a fixed shape
/// ([`new_credential_id`]), which makes the sanitized id unambiguous.
pub fn is_credential_object_of(id: &str, name: &str, agent: AgentSoftware) -> bool {
    [
        credential_entry_id(name, agent, ""),
        credential_status_id(name, agent, ""),
    ]
    .iter()
    .any(|prefix| id.strip_prefix(prefix.as_str()).is_some_and(is_credential_id))
}

/// Whether `text` has the shape of a credential id (`c-` and 12 lowercase
/// hex digits).
pub fn is_credential_id(text: &str) -> bool {
    text.strip_prefix("c-").is_some_and(|hex| {
        hex.len() == 12 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A fresh credential id: `c-` and 12 random hex digits.
pub fn new_credential_id() -> String {
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("c-{}", hex::encode(bytes))
}

/// The domain separator of [`claim_credential_id`].
const CLAIM_ID_DOMAIN: &str = "ah-credential-claim/v1";

/// The id of the credential a **claim** records for a login that already
/// exists (decisions Q69 and Q92: the automatic claim of a device's first
/// sync, an adoption, the claim of a copy sealed before Q59): `c-` and the
/// first 12 hex digits of `SHA-256(domain \n name \n agent \n created \n
/// family_sha256)`.
///
/// A claim is a statement about one **token family**, so two devices that
/// claim the same family (the same login, materialized on both from a
/// sealed copy, or copied by hand) write the **same** credential entry. The
/// relay then orders the two writes: the first claim is stored at version 1
/// and the second is refused with `409`, which is the compare-and-set of
/// Q69 ("every claim is written against the object version it read"). With
/// two random ids both claims would be stored and the family would have two
/// holders.
///
/// The id has the shape of a random one ([`is_credential_id`]) and reveals
/// nothing the entry does not already carry (`family_sha256` is in it). It
/// is never reused: a second claim of a family the account already records
/// is refused (`refresh_token_shared`), and another generation of the
/// account (`created`) gives another id. A login whose refresh token is not
/// known (`family_sha256` empty) gets a random id ([`new_credential_id`]).
pub fn claim_credential_id(
    name: &str,
    agent: AgentSoftware,
    created: DateTime<Utc>,
    family_sha256: &str,
) -> String {
    use sha2::Digest as _;
    if family_sha256.is_empty() {
        return new_credential_id();
    }
    let mut hasher = sha2::Sha256::new();
    for part in [
        CLAIM_ID_DOMAIN,
        name,
        agent.cli_arg(),
        &created.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        family_sha256,
    ] {
        hasher.update(part.as_bytes());
        hasher.update(b"\n");
    }
    format!("c-{}", &hex::encode(hasher.finalize())[..12])
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}

/// The refresh state a status object reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HolderStateReport {
    /// `ok`, `refreshing`, `refresh_unavailable`, `needs_login`,
    /// `reuse_detected`, `secret_missing`, or for `serves = "device"` the
    /// account's registry status (`active`, `expired`, `error`).
    pub state: String,
    /// Since when.
    pub since: DateTime<Utc>,
    /// Why, when the state alone does not say.
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub last_refresh: Option<DateTime<Utc>>,
    #[serde(default)]
    pub access_expires_at: Option<DateTime<Utc>>,
}

/// One limit window a status object summarizes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusLimit {
    pub window: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub used_percent: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
    pub observed_at: DateTime<Utc>,
}

/// The account a status object reports on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusAccountRef {
    pub name: String,
    pub agent: AgentSoftware,
}

/// A credential status object `credstatus/<name>/<agent>/<id>` (Q87): only
/// the credential's holder writes it, and a reader uses it only while
/// `device` and `custody_since` equal the credential entry's holder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialStatus {
    /// Always [`CREDENTIAL_STATUS_FORMAT`].
    pub format: String,
    pub account: StatusAccountRef,
    pub credential_id: String,
    /// The holder that wrote it.
    pub device: String,
    /// The holder record's `since` it was written under.
    pub custody_since: DateTime<Utc>,
    /// Grows with each write of one custody; a reader never installs a
    /// lower one.
    pub sequence: u64,
    pub reported_at: DateTime<Utc>,
    pub holder_state: HolderStateReport,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub limits: Vec<StatusLimit>,
    /// SHA-256 of each of the last [`RECENT_REFRESH_TOKEN_HASHES`] refresh
    /// tokens the holder obtained or observed, newest first (Q84's copy
    /// check).
    #[serde(default)]
    pub recent_refresh_token_sha256: Vec<String>,
}

impl CredentialStatus {
    /// Parse sealed plaintext; `None` for anything else.
    pub fn parse(plaintext: &[u8]) -> Option<Self> {
        let status: Self = serde_json::from_slice(plaintext).ok()?;
        (status.format == CREDENTIAL_STATUS_FORMAT).then_some(status)
    }

    /// The bytes that get sealed.
    pub fn to_bytes(&self) -> crate::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// The vault object id of this status object.
    pub fn object_id(&self) -> String {
        credential_status_id(&self.account.name, self.account.agent, &self.credential_id)
    }

    /// Whether this status was written under the custody `holder` records.
    pub fn matches_holder(&self, holder: &HolderRecord) -> bool {
        self.device == holder.device && self.custody_since == holder.since
    }

    /// Whether a new seal is due against the last one sealed (`previous`):
    /// the state or plan changed, the recent hashes changed, or the last
    /// seal is an hour old (the heartbeat of Q70).
    pub fn differs_enough_from(&self, previous: &Self) -> bool {
        self.holder_state.state != previous.holder_state.state
            || self.holder_state.reason != previous.holder_state.reason
            || self.plan != previous.plan
            || self.recent_refresh_token_sha256 != previous.recent_refresh_token_sha256
            || self.device != previous.device
            || self.custody_since != previous.custody_since
            || self.reported_at - previous.reported_at >= chrono::Duration::hours(1)
    }
}

/// Put `hash` first in `recent`, keeping at most
/// [`RECENT_REFRESH_TOKEN_HASHES`] distinct hashes, newest first.
pub fn remember_refresh_token_hash(recent: &[String], hash: &str) -> Vec<String> {
    let mut next = Vec::with_capacity(RECENT_REFRESH_TOKEN_HASHES);
    if !hash.is_empty() {
        next.push(hash.to_string());
    }
    for old in recent {
        if next.len() == RECENT_REFRESH_TOKEN_HASHES {
            break;
        }
        if !next.contains(old) {
            next.push(old.clone());
        }
    }
    next
}

/// Fixtures shared by this crate's tests.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    use chrono::TimeZone as _;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 26, hour, 0, 0).unwrap()
    }

    /// A non-reusable credential held by the custodian for the proxy.
    pub(crate) fn credential_entry() -> CredentialEntry {
        let mut holder = HolderRecord::new("dev-custodian", "ab".repeat(32));
        holder.since = at(9);
        holder.device_name = Some("proxy-host".into());
        holder.serves = Some(HolderServes::LlmProxy);
        holder.custody = Some(HolderCustody::Held);
        CredentialEntry {
            format: ACCOUNT_CREDENTIAL_FORMAT.into(),
            account: CredentialAccountRef {
                name: "work-a".into(),
                agent: AgentSoftware::Codex,
                created: at(8),
            },
            credential: CredentialInfo {
                id: "c-3f9a1c2b7d10".into(),
                label: "proxy-host".into(),
                kind: CredentialReuse::NonReusable,
                credential_kind: Some(CredentialKind::RotatingToken),
                minted_at: at(9),
                minted_on: "dev-custodian".into(),
                minted_by: MintedBy::Migration,
                family_sha256: "cd".repeat(32),
                provider_account_sha256: "ef".repeat(32),
            },
            holder: Some(holder),
            secret: None,
            secret_in: None,
            entry: CredentialEntryMeta {
                revision: 3,
                state: EntryState::Active,
                retired_at: None,
                updated_at: at(9),
                updated_by: "dev-custodian".into(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::credential_entry;
    use super::*;
    use crate::test_utils::TestLog;
    use serde_json::json;

    #[test]
    fn credential_entry_round_trips_in_the_specified_shape() {
        let log = TestLog::new("vault_entry_credential_round_trip");
        let entry = credential_entry();
        let bytes = entry.to_bytes().unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        log.append(format!(
            "keys: {:?}",
            value.as_object().map(|o| o.keys().collect::<Vec<_>>())
        ));
        assert_eq!(value["format"], "ah-account-credential/v1");
        assert_eq!(value["credential"]["kind"], "non-reusable");
        assert_eq!(value["credential"]["minted_by"], "migration");
        assert_eq!(value["holder"]["serves"], "llm-proxy");
        assert_eq!(value["holder"]["custody"], "held");
        assert_eq!(value["account"]["agent"], "Codex");
        assert!(value["secret"].is_null());
        // The refresh state of the holder record never travels.
        assert!(value["holder"].get("last_refresh").is_none());
        assert_eq!(CredentialEntry::parse(&bytes), Some(entry.clone()));
        assert_eq!(entry.object_id(), "cred_work-a_codex_c-3f9a1c2b7d10");
        assert!(is_credential_object_of(
            &entry.object_id(),
            "work-a",
            AgentSoftware::Codex
        ));
        assert!(!is_credential_object_of(
            &entry.object_id(),
            "work",
            AgentSoftware::Codex
        ));
        assert!(!is_credential_object_of(
            "acct_work-a_codex",
            "work-a",
            AgentSoftware::Codex
        ));
    }

    #[test]
    fn a_credential_entry_carrying_a_non_reusable_secret_is_never_read() {
        let _log = TestLog::new("vault_entry_no_non_reusable_secret");
        let mut entry = credential_entry();
        entry.secret = Some(json!({"tokens": {"refresh_token": "fake"}}));
        assert_eq!(CredentialEntry::parse(&entry.to_bytes().unwrap()), None);
        assert_eq!(
            CredentialEntry::parse(b"{\"format\":\"something-else\"}"),
            None
        );
    }

    #[test]
    fn credential_ids_have_one_shape() {
        let _log = TestLog::new("vault_entry_credential_ids");
        let id = new_credential_id();
        assert!(is_credential_id(&id), "{id}");
        assert_ne!(id, new_credential_id());
        assert!(!is_credential_id("c-XYZ"));
        assert!(!is_credential_id("c-3f9a1c2b7d1"));
    }

    /// Two claims of one token family name one credential entry, so the
    /// relay's compare-and-set orders them (Q69); another family, account
    /// or generation names another; an unknown family gets a random id.
    #[test]
    fn claims_of_one_family_name_one_credential() {
        let _log = TestLog::new("vault_entry_claim_ids");
        let created = credential_entry().account.created;
        let id = claim_credential_id("work-a", AgentSoftware::Codex, created, &"ab".repeat(32));
        assert!(is_credential_id(&id), "{id}");
        assert_eq!(
            id,
            claim_credential_id("work-a", AgentSoftware::Codex, created, &"ab".repeat(32))
        );
        for other in [
            claim_credential_id("work-a", AgentSoftware::Codex, created, &"cd".repeat(32)),
            claim_credential_id("work-b", AgentSoftware::Codex, created, &"ab".repeat(32)),
            claim_credential_id("work-a", AgentSoftware::Grok, created, &"ab".repeat(32)),
            claim_credential_id(
                "work-a",
                AgentSoftware::Codex,
                created + chrono::Duration::seconds(1),
                &"ab".repeat(32),
            ),
        ] {
            assert_ne!(id, other);
        }
        let unknown = claim_credential_id("work-a", AgentSoftware::Codex, created, "");
        assert!(is_credential_id(&unknown));
        assert_ne!(
            unknown,
            claim_credential_id("work-a", AgentSoftware::Codex, created, "")
        );
    }

    #[test]
    fn status_objects_keep_eight_recent_hashes_newest_first() {
        let _log = TestLog::new("vault_entry_status_hashes");
        let mut recent = Vec::new();
        for n in 0..10 {
            recent = remember_refresh_token_hash(&recent, &format!("h{n}"));
        }
        assert_eq!(recent.len(), RECENT_REFRESH_TOKEN_HASHES);
        assert_eq!(recent[0], "h9");
        assert_eq!(recent[7], "h2");
        // Observing the same token again does not repeat it.
        let again = remember_refresh_token_hash(&recent, "h9");
        assert_eq!(again, recent);
    }
}
