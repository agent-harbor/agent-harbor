// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server, fleet, and sandbox-related configuration types

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How the local daemon authenticates to a connected server
/// (`[servers.<name>] auth_mode`). See `specs/Remote-Mode.md` §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerAuthMode {
    /// OSS per-user API key, sent as `Authorization: ApiKey <key>`.
    ApiKey,
    /// Cooperative self-identification via the `X-User-Id` header only.
    Header,
    /// Commercial platform OAuth2/OIDC bearer credentials (registered by
    /// `ah login`; the token itself lives in the credentials vault, not here).
    Oauth2,
}

impl ServerAuthMode {
    /// The mode of an entry that names none: `api_key` when it carries an API
    /// key or a key file, `header` otherwise, as `ah servers add` records it.
    pub fn inferred(carries_key: bool) -> Self {
        if carries_key {
            ServerAuthMode::ApiKey
        } else {
            ServerAuthMode::Header
        }
    }

    /// The stable TOML/string spelling of this auth mode.
    pub fn as_str(self) -> &'static str {
        match self {
            ServerAuthMode::ApiKey => "api_key",
            ServerAuthMode::Header => "header",
            ServerAuthMode::Oauth2 => "oauth2",
        }
    }
}

/// A single connected-server entry in the workstation's servers catalog
/// (`[servers.<name>]`). The local resident daemon reads every enabled entry and
/// maintains an authenticated control connection to it (`specs/Remote-Mode.md`
/// §3). The map KEY is the server's short name; this struct is the value.
///
/// The catalog's keys are written in `snake_case` (`auth_mode`, `api_key`,
/// `api_key_file`, `user_id`). The kebab-case spellings used by the rest of the
/// configuration (`auth-mode`, `api-key`, `api-key-file`, `user-id`) are
/// accepted as aliases, so a hand-written catalog in either style loads.
///
/// An entry that sets no `auth_mode` reads as [`ServerAuthMode::inferred`]
/// (`specs/Configuration.md` § "Connected Server Catalog"): the default is
/// applied when the catalog is read, never written into a configuration
/// layer, so a layer that names no mode never overrides a lower layer's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(from = "ServerEntryWire")]
pub struct ServerEntry {
    /// Base URL of the remote Agent Harbor server.
    pub url: String,
    /// Further addresses of the same hub, tried in order after [`Self::url`]
    /// (Self-Hosted-Fleet.md §3.10). Empty for a single-address entry. Every
    /// address must share `url`'s scheme, port and path ([`Self::validate`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_urls: Vec<String>,
    /// How the daemon authenticates to this server.
    #[serde(alias = "auth-mode")]
    pub auth_mode: ServerAuthMode,
    /// OSS per-user API key (only meaningful for `auth_mode = "api_key"`).
    ///
    /// Secret credential material: kept here so the daemon can send
    /// `Authorization: ApiKey <key>`. Prefer [`Self::api_key_file`] for a
    /// config file that is managed by dotfiles tooling or committed anywhere.
    #[serde(default, alias = "api-key", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Path to a file holding the API key (supports `~` expansion; trailing
    /// whitespace is trimmed). Takes precedence over [`Self::api_key`], with the
    /// same semantics as `[[llm-provider]] api-key-file`.
    #[serde(
        default,
        alias = "api-key-file",
        skip_serializing_if = "Option::is_none"
    )]
    pub api_key_file: Option<PathBuf>,
    /// Cooperative user identity, sent as `X-User-Id` for attribution (OSS M2).
    #[serde(default, alias = "user-id", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Whether the daemon should connect to this server. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// PEM file holding the CA certificate this server's HTTPS endpoint is
    /// verified against, in addition to the system trust store (supports `~`
    /// expansion). `ah login --bootstrap-token` writes it for a hub using an
    /// internal CA (`tls_mode = "internal-ca"`, One-Click-Cloud-Launchers.md
    /// § Automatic TLS Provisioning), pinning the root the token's `_fp_`
    /// fingerprint vouched for, so every later `ah` and daemon REST connection
    /// verifies the hub's certificate without disabling verification.
    #[serde(
        default,
        alias = "ca-cert-file",
        skip_serializing_if = "Option::is_none"
    )]
    pub ca_cert_file: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

/// [`ServerEntry`] as it is written: the same keys and spellings, with
/// `auth_mode` optional ([`ServerAuthMode::inferred`] fills it in).
#[derive(Deserialize)]
struct ServerEntryWire {
    url: String,
    #[serde(default)]
    fallback_urls: Vec<String>,
    #[serde(default, alias = "auth-mode")]
    auth_mode: Option<ServerAuthMode>,
    #[serde(default, alias = "api-key")]
    api_key: Option<String>,
    #[serde(default, alias = "api-key-file")]
    api_key_file: Option<PathBuf>,
    #[serde(default, alias = "user-id")]
    user_id: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, alias = "ca-cert-file")]
    ca_cert_file: Option<PathBuf>,
}

impl From<ServerEntryWire> for ServerEntry {
    fn from(wire: ServerEntryWire) -> Self {
        let carries_key = wire.api_key.is_some() || wire.api_key_file.is_some();
        ServerEntry {
            url: wire.url,
            fallback_urls: wire.fallback_urls,
            auth_mode: wire.auth_mode.unwrap_or(ServerAuthMode::inferred(carries_key)),
            api_key: wire.api_key,
            api_key_file: wire.api_key_file,
            user_id: wire.user_id,
            enabled: wire.enabled,
            ca_cert_file: wire.ca_cert_file,
        }
    }
}

impl ServerEntry {
    /// Validate a server entry independent of any file format.
    ///
    /// Enforces the invariants the catalog relies on: a non-empty `http(s)` URL,
    /// and an API key present whenever `auth_mode = "api_key"` (an api-key entry
    /// with no key would silently authenticate as nobody). Returns a
    /// human-readable message on failure so both the CLI and the daemon reload
    /// can surface the same diagnostic.
    pub fn validate(&self) -> Result<(), String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err("server url must not be empty".to_string());
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!(
                "server url '{url}' must start with http:// or https://"
            ));
        }
        if matches!(self.auth_mode, ServerAuthMode::ApiKey)
            && self.api_key.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.api_key_file.as_deref().is_none_or(|path| path.as_os_str().is_empty())
        {
            return Err(
                "auth_mode = \"api_key\" requires a non-empty api_key or an api_key_file"
                    .to_string(),
            );
        }
        let primary = address_shape(url)?;
        for address in &self.fallback_urls {
            if address_shape(address.trim())? != primary {
                return Err(format!(
                    "fallback url '{address}' must share the scheme, port and path of url '{url}' (Self-Hosted-Fleet.md §3.10)"
                ));
            }
        }
        Ok(())
    }

    /// The path of [`Self::ca_cert_file`] with `~` expanded, or `None` when
    /// the entry names no CA certificate (or names an empty path).
    pub fn resolved_ca_cert_file(&self) -> Option<PathBuf> {
        let path = self.ca_cert_file.as_deref().filter(|path| !path.as_os_str().is_empty())?;
        let text = path.to_string_lossy();
        Some(PathBuf::from(shellexpand::tilde(&text).as_ref()))
    }

    /// Resolve the API key this entry authenticates with.
    ///
    /// Priority mirrors `[[llm-provider]]` (`LlmProviderPreset::resolve_api_key`):
    /// 1. `api_key_file` — read with `~` expansion, surrounding whitespace
    ///    (the trailing newline editors add) trimmed; a missing or unreadable
    ///    file is an error, an empty one falls through;
    /// 2. `api_key` — the inline value.
    ///
    /// Like the llm-provider loader, the key file's permissions are not
    /// enforced. Only meaningful for `auth_mode = "api_key"`; other modes
    /// return `Ok(None)` without touching the file. The error names the file
    /// but never contains key material.
    pub fn resolve_api_key(&self) -> Result<Option<String>, String> {
        if !matches!(self.auth_mode, ServerAuthMode::ApiKey) {
            return Ok(None);
        }
        if let Some(path) = &self.api_key_file {
            let path_str = path.to_string_lossy();
            let expanded = shellexpand::tilde(&path_str);
            let key = std::fs::read_to_string(expanded.as_ref())
                .map_err(|err| format!("failed to read api_key_file '{expanded}': {err}"))?;
            let key = key.trim();
            if !key.is_empty() {
                return Ok(Some(key.to_string()));
            }
        }
        Ok(self.api_key.clone().filter(|key| !key.trim().is_empty()))
    }
}

/// Default cap on connection establishment (name resolution, TCP, TLS) at one
/// address (Self-Hosted-Fleet.md §3.10, OQ-SF2). It does not bound the wait for
/// response headers: the caller's deadline does.
pub const DEFAULT_ADDRESS_ATTEMPT_CAP: Duration = Duration::from_millis(1000);

/// Default interval after which `url` is re-probed while a fallback serves
/// (Self-Hosted-Fleet.md §3.10, OQ-SF1).
pub const DEFAULT_REPROBE_INTERVAL: Duration = Duration::from_secs(60);

/// Why a request through a multi-address entry ended without an answer
/// (Self-Hosted-Fleet.md §3.10, "Typed outcome").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFailure {
    /// The caller's deadline ran out before an address answered.
    DeadlineExhausted,
    /// Every address refused at the transport level, or with 421, before the
    /// deadline ran out.
    AllAddressesRefused,
}

/// The parts of an address that every address of one entry must share.
#[derive(Debug, PartialEq, Eq)]
struct AddressShape {
    scheme: String,
    port: u16,
    path: String,
}

fn address_shape(address: &str) -> Result<AddressShape, String> {
    let not_http = || format!("server url '{address}' must start with http:// or https://");
    let (scheme, rest) = address.split_once("://").ok_or_else(not_http)?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return Err(not_http()),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (
            host,
            port.parse::<u16>()
                .map_err(|_| format!("server url '{address}' has an invalid port"))?,
        ),
        _ => (authority, default_port),
    };
    if host.is_empty() {
        return Err(format!("server url '{address}' has no host"));
    }
    Ok(AddressShape {
        scheme,
        port,
        path: path.trim_end_matches('/').to_string(),
    })
}

/// Which address of a multi-address entry the next request tries first, and
/// the re-probe clock of a fallback (Self-Hosted-Fleet.md §3.10, "Stickiness
/// and re-probe"). Keep one per entry and share it across requests.
#[derive(Debug, Clone)]
pub struct AddressSelector {
    addresses: Vec<String>,
    /// Index of the address that last answered; `0` is `url`.
    sticky: usize,
    /// When a fallback began serving after the primary failed; `None` while
    /// `url` serves.
    fallback_since: Option<Instant>,
    reprobe_after: Duration,
}

impl AddressSelector {
    /// A selector over the entry's addresses, with the default re-probe
    /// interval.
    pub fn new(entry: &ServerEntry) -> Self {
        Self {
            addresses: entry.addresses().map(str::to_string).collect(),
            sticky: 0,
            fallback_since: None,
            reprobe_after: DEFAULT_REPROBE_INTERVAL,
        }
    }

    /// Replace the re-probe interval (OQ-SF1).
    pub fn with_reprobe_interval(mut self, interval: Duration) -> Self {
        self.reprobe_after = interval;
        self
    }

    /// When the next re-probe of `url` falls due, while a fallback serves;
    /// `None` while `url` serves.
    pub fn next_reprobe(&self) -> Option<Instant> {
        self.fallback_since.and_then(|since| since.checked_add(self.reprobe_after))
    }

    /// A re-probe of `url` failed while a fallback serves: the fallback keeps
    /// serving, and the re-probe clock restarts at `now`.
    pub fn reprobe_failed(&mut self, now: Instant) {
        if self.sticky != 0 {
            self.fallback_since = Some(now);
        }
    }

    /// The connection that was served by the sticky address failed at the
    /// transport level: the order restarts at `url`.
    pub fn connection_lost(&mut self) {
        self.sticky = 0;
        self.fallback_since = None;
    }

    /// Start one request's walk. `deadline` is the caller's whole budget: it
    /// bounds every attempt's wait for response headers.
    pub fn begin(&mut self, deadline: Instant, now: Instant) -> AddressRun<'_> {
        let count = self.addresses.len();
        let reprobe_due = self
            .fallback_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.reprobe_after);
        let order = if self.sticky == 0 || reprobe_due {
            (0..count).collect()
        } else {
            std::iter::once(self.sticky)
                .chain((0..count).filter(|&index| index != self.sticky))
                .collect()
        };
        AddressRun {
            selector: self,
            order,
            position: 0,
            deadline,
            primary_failed: false,
        }
    }
}

/// One request's walk through a multi-address entry's addresses.
///
/// The caller drives it: [`Self::next`] gives the next address and the time its
/// attempt has to answer; the caller bounds the connection of each attempt by
/// the per-address cap, which is not part of the walk. The caller reports [`Self::refused`] for a transport
/// failure or a `421`, and [`Self::answered`] ends the walk with the address
/// that served. Any other HTTP response is an answer, returned as is.
#[derive(Debug)]
pub struct AddressRun<'a> {
    selector: &'a mut AddressSelector,
    order: Vec<usize>,
    position: usize,
    deadline: Instant,
    primary_failed: bool,
}

impl AddressRun<'_> {
    /// The next address to try, its index, and the time left for its attempt
    /// to answer with response headers, which is the remaining deadline. The
    /// per-address cap is not applied here: it bounds only connection
    /// establishment (OQ-SF2), so an address that accepted the connection has
    /// the rest of the deadline. Ends with [`AddressFailure::DeadlineExhausted`]
    /// or [`AddressFailure::AllAddressesRefused`], which are different outcomes.
    pub fn next(&mut self, now: Instant) -> Result<(usize, String, Duration), AddressFailure> {
        let remaining = self.deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(AddressFailure::DeadlineExhausted);
        }
        let Some(&index) = self.order.get(self.position) else {
            return Err(AddressFailure::AllAddressesRefused);
        };
        self.position += 1;
        let address = self.selector.addresses[index].clone();
        Ok((index, address, remaining))
    }

    /// The attempt at `index` failed at the transport level or got a `421`.
    /// A refused sticky fallback gives the order back to `url`.
    pub fn refused(&mut self, index: usize) {
        if index == 0 {
            self.primary_failed = true;
        }
        if index == self.selector.sticky {
            self.selector.sticky = 0;
            self.selector.fallback_since = None;
        }
    }

    /// The attempt at `index` got an answer. That address becomes sticky. A
    /// fallback that answers after `url` failed starts (or restarts) its
    /// re-probe clock at `now`.
    pub fn answered(self, index: usize, now: Instant) {
        let selector = self.selector;
        selector.sticky = index;
        if index == 0 {
            selector.fallback_since = None;
        } else if self.primary_failed || selector.fallback_since.is_none() {
            selector.fallback_since = Some(now);
        }
    }
}

impl ServerEntry {
    /// Every address of this entry, `url` first, then `fallback_urls` in order.
    pub fn addresses(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.url.as_str()).chain(self.fallback_urls.iter().map(String::as_str))
    }
}

/// The `[servers]` section of a config file: name → entry.
///
/// Deserialized from the same TOML document the rest of the config lives in, but
/// parsed on its own (both the CLI catalog commands and the daemon's
/// `config/reload` "servers" subsystem read it in isolation) so a catalog
/// mutation never has to round-trip the entire [`crate`] config model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServersFile {
    /// The connected-servers catalog, keyed by short name.
    #[serde(default)]
    pub servers: BTreeMap<String, ServerEntry>,
}

/// The configuration key of the connected-server catalog (`[servers.<name>]`).
pub const SERVERS_CATALOG_KEY: &str = "servers";

/// The configuration key of the legacy `[[server]]` array-of-tables, read as
/// the `[servers.<name>]` catalog ([`alias_legacy_server_array`]).
pub const LEGACY_SERVER_ARRAY_KEY: &str = "server";

/// The `[servers.<name>]` table one legacy `[[server]]` entry reads as, with
/// its name, or `None` when the entry cannot be keyed: it is not a table, has
/// no non-blank string `name`, or has no string `url`.
///
/// `name` becomes the catalog key and every other key of the entry goes
/// through unchanged, so a legacy entry may carry any catalog key. No
/// `auth_mode` is added: one the entry does not set is inferred when the
/// catalog is read ([`ServerAuthMode::inferred`]), so the aliased table
/// merges with a lower layer's `[servers.<name>]` exactly as the same keys
/// written as `[servers.<name>]` would.
pub fn legacy_server_entry(
    entry: &serde_json::Value,
) -> Option<(String, serde_json::Map<String, serde_json::Value>)> {
    let table = entry.as_object()?;
    let name = table.get("name")?.as_str()?;
    if name.trim().is_empty() {
        return None;
    }
    table.get("url")?.as_str()?;
    let mut body = table.clone();
    body.remove("name");
    Some((name.to_string(), body))
}

/// The legacy `[[server]]` entries that alias into a catalog, in order, as
/// `(index in the array, name, table)`.
///
/// An entry aliases when [`legacy_server_entry`] can key it and its name is
/// neither declared in the keyed catalog (`declared`) nor taken by an earlier
/// legacy entry: the keyed `[servers.<name>]` table is the catalog's own
/// spelling, and the first legacy entry of a name is the one that counts.
fn legacy_aliases(
    entries: &[serde_json::Value],
    declared: impl Fn(&str) -> bool,
) -> Vec<(usize, String, serde_json::Map<String, serde_json::Value>)> {
    let mut taken = std::collections::BTreeSet::new();
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let (name, body) = legacy_server_entry(entry)?;
            (!declared(&name) && taken.insert(name.clone())).then_some((index, name, body))
        })
        .collect()
}

/// Read a configuration document's legacy `[[server]]` entries as its
/// `[servers.<name>]` catalog, in place (`specs/Configuration.md` §
/// "Connected Server Catalog").
///
/// Each entry that aliases ([`legacy_aliases`]) moves into the `servers`
/// table under its name; the entries that do not (no name, no URL, or a name
/// the catalog already holds) stay under `server`, where nothing reads them,
/// and the key goes away when none is left. A document whose `server` is not
/// an array, or whose `servers` is not a table, is left as it is: its
/// consumer reports the malformed value. Called on every configuration layer
/// as it loads (`config_core::loader::parse_layer`), so the merged
/// configuration, `remote-server = <name>` and `--server <name>` see one
/// catalog whatever the spelling.
pub fn alias_legacy_server_array(document: &mut serde_json::Value) {
    let Some(root) = document.as_object_mut() else {
        return;
    };
    if root.get(SERVERS_CATALOG_KEY).is_some_and(|catalog| !catalog.is_object()) {
        return;
    }
    let Some(serde_json::Value::Array(entries)) = root.get(LEGACY_SERVER_ARRAY_KEY) else {
        return;
    };
    let empty = serde_json::Map::new();
    let catalog = root
        .get(SERVERS_CATALOG_KEY)
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty);
    let aliases = legacy_aliases(entries, |name| catalog.contains_key(name));
    if aliases.is_empty() {
        return;
    }
    let aliased: std::collections::BTreeSet<usize> =
        aliases.iter().map(|(index, _, _)| *index).collect();
    let remaining: Vec<serde_json::Value> = entries
        .iter()
        .enumerate()
        .filter(|(index, _)| !aliased.contains(index))
        .map(|(_, entry)| entry.clone())
        .collect();
    if remaining.is_empty() {
        root.remove(LEGACY_SERVER_ARRAY_KEY);
    } else {
        root.insert(
            LEGACY_SERVER_ARRAY_KEY.to_string(),
            serde_json::Value::Array(remaining),
        );
    }
    if let serde_json::Value::Object(catalog) = root
        .entry(SERVERS_CATALOG_KEY)
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
    {
        for (_, name, body) in aliases {
            catalog.insert(name, serde_json::Value::Object(body));
        }
    }
}

/// What [`parse_servers_catalog`] reads of a document: the keyed catalog, and
/// the legacy array untyped, so an entry that cannot be keyed is skipped
/// rather than refused (the configuration schema admits it).
#[derive(Deserialize)]
struct CatalogDocument {
    #[serde(default)]
    servers: BTreeMap<String, ServerEntry>,
    #[serde(default, rename = "server")]
    legacy: Option<serde_json::Value>,
}

/// Parse the `[servers.*]` catalog out of a TOML document body, with the
/// legacy `[[server]]` entries read into it as [`alias_legacy_server_array`]
/// reads them.
///
/// Pure (no IO): the caller reads the file. Shared by `ah servers` (CLI) and the
/// daemon's `config/reload` "servers" subsystem so both agree on the schema.
pub fn parse_servers_catalog(toml_body: &str) -> Result<BTreeMap<String, ServerEntry>, String> {
    if toml_body.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: CatalogDocument = toml::from_str(toml_body).map_err(|err: toml::de::Error| {
        // These diagnostics reach logs and config-reload responses. Neither
        // Display nor message() is safe: both can contain credential values,
        // including a secret accidentally pasted into a non-secret field.
        let location =
            err.span().map(|span| format!(" at byte {}", span.start)).unwrap_or_default();
        format!("failed to parse servers catalog{location}: invalid TOML or catalog fields")
    })?;
    let mut servers = parsed.servers;
    let Some(serde_json::Value::Array(entries)) = parsed.legacy else {
        return Ok(servers);
    };
    for (index, name, body) in legacy_aliases(&entries, |name| servers.contains_key(name)) {
        // No serde text, for the reason above.
        let entry = serde_json::from_value::<ServerEntry>(serde_json::Value::Object(body))
            .map_err(|_| {
                format!(
                    "failed to parse servers catalog: invalid catalog fields in legacy [[server]] entry {}",
                    index + 1
                )
            })?;
        servers.insert(name, entry);
    }
    Ok(servers)
}

/// One legacy `[[server]]` entry (`name`, `url`), read as the catalog entry
/// `[servers.<name>]` ([`alias_legacy_server_array`]). Kept for the
/// configuration schema, which admits the array.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Server {
    /// Server name for reference
    pub name: Option<String>,
    /// Server URL
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Fleet {
    /// Fleet name
    pub name: Option<String>,
    /// Fleet members - combination of local testing strategies and remote servers
    #[serde(default)]
    pub member: Vec<FleetMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct FleetMember {
    /// Member type - either a sandbox profile name or "remote"
    #[serde(rename = "type")]
    pub r#type: Option<String>,
    /// For sandbox members: the sandbox profile name. For remote members: server URL
    pub profile: Option<String>,
    /// For remote members: explicit server URL (alternative to server name reference)
    pub url: Option<String>,
}

/// Named sandbox profile for fleet configurations.
///
/// This defines a reusable sandbox profile that can be referenced by fleet members.
/// For sandbox runtime configuration (mode, limits, etc.), see `SandboxConfig` in
/// the `sandbox` module.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxProfile {
    /// Sandbox profile name
    pub name: Option<String>,
    /// Sandbox type
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[cfg(test)]
mod api_key_resolution_tests {
    use super::*;

    fn entry(toml_body: &str) -> ServerEntry {
        parse_servers_catalog(toml_body).expect("parse").remove("dev").expect("dev")
    }

    /// `api_key_file` wins over an inline `api_key`; the file's trailing
    /// newline is trimmed; both key spellings load.
    #[test]
    fn api_key_file_takes_precedence_and_is_trimmed() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("dev.apikey");
        std::fs::write(&key_file, "from-file\n").unwrap();
        for key in ["api_key_file", "api-key-file"] {
            let body = format!(
                "[servers.dev]\nurl = \"https://h.example\"\nauth_mode = \"api_key\"\n\
                 api_key = \"inline\"\n{key} = {:?}\n",
                key_file.display().to_string()
            );
            let parsed = entry(&body);
            assert_eq!(parsed.api_key_file.as_deref(), Some(key_file.as_path()));
            assert_eq!(
                parsed.resolve_api_key().unwrap().as_deref(),
                Some("from-file")
            );
            parsed.validate().unwrap();
        }
    }

    /// An empty key file falls through to the inline key (llm-provider
    /// semantics); a file-only entry validates.
    #[test]
    fn empty_key_file_falls_through_and_file_only_entry_validates() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("empty.apikey");
        std::fs::write(&key_file, "\n").unwrap();
        let mut parsed = ServerEntry {
            fallback_urls: Vec::new(),
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("inline".into()),
            api_key_file: Some(key_file.clone()),
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        assert_eq!(parsed.resolve_api_key().unwrap().as_deref(), Some("inline"));
        parsed.api_key = None;
        parsed.validate().expect("a file reference satisfies auth_mode = api_key");
        assert_eq!(parsed.resolve_api_key().unwrap(), None);
        parsed.api_key_file = None;
        assert!(parsed.validate().is_err());
    }

    /// A missing key file is a clear error naming the file — never a silent
    /// fallback to the inline key, and never containing key material.
    #[test]
    fn missing_key_file_is_an_error_naming_the_file() {
        let parsed = ServerEntry {
            fallback_urls: Vec::new(),
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("inline-secret".into()),
            api_key_file: Some(PathBuf::from("/nonexistent/ah-test/dev.apikey")),
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        let err = parsed.resolve_api_key().unwrap_err();
        assert!(err.contains("/nonexistent/ah-test/dev.apikey"), "{err}");
        assert!(!err.contains("inline-secret"), "{err}");
    }

    /// `~` in the key file path expands to the home directory.
    #[cfg(unix)]
    #[test]
    fn key_file_path_expands_tilde() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::fs::write(home.path().join("k.apikey"), "tilde-key").unwrap();
        let parsed = entry(
            "[servers.dev]\nurl = \"https://h.example\"\nauth-mode = \"api_key\"\napi-key-file = \"~/k.apikey\"\n",
        );
        assert_eq!(
            parsed.resolve_api_key().unwrap().as_deref(),
            Some("tilde-key")
        );
    }

    /// Non-api-key modes never read the file.
    #[test]
    fn header_mode_ignores_key_file() {
        let parsed = ServerEntry {
            fallback_urls: Vec::new(),
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: Some(PathBuf::from("/nonexistent/key")),
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        assert_eq!(parsed.resolve_api_key().unwrap(), None);
    }
}

#[cfg(test)]
mod address_fallback_tests {
    use super::*;

    fn entry(url: &str, fallbacks: &[&str]) -> ServerEntry {
        ServerEntry {
            url: url.to_string(),
            fallback_urls: fallbacks.iter().map(|a| a.to_string()).collect(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        }
    }

    #[test]
    fn fallbacks_sharing_scheme_port_and_path_validate() {
        let e = entry(
            "http://macbook-2012.home.arpa:39030/",
            &["http://10.100.0.19:39030", "http://100.83.29.229:39030"],
        );
        assert!(e.validate().is_ok());
    }

    #[test]
    fn fallback_with_another_scheme_is_refused() {
        let e = entry(
            "http://macbook-2012.home.arpa:39030",
            &["https://100.83.29.229:39030"],
        );
        assert!(e.validate().unwrap_err().contains("must share the scheme, port and path"));
    }

    #[test]
    fn fallback_with_another_port_or_path_is_refused() {
        let port = entry(
            "http://hub.home.arpa:39030",
            &["http://100.83.29.229:39031"],
        );
        assert!(port.validate().is_err());
        let path = entry(
            "http://hub.home.arpa:39030/api",
            &["http://100.83.29.229:39030"],
        );
        assert!(path.validate().is_err());
    }

    #[test]
    fn default_port_is_compared_as_a_port() {
        let implicit = entry("http://hub.home.arpa", &["http://100.83.29.229:80"]);
        assert!(implicit.validate().is_ok());
    }

    #[test]
    fn addresses_are_url_then_fallbacks_in_order() {
        let e = entry("http://a.home.arpa:1", &["http://b:1", "http://c:1"]);
        let all: Vec<&str> = e.addresses().collect();
        assert_eq!(all, ["http://a.home.arpa:1", "http://b:1", "http://c:1"]);
    }

    #[test]
    fn walk_tries_url_then_fallbacks_and_reports_all_refused() {
        let e = entry("http://a:1", &["http://b:1", "http://c:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let mut order = Vec::new();
        while let Ok((index, _, _)) = run.next(t0) {
            order.push(index);
            run.refused(index);
        }
        assert_eq!(order, vec![0, 1, 2]);
        // The walk ended on the list, not the deadline.
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        for _ in 0..3 {
            let (index, _, _) = run.next(t0).unwrap();
            run.refused(index);
        }
        assert_eq!(run.next(t0), Err(AddressFailure::AllAddressesRefused));
    }

    #[test]
    fn exhausted_deadline_is_a_distinct_typed_outcome() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let late = t0 + Duration::from_secs(3);
        assert_eq!(run.next(late), Err(AddressFailure::DeadlineExhausted));
    }

    #[test]
    fn header_wait_is_the_remaining_deadline_not_the_connect_cap() {
        // The per-address cap bounds connection establishment only, which the
        // pool enforces on the client. An attempt that connected may wait for
        // its response headers until the caller's deadline, however long the
        // cap is, so the walk never shortens that wait to the cap.
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (_, _, wait) = run.next(t0).unwrap();
        assert_eq!(wait, Duration::from_secs(3));
        let mut near = AddressSelector::new(&e);
        let mut run = near.begin(t0 + Duration::from_millis(300), t0);
        let (_, _, wait) = run.next(t0).unwrap();
        assert_eq!(wait, Duration::from_millis(300));
    }

    #[test]
    fn a_fallback_that_answers_becomes_sticky_and_is_tried_first() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        let mut again = sel.begin(t0 + Duration::from_secs(3), t0);
        assert_eq!(again.next(t0).unwrap().0, 1);
    }

    #[test]
    fn primary_is_reprobed_after_the_interval_and_returns_when_it_answers() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e).with_reprobe_interval(Duration::from_secs(60));
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        // Before the interval: the fallback is tried first.
        let before = t0 + Duration::from_secs(30);
        assert_eq!(
            sel.begin(before + Duration::from_secs(3), before).next(before).unwrap().0,
            1
        );
        // After the interval: url is tried first, and answers.
        let after = t0 + Duration::from_secs(61);
        let mut run = sel.begin(after + Duration::from_secs(3), after);
        assert_eq!(run.next(after).unwrap().0, 0);
        run.answered(0, after);
        assert_eq!(
            sel.begin(after + Duration::from_secs(3), after).next(after).unwrap().0,
            0
        );
    }

    #[test]
    fn a_failed_reprobe_keeps_the_fallback_and_restarts_the_clock() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e).with_reprobe_interval(Duration::from_secs(60));
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        // The re-probe at 61 s fails; the fallback answers and the clock restarts.
        let at61 = t0 + Duration::from_secs(61);
        let mut run = sel.begin(at61 + Duration::from_secs(3), at61);
        let (primary, _, _) = run.next(at61).unwrap();
        assert_eq!(primary, 0);
        run.refused(0);
        let (fallback, _, _) = run.next(at61).unwrap();
        run.answered(fallback, at61);
        // At 90 s (29 s after the restart) the fallback is still tried first.
        let at90 = t0 + Duration::from_secs(90);
        assert_eq!(
            sel.begin(at90 + Duration::from_secs(3), at90).next(at90).unwrap().0,
            1
        );
    }

    #[test]
    fn refused_sticky_fallback_gives_the_order_back_to_url() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        assert_eq!(run.next(t0).unwrap().0, 1);
        run.refused(1);
        assert_eq!(
            sel.begin(t0 + Duration::from_secs(3), t0).next(t0).unwrap().0,
            0
        );
    }

    #[test]
    fn a_lost_connection_restarts_the_order_at_url() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        assert_eq!(sel.next_reprobe(), Some(t0 + Duration::from_secs(60)));
        sel.connection_lost();
        assert_eq!(sel.next_reprobe(), None);
        assert_eq!(
            sel.begin(t0 + Duration::from_secs(3), t0).next(t0).unwrap().0,
            0
        );
    }

    #[test]
    fn a_failed_reprobe_keeps_the_fallback_and_restarts_only_the_clock() {
        let e = entry("http://a:1", &["http://b:1"]);
        let t0 = Instant::now();
        let mut sel = AddressSelector::new(&e);
        let mut run = sel.begin(t0 + Duration::from_secs(3), t0);
        let (primary, _, _) = run.next(t0).unwrap();
        run.refused(primary);
        let (fallback, _, _) = run.next(t0).unwrap();
        run.answered(fallback, t0);
        let at61 = t0 + Duration::from_secs(61);
        sel.reprobe_failed(at61);
        assert_eq!(sel.next_reprobe(), Some(at61 + Duration::from_secs(60)));
        assert_eq!(
            sel.begin(at61 + Duration::from_secs(3), at61).next(at61).unwrap().0,
            1
        );
    }
}
