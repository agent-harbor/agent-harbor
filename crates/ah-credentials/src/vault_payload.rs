// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plaintext that a **registry credential** is sealed as inside a vault
//! object — the bridge between the local account registry
//! (`accounts.toml` + `keys/{account}/{agent}.{json,enc}`) and the sealed
//! objects (`vault/objects/<id>.json`) that `ah-vault-sync-client` moves through
//! the blind relay.
//!
//! ## Why an envelope, and not the raw registry bytes
//!
//! A vault object only carries an opaque id (`object_id(account, agent)`,
//! sanitized, so not reliably invertible) and ciphertext. A second device that
//! pulls the object must be able to recreate the *account entry* — agent kind,
//! account name, aliases, credential kind, at-rest encryption preference — not
//! just the secret bytes, otherwise `ah credentials list` and
//! `ah agent start --account` (which both read `accounts.toml`) never see it.
//! So the sealed plaintext is a small, versioned JSON document:
//!
//! ```json
//! {
//!   "format": "ah-registry-credential/v1",
//!   "account": { "name": "work", "agent": "Claude", "aliases": [],
//!                "encrypted": false, "credential_kind": "long-lived-issued-token",
//!                "created": "…", "status": "active" },
//!   "credential": { …the decrypted canonical registry payload… },
//!   "last_refresh": "…RFC 3339…",
//!   "expiresAt": "…RFC 3339…"
//! }
//! ```
//!
//! ## Why the *decrypted* credential is sealed
//!
//! A registry entry may be stored as `.enc` — passphrase-AEAD ciphertext
//! produced by [`crate::crypto::encrypt_credential_data`] under a key derived
//! from a passphrase with a per-file salt. Sealing that ciphertext would make
//! the vault object usable only by someone who *also* knows that registry
//! passphrase, and would double-encrypt under two unrelated key hierarchies. The
//! vault object is already protected by a per-secret DEK wrapped under the UMK
//! (which every enrolled device can unwrap), so the canonical decrypted JSON is
//! sealed and `account.encrypted` records the *origin's at-rest preference*; the
//! receiving device re-applies it locally when it materializes the entry.
//!
//! ## Freshness mirrors
//!
//! `ah_vault_sync_client::conflict::resolve` decides push conflicts by reading
//! top-level `last_refresh` and `expiresAt`/`expires_at` from the decrypted
//! object plaintext. The envelope therefore mirrors the credential's own
//! freshness signals at the top level so last-writer-wins keeps working on
//! envelopes exactly as it did on raw registry payloads.

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kind::CredentialKind;
use crate::types::{Account, AccountStatus, AgentSoftware, HealthTelemetry, HolderRecord};

/// The `format` tag every registry-credential envelope carries. A sealed object
/// whose plaintext lacks this exact tag is a legacy raw payload (or a different
/// object family) and is never materialized into the registry.
pub const REGISTRY_VAULT_PAYLOAD_FORMAT: &str = "ah-registry-credential/v1";

/// The account metadata a receiving device needs to recreate the registry
/// entry. Telemetry, `last_used`, and other per-device runtime state are
/// deliberately excluded: they describe *this* device's use of the account, not
/// the account itself, and would otherwise churn the sealed object on every
/// launch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryAccountMeta {
    /// Account name (the `keys/{account}/` directory).
    pub name: String,
    /// The agent this credential authenticates.
    pub agent: AgentSoftware,
    /// Alternative identifiers (globally unique in a registry).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Whether the origin device stored this credential encrypted at rest.
    #[serde(default)]
    pub encrypted: bool,
    /// The recorded credential-kind classification, when the origin had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
    /// Agent Browser Profile hint for browser-backed telemetry, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile: Option<String>,
    /// When the account was first created on the origin device.
    pub created: DateTime<Utc>,
    /// The origin's account status.
    pub status: AccountStatus,
    /// The account's standing record (`specs/Account-Onboarding.md` § The
    /// standing record): the field that carries it between devices. Absent
    /// in an older release's write and for an account whose standing is
    /// `active` with no source; every site that meets two copies merges
    /// them with [`crate::standing::merge_standing`]
    /// ([`RegistryVaultPayload::absorb_standing`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<crate::standing::AccountStanding>,
}

/// The sealed plaintext of a registry credential vault object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryVaultPayload {
    /// Always [`REGISTRY_VAULT_PAYLOAD_FORMAT`].
    pub format: String,
    /// Account metadata needed to recreate the registry entry.
    pub account: RegistryAccountMeta,
    /// The decrypted canonical registry payload (what `keys/{account}/{agent}.json`
    /// holds, or what `.enc` decrypts to).
    pub credential: Value,
    /// Freshness mirror read by the sync conflict resolver: the credential's own
    /// `last_refresh` when it has one, otherwise when the registry entry was last
    /// written on the origin device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<String>,
    /// Freshness mirror: the credential's expiry, when it carries one.
    #[serde(default, rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// A **holder tombstone** (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held
    /// logins): the account is held by one device alone, and this object
    /// carries no credential (`credential` is `null`). It always wins a sync
    /// conflict (`ah_vault_sync_client::conflict::resolve`), and `pull`
    /// retires local copies of the account when it sees one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tombstone: bool,
    /// The holder record of a tombstone: which device holds the login, and
    /// the SHA-256 of the refresh token handed over, which finds the copies
    /// to retire (inside the vault encryption, never in a server field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HolderRecord>,
    /// A **deletion tombstone** (Self-Hosted-Fleet G9c,
    /// `specs/Credential-Minting-and-Sync.md` § Deleting an account across
    /// devices): when the account was removed by the operator. Set together with
    /// `tombstone` (`credential` is `null`, no holder). It wins a sync conflict
    /// against a copy of the account created before this moment, so a removed
    /// account is not brought back by a device that has not seen the removal; an
    /// account created after it (the operator re-added the name) wins instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Utc>>,
    /// The vault device a handover object is addressed to (§ How a login
    /// reaches the proxy host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_to: Option<String>,
    /// The two-level model's account-entry fields (revision, lifecycle,
    /// identity, primary credential; `specs/Vault-Account-Credentials.md`
    /// § The account entry). Absent in a write of an older release, which
    /// the merge of decision Q71 treats as such.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<crate::vault_account::AccountEntryMeta>,
}

impl RegistryVaultPayload {
    /// Build the envelope for `account` holding `credential` (the decrypted
    /// registry payload). `observed_at` is when the registry entry was last
    /// written (its file mtime); it backs `last_refresh` only when the credential
    /// carries no intrinsic `last_refresh`.
    pub fn from_account(
        account: &Account,
        credential: Value,
        observed_at: Option<DateTime<Utc>>,
    ) -> Self {
        let last_refresh = intrinsic_last_refresh(&credential)
            .or(observed_at)
            .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        let expires_at = intrinsic_expiry(&credential)
            .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        let mut aliases = account.aliases.clone();
        aliases.sort();
        aliases.dedup();
        Self {
            format: REGISTRY_VAULT_PAYLOAD_FORMAT.to_string(),
            account: RegistryAccountMeta {
                name: account.name.clone(),
                agent: account.agent,
                aliases,
                encrypted: account.encrypted,
                credential_kind: account.credential_kind,
                browser_profile: account.browser_profile.clone(),
                created: account.created,
                status: account.status.clone(),
                standing: account.standing.clone().filter(|standing| !standing.is_default()),
            },
            credential,
            last_refresh,
            expires_at,
            tombstone: false,
            holder: None,
            handover_to: None,
            deleted_at: None,
            entry: None,
        }
    }

    /// The holder tombstone of `account`, held by `holder.device`: the
    /// account metadata and the holder record, no credential. Its
    /// `last_refresh` is when custody started, so of two tombstones the newer
    /// custody wins a conflict.
    pub fn tombstone(account: &Account, holder: HolderRecord) -> Self {
        let mut payload = Self::from_account(account, Value::Null, None);
        payload.account.status = AccountStatus::Active;
        payload.last_refresh =
            Some(holder.since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        payload.expires_at = None;
        payload.tombstone = true;
        payload.holder = Some(holder);
        payload
    }

    /// The deletion tombstone of `account`, removed by the operator at
    /// `deleted_at`: the account metadata, no credential, no holder. Its
    /// `last_refresh` is the removal time, so of two tombstones the later
    /// removal wins a conflict.
    pub fn deletion_tombstone(account: &Account, deleted_at: DateTime<Utc>) -> Self {
        let mut payload = Self::from_account(account, Value::Null, None);
        payload.account.status = AccountStatus::Active;
        payload.last_refresh = Some(deleted_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        payload.expires_at = None;
        payload.tombstone = true;
        payload.deleted_at = Some(deleted_at);
        payload
    }

    /// Whether this envelope is a deletion tombstone (as opposed to a holder
    /// tombstone or a live credential).
    pub fn is_deletion(&self) -> bool {
        self.tombstone && self.deleted_at.is_some()
    }

    /// Whether this is a **holder tombstone**: no credential, a holder, no
    /// removal. Every release reads it as "a single holder has this login".
    pub fn is_holder_tombstone(&self) -> bool {
        self.tombstone && self.deleted_at.is_none() && self.holder.is_some()
    }

    /// The lifecycle state the entry stands for: its `entry.state` when it
    /// has one, else what an older release's shape means (a deletion
    /// tombstone is removed, anything else active).
    pub fn lifecycle_state(&self) -> crate::vault_account::EntryState {
        match &self.entry {
            Some(entry) => entry.state,
            None if self.is_deletion() => crate::vault_account::EntryState::Removed,
            None => crate::vault_account::EntryState::Active,
        }
    }

    /// Parse sealed plaintext as an envelope. Returns `None` for anything that is
    /// not a `ah-registry-credential/v1` document (legacy raw payloads, service
    /// secrets, TOTP seeds, …) so callers can skip them without failing a sync.
    pub fn parse(plaintext: &[u8]) -> Option<Self> {
        let payload: Self = serde_json::from_slice(plaintext).ok()?;
        (payload.format == REGISTRY_VAULT_PAYLOAD_FORMAT).then_some(payload)
    }

    /// Serialize to the bytes that get sealed.
    pub fn to_bytes(&self) -> crate::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Whether two envelopes describe the same account and the same secret.
    ///
    /// Freshness mirrors are excluded on purpose: they are derived (partly from a
    /// file mtime), so comparing them would make every re-materialized entry look
    /// "changed" and re-seal it, bumping the object version for nothing.
    /// `created`/`status` are excluded for the same reason — they are not the
    /// credential.
    pub fn same_content(&self, other: &Self) -> bool {
        if !crate::vault_account::same_entry_meta(self.entry.as_ref(), other.entry.as_ref()) {
            return false;
        }
        // The standing is the account's own, shared state (not derived), so
        // a changed record must be sealed again, tombstone or not.
        if self.standing() != other.standing() {
            return false;
        }
        if self.tombstone || other.tombstone {
            return self.tombstone == other.tombstone
                && self.account.name == other.account.name
                && self.account.agent == other.account.agent
                && self.holder.as_ref().map(|h| (&h.device, h.since))
                    == other.holder.as_ref().map(|h| (&h.device, h.since));
        }
        self.account.name == other.account.name
            && self.account.agent == other.account.agent
            && self.account.aliases == other.account.aliases
            && self.account.credential_kind == other.account.credential_kind
            && self.credential == other.credential
    }

    /// The standing record this envelope carries (the default, `active`
    /// with no source, when it carries none).
    pub fn standing(&self) -> crate::standing::AccountStanding {
        self.account.standing.clone().unwrap_or_default()
    }

    /// Merge `other` (another copy of the account's record: the registry's,
    /// or a concurrent envelope's) into this envelope's record with the one
    /// merge rule ([`crate::standing::merge_standing`]). Returns whether the
    /// record changed.
    pub fn absorb_standing(&mut self, other: Option<&crate::standing::AccountStanding>) -> bool {
        let merged = crate::standing::merge_standing(self.account.standing.as_ref(), other);
        let changed = merged != self.account.standing;
        self.account.standing = merged;
        changed
    }

    /// Whether the sealed credential is a **rotating** OAuth credential: its
    /// declared kind is executor-scoped, or it carries a refresh token
    /// somewhere in its (possibly nested) shape (Claude
    /// `claudeAiOauth.refreshToken`, Codex `tokens.refresh_token`) whose
    /// provider rotates refresh tokens
    /// ([`CredentialKind::refresh_token_rotates`]).
    ///
    /// It also covers the other single-holder logins of
    /// [`crate::held::is_single_holder_login`] (an OpenCode ChatGPT or
    /// SuperGrok entry, whose refresh token sits under `refresh`).
    ///
    /// Syncing a rotating credential to a second machine is hazardous: when
    /// one copy refreshes, providers that enforce refresh-token reuse
    /// detection invalidate the other. Such a credential is therefore never
    /// sealed for every device of a vault, nor materialized from one
    /// (decisions Q50, Q59 and Q60 of `specs/Remote-LLM-Proxy.md`). A Google
    /// login (agy, Gemini CLI) keeps one refresh token valid across
    /// refreshes, so it is not rotating here unless its account was recorded
    /// with an executor-scoped kind.
    pub fn is_rotating(&self) -> bool {
        crate::held::is_single_holder_login(
            self.account.agent,
            self.account.credential_kind,
            &self.credential,
        )
    }

    /// The registry [`Account`] a receiving device creates for this envelope.
    /// Device-local runtime state starts fresh (`last_used = now`, empty
    /// telemetry); `created` is clamped so `last_used >= created` holds even under
    /// clock skew between devices (the registry schema rejects the reverse).
    pub fn to_account(&self) -> Account {
        let now = Utc::now();
        let created = self.account.created.min(now);
        Account {
            name: self.account.name.clone(),
            agent: self.account.agent,
            aliases: self.account.aliases.clone(),
            encrypted: self.account.encrypted,
            browser_profile: self.account.browser_profile.clone(),
            created,
            last_used: now,
            status: self.account.status.clone(),
            telemetry: HealthTelemetry::default(),
            credential_kind: self.account.credential_kind,
            // Which server holds a login mailbox is this device's record of
            // its own setup, not part of the synced credential.
            login_mailbox_server: None,
            // Custody is the receiving device's own state and is never synced
            // (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins).
            holder: None,
            // The vault view is the projection's to write
            // (`crate::vault_account`), never the materialized copy's.
            credentials: Vec::new(),
            vault: None,
            // An operator's note is this host's own (`ah credentials note`),
            // never part of the synced credential.
            note: None,
            note_at_ms: None,
            // The standing is the account's, shared through the vault.
            standing: self.account.standing.clone(),
        }
    }
}

/// The credential's own "last refreshed" moment, if it records one (Codex
/// `auth.json` writes a top-level RFC 3339 `last_refresh`).
fn intrinsic_last_refresh(credential: &Value) -> Option<DateTime<Utc>> {
    credential.get("last_refresh").and_then(parse_timestamp)
}

/// The credential's own expiry, across the shapes AH stores:
///
/// - top-level `expiresAt` / `expires_at` (setup-token, generic OAuth);
/// - Claude `.credentials.json`: `claudeAiOauth.expiresAt` (epoch millis);
/// - Gemini multi-file payload: `oauth_creds.json.expiry_date` (epoch millis);
/// - bare Gemini `oauth_creds.json`: `expiry_date`.
fn intrinsic_expiry(credential: &Value) -> Option<DateTime<Utc>> {
    let candidates: [&[&str]; 6] = [
        &["expiresAt"],
        &["expires_at"],
        &["claudeAiOauth", "expiresAt"],
        &["claudeAiOauth", "expires_at"],
        &["oauth_creds.json", "expiry_date"],
        &["expiry_date"],
    ];
    candidates.iter().find_map(|path| {
        let mut cursor = credential;
        for key in *path {
            cursor = cursor.get(*key)?;
        }
        parse_timestamp(cursor)
    })
}

/// Parse an RFC 3339 string or an epoch number (seconds or milliseconds —
/// anything above 10^12 is taken as milliseconds, which covers every date past
/// 2001 in millis and every plausible date in seconds).
pub(crate) fn parse_timestamp(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::String(s) => DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&Utc)),
        Value::Number(n) => {
            let raw = n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?;
            if raw > 1_000_000_000_000 {
                Utc.timestamp_millis_opt(raw).single()
            } else {
                Utc.timestamp_opt(raw, 0).single()
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use serde_json::json;

    fn account(agent: AgentSoftware) -> Account {
        let mut account = Account::new("work".to_string(), agent);
        account.add_alias("w2".to_string());
        account.add_alias("w1".to_string());
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        account
    }

    #[test]
    fn envelope_round_trips_account_metadata_and_credential() {
        let log = TestLog::new("vault_payload_round_trip");
        let credential = json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-example",
            "token_kind": "setup-token",
            "expires_at": "2027-10-12T00:00:00Z",
        });
        let mut origin = account(AgentSoftware::Claude);
        origin.encrypted = true;
        let payload = RegistryVaultPayload::from_account(&origin, credential.clone(), None);
        let bytes = payload.to_bytes().expect("serialize");
        let parsed = RegistryVaultPayload::parse(&bytes).expect("parses as envelope");
        log.append(format!("format={}", parsed.format));

        assert_eq!(parsed, payload);
        assert_eq!(parsed.credential, credential);
        assert_eq!(parsed.account.aliases, vec!["w1", "w2"], "aliases sorted");
        assert_eq!(parsed.expires_at.as_deref(), Some("2027-10-12T00:00:00Z"));

        let recreated = parsed.to_account();
        assert_eq!(recreated.name, "work");
        assert_eq!(recreated.agent, AgentSoftware::Claude);
        assert!(recreated.encrypted, "encrypted preference round-trips");
        assert_eq!(
            recreated.credential_kind,
            Some(CredentialKind::LongLivedIssuedToken)
        );
        assert!(recreated.last_used >= recreated.created);
    }

    #[test]
    fn legacy_raw_payloads_are_not_envelopes() {
        let _log = TestLog::new("vault_payload_legacy");
        assert!(RegistryVaultPayload::parse(br#"{"agent":"codex","auth":{}}"#).is_none());
        assert!(RegistryVaultPayload::parse(b"not json").is_none());
        let wrong_format = json!({
            "format": "something-else/v9",
            "account": {"name":"a","agent":"Codex","created":"2026-01-01T00:00:00Z","status":"active"},
            "credential": {},
        });
        assert!(RegistryVaultPayload::parse(&serde_json::to_vec(&wrong_format).unwrap()).is_none());
    }

    #[test]
    fn freshness_mirrors_follow_the_credential_shape() {
        let _log = TestLog::new("vault_payload_freshness");
        let observed = DateTime::parse_from_rfc3339("2026-10-01T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        // Codex auth.json: intrinsic last_refresh wins over the file mtime.
        let codex = RegistryVaultPayload::from_account(
            &account(AgentSoftware::Codex),
            json!({"tokens": {"refresh_token": "r"}, "last_refresh": "2026-10-05T08:00:00Z"}),
            Some(observed),
        );
        assert_eq!(codex.last_refresh.as_deref(), Some("2026-10-05T08:00:00Z"));
        assert!(codex.expires_at.is_none());

        // Claude OAuth: millis expiry under claudeAiOauth; mtime backs last_refresh.
        let claude = RegistryVaultPayload::from_account(
            &account(AgentSoftware::Claude),
            json!({"claudeAiOauth": {"accessToken": "a", "expiresAt": 1_791_763_200_000_i64}}),
            Some(observed),
        );
        assert_eq!(claude.last_refresh.as_deref(), Some("2026-10-01T10:00:00Z"));
        assert_eq!(claude.expires_at.as_deref(), Some("2026-10-12T00:00:00Z"));

        // Gemini multi-file payload: expiry under oauth_creds.json.
        let gemini = RegistryVaultPayload::from_account(
            &account(AgentSoftware::Gemini),
            json!({"oauth_creds.json": {"refresh_token": "r", "expiry_date": 1_791_763_200_000_i64}}),
            None,
        );
        assert_eq!(gemini.expires_at.as_deref(), Some("2026-10-12T00:00:00Z"));
        assert!(gemini.last_refresh.is_none());
    }

    #[test]
    fn same_content_ignores_derived_fields() {
        let _log = TestLog::new("vault_payload_same_content");
        let credential = json!({"api_key": "k"});
        let a = RegistryVaultPayload::from_account(
            &account(AgentSoftware::Grok),
            credential.clone(),
            Some(Utc::now()),
        );
        let mut b = a.clone();
        b.last_refresh = Some("1999-01-01T00:00:00Z".to_string());
        b.account.status = AccountStatus::Expired;
        assert!(a.same_content(&b));

        let mut c = a.clone();
        c.credential = json!({"api_key": "rotated"});
        assert!(!a.same_content(&c));
    }

    #[test]
    fn rotating_detection_sees_nested_refresh_tokens() {
        let _log = TestLog::new("vault_payload_rotating");
        let rotating = |agent: AgentSoftware, credential: Value| {
            let mut plain = account(agent);
            plain.credential_kind = None;
            RegistryVaultPayload::from_account(&plain, credential, None).is_rotating()
        };
        assert!(rotating(
            AgentSoftware::Claude,
            json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}})
        ));
        assert!(rotating(
            AgentSoftware::Codex,
            json!({"tokens": {"access_token": "a", "refresh_token": "r"}})
        ));
        // `grok login` keys its `auth.json` by `<issuer>::<client id>`, with
        // the refresh token one level down.
        assert!(rotating(
            AgentSoftware::Grok,
            json!({
                "https://auth.x.ai::fixture-client": {
                    "key": "a", "auth_mode": "oidc", "refresh_token": "r"
                }
            })
        ));
        assert!(!rotating(
            AgentSoftware::Claude,
            json!({"CLAUDE_CODE_OAUTH_TOKEN": "t", "token_kind": "setup-token"})
        ));
        assert!(!rotating(
            AgentSoftware::Codex,
            json!({"api_key": "k", "refresh_token": ""})
        ));
        // The ChatGPT and SuperGrok families stored under OpenCode (Q39)
        // keep the refresh token under `refresh`; OpenCode's static logins
        // (a Zen key, the non-rotating Copilot token) are shareable.
        assert!(rotating(
            AgentSoftware::Opencode,
            json!({"openai": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}})
        ));
        assert!(rotating(
            AgentSoftware::Opencode,
            json!({"xai": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}})
        ));
        assert!(!rotating(
            AgentSoftware::Opencode,
            json!({"opencode": {"type": "api", "key": "k"}})
        ));
        // OAuth logins OpenCode keeps that Agent Harbor does not serve
        // (Claude Pro/Max through `anthropic`, GitLab): their rotation is not
        // ruled out, so they are single-holder too, alone or beside a key.
        assert!(rotating(
            AgentSoftware::Opencode,
            json!({"anthropic": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}})
        ));
        assert!(rotating(
            AgentSoftware::Opencode,
            json!({
                "opencode": {"type": "api", "key": "k"},
                "gitlab": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}
            })
        ));
        assert!(!rotating(
            AgentSoftware::Opencode,
            json!({"anthropic": {"type": "oauth", "refresh": " ", "access": "a", "expires": 1}})
        ));
        assert!(!rotating(
            AgentSoftware::Opencode,
            json!({"github-copilot": {"type": "oauth", "refresh": "gho_t", "access": "gho_t", "expires": 0}})
        ));
        // Goose's `tokens.json` login (Q57) keeps it under `refresh_token`.
        assert!(rotating(
            AgentSoftware::Goose,
            json!({"access_token": "a", "refresh_token": "r", "expires_at": "2026-01-01T00:00:00Z"})
        ));
    }

    /// Google refresh tokens do not rotate, so a Google login carrying one is
    /// not rotating unless its account recorded an executor-scoped kind. The
    /// same shape under a rotating provider is rotating.
    #[test]
    fn google_logins_are_not_rotating_unless_declared() {
        let _log = TestLog::new("vault_payload_google_not_rotating");
        let agy = json!({
            "auth_method": "consumer",
            "token": {"access_token": "a", "refresh_token": "r"}
        });
        let gemini = json!({"oauth_creds.json": {"access_token": "a", "refresh_token": "r"}});
        let envelope = |agent: AgentSoftware, kind: Option<CredentialKind>, credential: &Value| {
            let mut origin = account(agent);
            origin.credential_kind = kind;
            RegistryVaultPayload::from_account(&origin, credential.clone(), None)
        };
        assert!(!envelope(AgentSoftware::AntiGravity, None, &agy).is_rotating());
        assert!(!envelope(AgentSoftware::Gemini, None, &gemini).is_rotating());
        // An account imported before the provider table, recorded rotating.
        assert!(
            envelope(
                AgentSoftware::AntiGravity,
                Some(CredentialKind::RotatingToken),
                &agy
            )
            .is_rotating()
        );
        // The same nested shape from a provider that rotates refresh tokens.
        assert!(envelope(AgentSoftware::Codex, None, &gemini).is_rotating());
    }

    #[test]
    fn created_in_the_future_is_clamped() {
        let _log = TestLog::new("vault_payload_clock_skew");
        let mut origin = account(AgentSoftware::Claude);
        origin.created = Utc::now() + chrono::Duration::minutes(30);
        let payload = RegistryVaultPayload::from_account(&origin, json!({}), None);
        let recreated = payload.to_account();
        assert!(recreated.last_used >= recreated.created);
    }
}
