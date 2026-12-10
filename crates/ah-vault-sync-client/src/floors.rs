// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-relay acknowledgement **floors** (`specs/Credential-Threat-Model.md`
//! control 8, [`crate::integrity`]): the version each relay last acknowledged
//! for each object, kept apart from the sync-state ledger so that a floor
//! belongs to the relay that acknowledged it.
//!
//! ## Relay identity
//!
//! A [`RelayIdentity`] is the server origin plus the vault scope that relay
//! serves this client. It is built only from what the client itself holds,
//! never from a relay answer: a relay that could name its own identity could
//! give itself fresh floors whenever it wanted to roll an object back.
//!
//! - The origin of the transport's base URL (`scheme://host[:port]`, the
//!   default port left out), so `--server` names the relay.
//! - The tenant hint the transport sends (`X-Tenant-Id`), when it sends one.
//! - The org and user the bearer token is scoped to, read from the claims of
//!   the client's own platform JWT the way the platform relay scopes a vault
//!   (`tenant_id`, else `org_id`; and `sub`). The token is not verified here:
//!   the claims only name the scope, and authorize nothing. An org-membership
//!   change gives the client a token with another org, so another relay vault.
//! - Or, in place of the org and user, a scope the caller names
//!   ([`crate::VaultSyncClient::with_relay_scope`]), for a credential that
//!   carries no claims (an API key).
//!
//! Switching servers or orgs therefore starts **fresh floors** for the new
//! relay vault instead of looking like a relay that lost every object, and the
//! floors of the relay left behind still apply when the client returns to it.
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
//!
//! A vault synced before floors were kept per relay has no store. The first
//! pass creates it from the ledger: each version the ledger records as
//! acknowledged (`synced_version`) becomes a floor of the relay that pass
//! talks to.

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
use crate::transport::VaultSyncTransport;

/// File name of the floor store, in the vault directory beside the ledger.
pub const FLOORS_FILE: &str = "relay-floors.json";
/// File name of the lock that serializes every read-modify-write of the store.
const LOCK_FILE: &str = "relay-floors.lock";
/// The store format this client writes and reads.
const FORMAT_VERSION: u32 = 1;

/// The relay vault a floor was acknowledged by: the server origin plus the
/// vault scope the relay serves this client (see the [module docs](self)).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RelayIdentity {
    /// `scheme://host[:port]` of the relay.
    origin: String,
    /// The parts of the vault scope, by name (`tenant`, `org`, `user`, or the
    /// caller's `vault`). Empty when the client holds nothing that names one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    scope: BTreeMap<String, String>,
}

impl RelayIdentity {
    /// The identity of the relay `transport` talks to, from the transport's
    /// own configuration (base URL, tenant hint, bearer token claims).
    pub fn of_transport(transport: &VaultSyncTransport) -> Self {
        let mut scope = BTreeMap::new();
        if let Some(tenant) = transport.org_id().filter(|tenant| !tenant.is_empty()) {
            scope.insert("tenant".to_string(), tenant.to_string());
        }
        let claims = BearerScope::of(transport.bearer());
        if let Some(org) = claims.org {
            scope.insert("org".to_string(), org);
        }
        if let Some(user) = claims.user {
            scope.insert("user".to_string(), user);
        }
        Self {
            origin: origin_of(transport.base_url()),
            scope,
        }
    }

    /// The same relay with the vault scope the caller names in place of the
    /// org and user read from the bearer token.
    pub(crate) fn with_named_scope(mut self, vault_scope: String) -> Self {
        self.scope.remove("org");
        self.scope.remove("user");
        self.scope.insert("vault".to_string(), vault_scope);
        self
    }

    /// The relay's origin (`scheme://host[:port]`).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The parts of the vault scope, by name.
    pub fn scope(&self) -> &BTreeMap<String, String> {
        &self.scope
    }
}

impl fmt::Display for RelayIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.origin)?;
        if !self.scope.is_empty() {
            let parts: Vec<String> =
                self.scope.iter().map(|(name, value)| format!("{name} {value}")).collect();
            write!(f, " ({})", parts.join(", "))?;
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

/// The vault scope a platform bearer token names (its unverified claims).
#[derive(Debug, Default, PartialEq, Eq)]
struct BearerScope {
    /// `tenant_id`, else `org_id`: the platform's tenant claim precedence.
    org: Option<String>,
    /// `sub`: the user.
    user: Option<String>,
}

impl BearerScope {
    /// The scope of `bearer` when it is a JWT (three dot-separated parts whose
    /// middle one is a base64url JSON object); nothing otherwise (an API key,
    /// an opaque token). See <https://www.rfc-editor.org/rfc/rfc7519#section-3>.
    fn of(bearer: &str) -> Self {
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
}

/// Decode unpadded (or padded) base64url, the JWT segment encoding
/// (<https://www.rfc-editor.org/rfc/rfc4648#section-5>). `None` for any other
/// character, or a length no encoding produces. It only reads the claims that
/// name a scope, so it stays here rather than adding a dependency.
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
    /// The floors of each relay vault.
    #[serde(default)]
    relays: Vec<RelayFloors>,
}

/// The floors one relay vault acknowledged.
#[derive(Debug, Serialize, Deserialize)]
struct RelayFloors {
    relay: RelayIdentity,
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
                floors,
            }],
        }
    }
}

/// The floor store of one vault, locked for one relay. Holding it holds the
/// exclusive lock; dropping it releases the lock, and [`Self::save`] persists
/// what changed first.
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
    let mut forgot = false;
    for entry in &mut file.relays {
        let before = entry.floors.len();
        entry.floors.retain(|id, _| ledger.objects.contains_key(id));
        forgot |= entry.floors.len() != before;
    }
    Ok(Loaded {
        file,
        migrated,
        forgot,
    })
}

/// The floors of `relay` as the store holds them now, read without the lock
/// and without writing anything (the store is only ever replaced whole, so a
/// reader sees one complete version). A vault without a store reads the
/// floors its first pass would create from the ledger. For a read-only
/// preview (`--dry-run`).
pub(crate) fn peek(vault: &Vault, relay: &RelayIdentity) -> Result<BTreeMap<String, u64>> {
    let path = vault.paths().vault_dir().join(FLOORS_FILE);
    let loaded = load(vault, relay, &path)?;
    Ok(loaded
        .file
        .relays
        .into_iter()
        .find(|entry| entry.relay == *relay)
        .map(|entry| entry.floors)
        .unwrap_or_default())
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
    if loaded.migrated {
        tracing::info!(
            target: crate::integrity::ALERT_TARGET,
            relay = %relay,
            floors = loaded.file.relays.first().map_or(0, |entry| entry.floors.len()),
            "vault relay floors: the ledger's acknowledged versions became floors of the \
             current relay"
        );
    }
    Ok(LockedFloors {
        _lock: lock,
        path,
        relay: relay.clone(),
        dirty: loaded.migrated || loaded.forgot,
        file: loaded.file,
    })
}

impl LockedFloors {
    fn entry(&self) -> Option<&BTreeMap<String, u64>> {
        self.file
            .relays
            .iter()
            .find(|entry| entry.relay == self.relay)
            .map(|entry| &entry.floors)
    }

    fn entry_mut(&mut self) -> &mut BTreeMap<String, u64> {
        let index = match self.file.relays.iter().position(|entry| entry.relay == self.relay) {
            Some(index) => index,
            None => {
                self.file.relays.push(RelayFloors {
                    relay: self.relay.clone(),
                    floors: BTreeMap::new(),
                });
                self.file.relays.len() - 1
            }
        };
        &mut self.file.relays[index].floors
    }

    /// The floors of this relay vault, by object id.
    pub(crate) fn floors(&self) -> BTreeMap<String, u64> {
        self.entry().cloned().unwrap_or_default()
    }

    /// The floor of `object_id` at this relay vault, if it acknowledged one.
    pub(crate) fn floor(&self, object_id: &str) -> Option<u64> {
        self.entry().and_then(|floors| floors.get(object_id)).copied()
    }

    /// Raise the floor of `object_id` to `version`; never lowers it
    /// ([`never_lower`]). Returns whether `version` was at or above the floor.
    pub(crate) fn raise(&mut self, object_id: &str, version: u64) -> bool {
        let Some(floor) = never_lower(self.floor(object_id), version) else {
            return false;
        };
        if self.floor(object_id) != Some(floor) {
            self.entry_mut().insert(object_id.to_string(), floor);
            self.dirty = true;
        }
        true
    }

    /// Drop the floors of `object_ids` (the explicit user action); returns the
    /// ids that had one.
    pub(crate) fn drop_floors(&mut self, object_ids: &[String]) -> Vec<String> {
        let floors = self.entry_mut();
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
        RelayIdentity::of_transport(&VaultSyncTransport::from_url(url, bearer).expect("transport"))
    }

    /// The server origin names the relay: the same origin through another
    /// path or the default port is the same relay; another host, port or
    /// scheme is another.
    #[test]
    fn the_origin_names_the_relay() {
        let relay = identity("https://hub.example", "opaque");
        assert_eq!(relay.origin(), "https://hub.example");
        assert!(relay.scope().is_empty(), "an opaque token names no scope");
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

    /// The bearer token's org and user name the relay vault, as the platform
    /// scopes it: a refreshed token of the same scope is the same relay, a
    /// token of another org is another, and `org_id` stands in for a missing
    /// `tenant_id`.
    #[test]
    fn the_token_scope_names_the_relay_vault() {
        let org_a = identity("https://hub.example", ORG_A_EXP_1);
        assert_eq!(
            org_a.scope(),
            &BTreeMap::from([
                ("org".to_string(), "org-a".to_string()),
                ("user".to_string(), "user-1".to_string()),
            ])
        );
        assert_eq!(identity("https://hub.example", ORG_A_EXP_2), org_a);
        assert_eq!(identity("https://hub.example", ORG_ID_ONLY), org_a);
        assert_ne!(identity("https://hub.example", ORG_B), org_a);
        let personal = identity("https://hub.example", PERSONAL);
        assert_ne!(personal, org_a);
        assert_eq!(
            personal.scope().get("user").map(String::as_str),
            Some("user-1")
        );
        assert_eq!(
            org_a.to_string(),
            "https://hub.example (org org-a, user user-1)"
        );
    }

    /// The tenant hint and a scope the caller names are part of the identity;
    /// a named scope replaces the one read from the token.
    #[test]
    fn a_tenant_hint_and_a_named_scope_are_part_of_the_identity() {
        let transport = VaultSyncTransport::from_url("https://hub.example", ORG_A_EXP_1)
            .expect("transport")
            .with_tenant_id("acme");
        let hinted = RelayIdentity::of_transport(&transport);
        assert_eq!(
            hinted.scope().get("tenant").map(String::as_str),
            Some("acme")
        );
        assert_ne!(hinted, identity("https://hub.example", ORG_A_EXP_1));
        let named = hinted.clone().with_named_scope("fleet-vault".to_string());
        assert_eq!(
            named.scope(),
            &BTreeMap::from([
                ("tenant".to_string(), "acme".to_string()),
                ("vault".to_string(), "fleet-vault".to_string()),
            ])
        );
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
        assert_eq!(BearerScope::of("a.!!!.c"), BearerScope::default());
        assert_eq!(BearerScope::of("a.Zm9v.c"), BearerScope::default());
        assert_eq!(BearerScope::of("only.two"), BearerScope::default());
        assert_eq!(BearerScope::of("a.b.c.d"), BearerScope::default());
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
