// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-relay acknowledgement **floors** (`specs/Credential-Threat-Model.md`
//! control 8, [`crate::integrity`]): the version each configured relay vault
//! last acknowledged to this device for each object, kept apart from the
//! sync-state ledger so that a floor belongs to the relay that acknowledged it.
//!
//! ## The configured relay vault
//!
//! Floors are keyed by a [`RelayIdentity`], built **only from what the client
//! configures**, never from anything the relay sends:
//!
//! - the origin of the transport's configured base URL (`scheme://host[:port]`,
//!   the default port left out): the server the client is configured with;
//! - the vault the client is configured to sync there
//!   ([`crate::VaultSyncClient::with_configured_vault`]), by default the tenant
//!   (org) the transport is configured to send (`X-Tenant-Id`), if any.
//!
//! The bearer token is issued and renewed by the relay's own server, so its
//! claims are **never** part of the key: a relay able to change the key could
//! give itself fresh floors whenever it wanted to roll an object back. Only a
//! configuration change (another server, another vault) starts fresh floors,
//! for the relay vault it names. The first pass under it reports that
//! ([`crate::SyncReport::fresh_relay`]), and the floors of the relay vault
//! left behind apply again when the configuration returns to it.
//!
//! ## The token identity
//!
//! The identity the token names (its org, `tenant_id` else `org_id`, and its
//! user, `sub`; read without verifying the token) is recorded with the floors
//! on the first pass against a configured relay vault, and compared on every
//! pass after it. A token that names another identity (renewed by the relay's
//! server for another org or user) refuses the pass
//! ([`crate::SyncError::RelayIdentityChanged`]) and keeps the floors: it never
//! starts fresh ones. Only the explicit user action
//! [`crate::VaultSyncClient::accept_relay_identity`] records the new identity,
//! and the floors still apply after it. What a relay says about itself in its
//! answers (that it was reset, or serves another vault) is not read at all:
//! its answers are held to the floors like any other.
//!
//! ## The store
//!
//! `vault/relay-floors.json` lives beside the ledger and shares its lifecycle.
//! It is an owner-only file, replaced atomically, and read and written under
//! an exclusive lock (`vault/relay-floors.lock`), so two passes of one vault
//! (the daemon and `ah credentials sync`) never lose or lower each other's
//! floors. A floor only rises ([`never_lower`]): it is lowered only by the
//! explicit user action [`crate::integrity::accept_relay_loss`]. The floor of
//! an object the vault no longer holds (its ledger row removed, by a removal
//! or an unshare) is forgotten with it, as it was when the ledger held the
//! floors.
//!
//! A floor is a version the relay acknowledged, and relay versions are not
//! authenticated yet: see [`crate::integrity`] § "What floors cannot see yet".
//! Floors and the recorded token identity are also kept per device: they
//! start empty on each device and for each newly configured relay vault, so
//! the first pass trusts what the relay holds then (trust on first use), and
//! no device checks its floors against another device's.
//!
//! A vault synced before floors were kept per relay has no store. The first
//! pass creates it from the ledger: each version the ledger records as
//! acknowledged (`synced_version`) becomes a floor of the configured relay
//! vault that pass talks to.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ah_vault::{SyncState, Vault};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{Result, SyncError};
use crate::integrity::RelayIntegrityViolation;
use crate::transport::VaultSyncTransport;

/// File name of the floor store, in the vault directory beside the ledger.
pub const FLOORS_FILE: &str = "relay-floors.json";
/// File name of the lock that serializes every read-modify-write of the store.
const LOCK_FILE: &str = "relay-floors.lock";
/// The store format this client writes and reads.
const FORMAT_VERSION: u32 = 1;

/// The configured relay vault a floor was acknowledged by: the configured
/// server origin plus the configured vault (see the [module docs](self)).
/// Nothing a relay sends is part of it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RelayIdentity {
    /// `scheme://host[:port]` of the configured server.
    origin: String,
    /// The vault the client is configured to sync on that server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault: Option<String>,
}

impl RelayIdentity {
    /// The relay vault `transport` is configured for: the origin of its
    /// configured base URL, and the tenant it is configured to send, if any.
    pub fn configured(transport: &VaultSyncTransport) -> Self {
        Self {
            origin: origin_of(transport.base_url()),
            vault: transport.org_id().filter(|tenant| !tenant.is_empty()).map(str::to_string),
        }
    }

    /// The same server with the vault the caller's configuration names.
    pub(crate) fn with_vault(mut self, vault: String) -> Self {
        self.vault = Some(vault);
        self
    }

    /// The configured server's origin (`scheme://host[:port]`).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The configured vault on that server, if one is configured.
    pub fn vault(&self) -> Option<&str> {
        self.vault.as_deref()
    }
}

impl fmt::Display for RelayIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.origin)?;
        if let Some(vault) = &self.vault {
            write!(f, " (vault {vault})")?;
        }
        Ok(())
    }
}

/// `scheme://host[:port]` of `url`, the default port left out; the whole URL
/// for one without a tuple origin (which no relay transport uses).
fn origin_of(url: &Url) -> String {
    let origin = url.origin();
    if origin.is_tuple() {
        origin.ascii_serialization()
    } else {
        url.as_str().to_string()
    }
}

/// The vault identity a bearer token names: its claims, read **without
/// verifying** the token, the way the platform relay scopes a vault. It is
/// compared with the identity recorded for the configured relay vault, and is
/// never part of the floors' key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TokenIdentity {
    /// `tenant_id`, else `org_id`: the platform's tenant claim precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    org: Option<String>,
    /// `sub`: the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl TokenIdentity {
    /// The identity `bearer` names when it is a JWT (three dot-separated parts
    /// whose middle one is a base64url JSON object); none otherwise (an API
    /// key, an opaque token). See <https://www.rfc-editor.org/rfc/rfc7519#section-3>.
    pub(crate) fn of(bearer: &str) -> Self {
        let mut parts = bearer.split('.');
        let (Some(_header), Some(payload), Some(_signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Self::default();
        };
        let Some(json) = decode_base64url(payload) else {
            return Self::default();
        };
        let Ok(serde_json::Value::Object(claims)) = serde_json::from_slice(&json) else {
            return Self::default();
        };
        let text = |name: &str| {
            claims
                .get(name)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Self {
            org: text("tenant_id").or_else(|| text("org_id")),
            user: text("sub"),
        }
    }

    /// The claims `presented` changes against this recorded identity.
    fn changes_to(&self, presented: &Self) -> Vec<IdentityChange> {
        let mut changes = Vec::new();
        if self.org != presented.org {
            changes.push(IdentityChange {
                claim: "tenant_id/org_id",
                recorded: self.org.clone(),
                presented: presented.org.clone(),
            });
        }
        if self.user != presented.user {
            changes.push(IdentityChange {
                claim: "sub",
                recorded: self.user.clone(),
                presented: presented.user.clone(),
            });
        }
        changes
    }
}

/// A claim of the bearer token that names another identity than the one
/// recorded for the configured relay vault ([module docs](self)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityChange {
    /// The token claim: `tenant_id/org_id` (the org) or `sub` (the user).
    pub claim: &'static str,
    /// Its value recorded for the configured relay vault (`None`: absent).
    pub recorded: Option<String>,
    /// Its value in the token the pass presented (`None`: absent).
    pub presented: Option<String>,
}

impl fmt::Display for IdentityChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |value: &Option<String>| {
            value.as_deref().map_or("none".to_string(), |v| format!("{v:?}"))
        };
        write!(
            f,
            "the token's {} is {}, recorded {}",
            self.claim,
            shown(&self.presented),
            shown(&self.recorded)
        )
    }
}

/// The text of a refusal for `changes`, and the alerts the relay's listing
/// raised meanwhile (for [`crate::SyncError::RelayIdentityChanged`]).
pub(crate) fn describe_refusal(
    changes: &[IdentityChange],
    violations: &[RelayIntegrityViolation],
) -> String {
    let mut text = changes.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ");
    if !violations.is_empty() {
        text.push_str("; its listing also contradicts the floors: ");
        text.push_str(&crate::integrity::describe(violations));
    }
    text
}

/// Decode unpadded (or padded) base64url, the JWT segment encoding
/// (<https://www.rfc-editor.org/rfc/rfc4648#section-5>). `None` for any other
/// character, or a length no encoding produces. It only reads the claims that
/// name an identity, so it stays here rather than adding a dependency.
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let input = input.trim_end_matches('=');
    if input.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The floor after the relay acknowledged `version` over the floor `current`:
/// `None` when `version` is below it (an older answer, which must not lower
/// it: another pass already recorded a newer acknowledgement), otherwise the
/// new floor. A floor only rises.
pub(crate) fn never_lower(current: Option<u64>, version: u64) -> Option<u64> {
    match current {
        Some(floor) if version < floor => None,
        _ => Some(version),
    }
}

/// The store's content.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FloorFile {
    /// The store format.
    version: u32,
    /// The floors of each configured relay vault.
    #[serde(default)]
    relays: Vec<RelayFloors>,
}

/// What one configured relay vault acknowledged.
#[derive(Debug, Serialize, Deserialize)]
struct RelayFloors {
    relay: RelayIdentity,
    /// The identity the token named on the first pass against this relay
    /// vault (or the one the user accepted since).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<TokenIdentity>,
    /// Object id -> the version the relay acknowledged for it.
    #[serde(default)]
    floors: BTreeMap<String, u64>,
}

impl FloorFile {
    /// A store created from a ledger written before floors were kept per
    /// relay: its acknowledged versions become floors of `relay`.
    fn migrated(relay: &RelayIdentity, ledger: &SyncState) -> Self {
        let floors: BTreeMap<String, u64> = ledger
            .objects
            .iter()
            .filter_map(|(id, object)| {
                object.synced_version.filter(|version| *version >= 1).map(|v| (id.clone(), v))
            })
            .collect();
        Self {
            version: FORMAT_VERSION,
            relays: vec![RelayFloors {
                relay: relay.clone(),
                token: None,
                floors,
            }],
        }
    }
}

/// The floor store of one vault, locked for one relay vault. Holding it holds
/// the exclusive lock; dropping it releases the lock, and [`Self::save`]
/// persists what changed first.
pub(crate) struct LockedFloors {
    /// The open lock file; the lock is released when it closes.
    _lock: File,
    /// The store path.
    path: PathBuf,
    /// The relay vault whose floors this handle reads and changes.
    relay: RelayIdentity,
    file: FloorFile,
    /// Whether the content changed since it was read (or was migrated).
    dirty: bool,
    /// Whether the store held floors of other relay vaults only (see
    /// [`Loaded::fresh`]).
    fresh: bool,
}

/// The store as read from `path`, for `relay`: created from the ledger when it
/// does not exist yet (`migrated`), and without the floors of objects the
/// vault no longer holds (`forgot`: their ledger rows were removed, as a
/// removal or an unshare does, so the floors went with them, as when the
/// ledger kept them).
struct Loaded {
    file: FloorFile,
    migrated: bool,
    forgot: bool,
    /// The store held one relay vault in more than one entry (see
    /// [`merge_duplicate_entries`]).
    merged: bool,
    /// The store holds other relay vaults and not this one: the configuration
    /// changed to a relay vault this device never synced with.
    fresh: bool,
}

fn load(vault: &Vault, relay: &RelayIdentity, path: &Path) -> Result<Loaded> {
    let ledger = vault.read_sync_state()?;
    let (mut file, migrated) = match fs::read(path) {
        Ok(bytes) => {
            let file: FloorFile = serde_json::from_slice(&bytes)?;
            if file.version != FORMAT_VERSION {
                return Err(SyncError::Malformed(format!(
                    "{}: relay floor store format {} is not the format {FORMAT_VERSION} this \
                     client keeps",
                    path.display(),
                    file.version
                )));
            }
            (file, false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (FloorFile::migrated(relay, &ledger), true)
        }
        Err(error) => return Err(store_error(path, error)),
    };
    let merged = merge_duplicate_entries(&mut file.relays);
    let mut forgot = false;
    for entry in &mut file.relays {
        let before = entry.floors.len();
        entry.floors.retain(|id, _| ledger.objects.contains_key(id));
        forgot |= entry.floors.len() != before;
    }
    let fresh = !migrated
        && !file.relays.is_empty()
        && !file.relays.iter().any(|entry| entry.relay == *relay);
    Ok(Loaded {
        file,
        migrated,
        forgot,
        merged,
        fresh,
    })
}

/// Keep one entry per relay vault. A store holds two for one relay vault when
/// a client that also keyed floors by token claims wrote it (the claims are
/// not part of the key, so those entries name the same configured relay vault
/// now) or it was edited: they are merged, each floor at the highest version
/// any of them holds ([`never_lower`]) and the first recorded token identity
/// kept, so no floor is lost behind another entry. Returns whether any entry
/// was merged.
fn merge_duplicate_entries(relays: &mut Vec<RelayFloors>) -> bool {
    let mut kept: Vec<RelayFloors> = Vec::with_capacity(relays.len());
    let mut merged = false;
    for entry in relays.drain(..) {
        let Some(into) = kept.iter_mut().find(|kept| kept.relay == entry.relay) else {
            kept.push(entry);
            continue;
        };
        merged = true;
        if into.token.is_none() {
            into.token = entry.token;
        }
        for (id, version) in entry.floors {
            if let Some(floor) = never_lower(into.floors.get(&id).copied(), version) {
                into.floors.insert(id, floor);
            }
        }
    }
    *relays = kept;
    merged
}

/// A read-only view of the store for one relay vault (see [`peek`]).
pub(crate) struct Peeked {
    /// The relay vault's floors.
    pub(crate) floors: BTreeMap<String, u64>,
    /// Whether a configuration change starts fresh floors (see
    /// [`Loaded::fresh`]).
    pub(crate) fresh: bool,
    /// The claims the presented token changes against the recorded identity.
    pub(crate) changes: Vec<IdentityChange>,
}

/// The floors of `relay` as the store holds them now, and the claims
/// `presented` changes against its recorded identity, read without the lock
/// and without writing anything (the store is only ever replaced whole, so a
/// reader sees one complete version). A vault without a store reads the
/// floors its first pass would create from the ledger. For a read-only
/// preview (`--dry-run`).
pub(crate) fn peek(
    vault: &Vault,
    relay: &RelayIdentity,
    presented: &TokenIdentity,
) -> Result<Peeked> {
    let path = vault.paths().vault_dir().join(FLOORS_FILE);
    let loaded = load(vault, relay, &path)?;
    let entry = loaded.file.relays.into_iter().find(|entry| entry.relay == *relay);
    let changes = entry
        .as_ref()
        .and_then(|entry| entry.token.as_ref())
        .map(|recorded| recorded.changes_to(presented))
        .unwrap_or_default();
    Ok(Peeked {
        floors: entry.map(|entry| entry.floors).unwrap_or_default(),
        fresh: loaded.fresh,
        changes,
    })
}

/// Lock the floor store of `vault` and load it for `relay`, creating it from
/// the ledger when it does not exist yet. Blocks while another pass holds the
/// lock: every holder only reads and writes this small file, and never holds
/// it across a relay request.
pub(crate) fn lock(vault: &Vault, relay: &RelayIdentity) -> Result<LockedFloors> {
    let dir = vault.paths().vault_dir();
    create_dir_private(&dir)?;
    let lock_path = dir.join(LOCK_FILE);
    let lock = open_private(
        &lock_path,
        OpenOptions::new().read(true).write(true).create(true).truncate(false),
    )?;
    lock.lock().map_err(|source| store_error(&lock_path, source))?;

    let path = dir.join(FLOORS_FILE);
    let loaded = load(vault, relay, &path)?;
    if loaded.merged {
        tracing::warn!(
            target: crate::integrity::ALERT_TARGET,
            path = %path.display(),
            "vault relay floors: entries naming one relay vault were merged at their highest \
             floors"
        );
    }
    if loaded.migrated {
        tracing::info!(
            target: crate::integrity::ALERT_TARGET,
            relay = %relay,
            floors = loaded.file.relays.first().map_or(0, |entry| entry.floors.len()),
            "vault relay floors: the ledger's acknowledged versions became floors of the \
             configured relay vault"
        );
    }
    Ok(LockedFloors {
        _lock: lock,
        path,
        relay: relay.clone(),
        dirty: loaded.migrated || loaded.forgot || loaded.merged,
        fresh: loaded.fresh,
        file: loaded.file,
    })
}

impl LockedFloors {
    fn entry(&self) -> Option<&RelayFloors> {
        self.file.relays.iter().find(|entry| entry.relay == self.relay)
    }

    fn entry_mut(&mut self) -> &mut RelayFloors {
        let index = match self.file.relays.iter().position(|entry| entry.relay == self.relay) {
            Some(index) => index,
            None => {
                self.file.relays.push(RelayFloors {
                    relay: self.relay.clone(),
                    token: None,
                    floors: BTreeMap::new(),
                });
                self.file.relays.len() - 1
            }
        };
        &mut self.file.relays[index]
    }

    /// The floors of this relay vault, by object id.
    pub(crate) fn floors(&self) -> BTreeMap<String, u64> {
        self.entry().map(|entry| entry.floors.clone()).unwrap_or_default()
    }

    /// The floor of `object_id` at this relay vault, if it acknowledged one.
    pub(crate) fn floor(&self, object_id: &str) -> Option<u64> {
        self.entry().and_then(|entry| entry.floors.get(object_id)).copied()
    }

    /// Whether the store held other relay vaults and not this one when it was
    /// read: a configuration change starts fresh floors for this one.
    pub(crate) fn fresh(&self) -> bool {
        self.fresh
    }

    /// The claims `presented` changes against the token identity recorded
    /// for this relay vault. On the first pass against it nothing is recorded
    /// yet: `presented` is recorded (trust on first use), and nothing changes.
    pub(crate) fn check_token(&mut self, presented: &TokenIdentity) -> Vec<IdentityChange> {
        if let Some(recorded) = self.entry().and_then(|entry| entry.token.as_ref()) {
            return recorded.changes_to(presented);
        }
        self.entry_mut().token = Some(presented.clone());
        self.dirty = true;
        Vec::new()
    }

    /// Record `presented` as the token identity of this relay vault (the
    /// explicit user action); returns the claims it changes.
    pub(crate) fn record_token(&mut self, presented: &TokenIdentity) -> Vec<IdentityChange> {
        let recorded = self.entry().and_then(|entry| entry.token.clone());
        if recorded.as_ref() != Some(presented) {
            self.entry_mut().token = Some(presented.clone());
            self.dirty = true;
        }
        recorded.map(|recorded| recorded.changes_to(presented)).unwrap_or_default()
    }

    /// Raise the floor of `object_id` to `version`; never lowers it
    /// ([`never_lower`]). Returns whether `version` was at or above the floor.
    pub(crate) fn raise(&mut self, object_id: &str, version: u64) -> bool {
        let Some(floor) = never_lower(self.floor(object_id), version) else {
            return false;
        };
        if self.floor(object_id) != Some(floor) {
            self.entry_mut().floors.insert(object_id.to_string(), floor);
            self.dirty = true;
        }
        true
    }

    /// Drop the floors of `object_ids` (the explicit user action); returns the
    /// ids that had one.
    pub(crate) fn drop_floors(&mut self, object_ids: &[String]) -> Vec<String> {
        let floors = &mut self.entry_mut().floors;
        let dropped: Vec<String> = object_ids
            .iter()
            .filter(|id| floors.remove(id.as_str()).is_some())
            .cloned()
            .collect();
        if !dropped.is_empty() {
            self.dirty = true;
        }
        dropped
    }

    /// Persist what changed (atomically, owner-only), then release the lock.
    pub(crate) fn save(self) -> Result<()> {
        if self.dirty {
            write_private(&self.path, &serde_json::to_vec_pretty(&self.file)?)?;
        }
        Ok(())
    }
}

fn store_error(path: &Path, source: std::io::Error) -> SyncError {
    SyncError::FloorStore {
        path: path.to_path_buf(),
        source,
    }
}

fn create_dir_private(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|source| store_error(dir, source))
}

fn open_private(path: &Path, options: &mut OpenOptions) -> Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map_err(|source| store_error(path, source))
}

/// Replace `path` with `data` atomically: an owner-only temporary sibling
/// only this write creates (`O_CREAT | O_EXCL`), synced, then renamed over it
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temp = dir.join(format!(
        ".{FLOORS_FILE}.{}.{nanos}.{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = open_private(&temp, OpenOptions::new().write(true).create_new(true))?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(source) = written {
        let _ = fs::remove_file(&temp);
        return Err(store_error(&temp, source));
    }
    fs::rename(&temp, path).map_err(|source| {
        let _ = fs::remove_file(&temp);
        store_error(path, source)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unsigned test tokens: header {"alg":"HS256","typ":"JWT"}, the claims
    // named, and a placeholder signature. Only the claims are read.
    const ORG_A_EXP_1: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYSIsImV4cCI6MX0.c2lnbmF0dXJl";
    const ORG_A_EXP_2: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYSIsImV4cCI6MiwiaWF0IjoxfQ.c2lnbmF0dXJl";
    const ORG_B: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYiIsImV4cCI6MX0.c2lnbmF0dXJl";
    const ORG_ID_ONLY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJvcmdfaWQiOiJvcmctYSJ9.c2lnbmF0dXJl";
    const PERSONAL: &str =
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEifQ.c2lnbmF0dXJl";

    fn identity(url: &str, bearer: &str) -> RelayIdentity {
        RelayIdentity::configured(&VaultSyncTransport::from_url(url, bearer).expect("transport"))
    }

    /// The configured server origin names the relay: the same origin through
    /// another path or the default port is the same relay; another host,
    /// port or scheme is another.
    #[test]
    fn the_origin_names_the_relay() {
        let relay = identity("https://hub.example", "opaque");
        assert_eq!(relay.origin(), "https://hub.example");
        assert_eq!(relay.vault(), None, "no vault is configured");
        assert_eq!(
            identity("https://HUB.example:443/some/path", "opaque"),
            relay
        );
        for other in [
            "https://hub.example:8443",
            "http://hub.example",
            "https://other.example",
        ] {
            assert_ne!(identity(other, "opaque"), relay, "{other}");
        }
    }

    /// The token's claims are never part of the key: a token of another org
    /// or user, or no token claims at all, names the same configured relay
    /// vault. They name the token identity, which a renewed token of the same
    /// org and user keeps, and `org_id` stands in for a missing `tenant_id`.
    #[test]
    fn the_token_claims_name_an_identity_never_the_key() {
        let org_a = identity("https://hub.example", ORG_A_EXP_1);
        for other in [ORG_A_EXP_2, ORG_B, ORG_ID_ONLY, PERSONAL, "opaque"] {
            assert_eq!(identity("https://hub.example", other), org_a, "{other}");
        }
        assert_eq!(org_a.to_string(), "https://hub.example");

        let recorded = TokenIdentity::of(ORG_A_EXP_1);
        assert_eq!(recorded.org.as_deref(), Some("org-a"));
        assert_eq!(recorded.user.as_deref(), Some("user-1"));
        assert!(recorded.changes_to(&TokenIdentity::of(ORG_A_EXP_2)).is_empty());
        assert!(recorded.changes_to(&TokenIdentity::of(ORG_ID_ONLY)).is_empty());
        assert_eq!(
            recorded.changes_to(&TokenIdentity::of(ORG_B)),
            vec![IdentityChange {
                claim: "tenant_id/org_id",
                recorded: Some("org-a".to_string()),
                presented: Some("org-b".to_string()),
            }]
        );
        let personal = recorded.changes_to(&TokenIdentity::of(PERSONAL));
        assert_eq!(personal.len(), 1, "{personal:?}");
        assert_eq!(
            personal[0].to_string(),
            "the token's tenant_id/org_id is none, recorded \"org-a\""
        );
        assert_eq!(recorded.changes_to(&TokenIdentity::of("opaque")).len(), 2);
    }

    /// The configured tenant and a configured vault are part of the key; a
    /// configured vault replaces the tenant.
    #[test]
    fn the_configured_tenant_and_vault_are_part_of_the_key() {
        let transport = VaultSyncTransport::from_url("https://hub.example", ORG_A_EXP_1)
            .expect("transport")
            .with_tenant_id("acme");
        let hinted = RelayIdentity::configured(&transport);
        assert_eq!(hinted.vault(), Some("acme"));
        assert_ne!(hinted, identity("https://hub.example", ORG_A_EXP_1));
        let named = hinted.clone().with_vault("fleet-vault".to_string());
        assert_eq!(named.vault(), Some("fleet-vault"));
        assert_ne!(named, hinted);
        assert_eq!(named.to_string(), "https://hub.example (vault fleet-vault)");
    }

    /// Base64url decoding (RFC 4648 §5): with and without padding; anything
    /// else is no token.
    #[test]
    fn base64url_segments_decode() {
        assert_eq!(decode_base64url("").as_deref(), Some(&b""[..]));
        assert_eq!(decode_base64url("Zg").as_deref(), Some(&b"f"[..]));
        assert_eq!(decode_base64url("Zm8").as_deref(), Some(&b"fo"[..]));
        assert_eq!(decode_base64url("Zm9v").as_deref(), Some(&b"foo"[..]));
        assert_eq!(decode_base64url("Zm9vYg==").as_deref(), Some(&b"foob"[..]));
        assert_eq!(decode_base64url("-_8").as_deref(), Some(&[0xfb, 0xff][..]));
        assert_eq!(decode_base64url("Zm9v!"), None);
        assert_eq!(decode_base64url("Z"), None);
        assert_eq!(TokenIdentity::of("a.!!!.c"), TokenIdentity::default());
        assert_eq!(TokenIdentity::of("a.Zm9v.c"), TokenIdentity::default());
        assert_eq!(TokenIdentity::of("only.two"), TokenIdentity::default());
        assert_eq!(TokenIdentity::of("a.b.c.d"), TokenIdentity::default());
    }

    /// A store whose entries were keyed by token claims too (the format of
    /// a client that keyed floors by them) reads as one entry per configured
    /// relay vault, each floor at the highest version any entry held: no
    /// floor hides behind an entry no relay vault matches any more.
    #[test]
    fn entries_naming_one_relay_vault_merge_at_their_highest_floors() {
        let mut file: FloorFile = serde_json::from_str(
            r#"{"version": 1, "relays": [
                {"relay": {"origin": "https://hub.example", "scope": {"org": "org-a"}},
                 "floors": {"one": 2, "two": 1}},
                {"relay": {"origin": "https://other.example"}, "floors": {"one": 7}},
                {"relay": {"origin": "https://hub.example", "scope": {"org": "org-b"}},
                 "token": {"org": "org-b"}, "floors": {"one": 1, "two": 3, "three": 4}}
            ]}"#,
        )
        .expect("a store keyed by claims too");
        assert!(merge_duplicate_entries(&mut file.relays));
        let hub = identity("https://hub.example", ORG_A_EXP_1);
        let entries: Vec<_> = file.relays.iter().map(|entry| entry.relay.to_string()).collect();
        assert_eq!(entries, ["https://hub.example", "https://other.example"]);
        let merged = &file.relays[0];
        assert_eq!(merged.relay, hub);
        assert_eq!(
            merged.floors,
            BTreeMap::from([
                ("one".to_string(), 2),
                ("three".to_string(), 4),
                ("two".to_string(), 3),
            ])
        );
        assert_eq!(
            merged.token.as_ref().and_then(|token| token.org.as_deref()),
            Some("org-b")
        );
        assert_eq!(
            file.relays[1].floors,
            BTreeMap::from([("one".to_string(), 7)])
        );
        assert!(!merge_duplicate_entries(&mut file.relays), "merged once");
    }

    /// A floor only rises.
    #[test]
    fn a_floor_never_lowers() {
        assert_eq!(never_lower(None, 1), Some(1));
        assert_eq!(never_lower(Some(2), 3), Some(3));
        assert_eq!(never_lower(Some(3), 3), Some(3));
        assert_eq!(never_lower(Some(3), 2), None);
    }
}
