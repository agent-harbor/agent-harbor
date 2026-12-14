// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-site modes of an Agent Browser Profile (BRW-AREQ3 in
//! `specs/Browser-Automation/Browser-Command.md`).
//!
//! The operator names sites in the profile's `metadata.json` under
//! `siteModes` and gives each one a mode:
//!
//! - [`SiteMode::Agent`]: full use within the session's capabilities.
//! - [`SiteMode::ReadOnly`]: an agent may read the site (navigate, search with
//!   a `GET` form, fetch), but every request whose method is not *safe* in the
//!   sense of [RFC 9110 §9.2.1](https://www.rfc-editor.org/rfc/rfc9110#section-9.2.1)
//!   (`GET`, `HEAD`, `OPTIONS`, `TRACE`) is refused: form posts, `fetch`
//!   posts, `PUT`/`PATCH`/`DELETE`, beacons. A WebSocket (`ws:`/`wss:`) is
//!   refused too: its opening handshake is a `GET`
//!   ([RFC 6455 §4.1](https://www.rfc-editor.org/rfc/rfc6455#section-4.1)),
//!   but any message sent over the socket afterwards can change state.
//! - [`SiteMode::OperatorOnly`]: an agent makes no request to the site at all.
//!
//! The format and its matching rules are documented in
//! `specs/Agent-Browsers/Agent-Browser-Profiles.md` § Site modes. In short:
//!
//! - `site` is a host: a domain name, an IPv4 address or an IPv6 address
//!   (bare or in brackets). It is not a URL: no scheme, port, path or
//!   wildcard. A mode applies to the host on every scheme and port.
//! - Domains are compared in their ASCII (punycode) form after the
//!   [WHATWG URL host parser](https://url.spec.whatwg.org/#host-parsing)
//!   (which applies [UTS #46](https://www.unicode.org/reports/tr46/) IDNA
//!   mapping: case folding, Unicode to `xn--` labels), with one trailing dot
//!   removed, so `Shop.Example.`, `shop.example` and their IDN spellings are
//!   the same site.
//! - A domain covers itself and every subdomain, on label boundaries:
//!   `shop.example` covers `www.shop.example` but not `myshop.example`. The
//!   most specific (longest) matching domain wins, so a subdomain can have a
//!   different mode from its parent. Matching is not aware of the Public
//!   Suffix List: naming a public suffix (`example`) covers every site under
//!   it.
//! - An IP address covers exactly that address.
//! - A host no entry covers has the policy's `default` mode, `agent` unless
//!   the operator sets another.
//!
//! Parsing is strict: a malformed `siteModes` block is an error, never
//! silently ignored, so callers can fail closed. The Electron automation host
//! re-validates the normalized form it is sent and enforces it
//! (`electron-app/src/main/browser-automation/site-modes.ts`); the two
//! implementations share the test vectors in
//! `tests/fixtures/browser-site-modes/vectors.json`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::net::Ipv6Addr;
use thiserror::Error;
use url::{Host, Url};

/// The `metadata.json` key holding the per-site modes.
pub const SITE_MODES_KEY: &str = "siteModes";

/// What an agent may do on a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SiteMode {
    /// Full use within the session's capabilities. The default.
    #[default]
    Agent,
    /// Reading only: requests with a safe method (RFC 9110 §9.2.1) are
    /// allowed, every other request is refused.
    ReadOnly,
    /// No agent request reaches the site; only the operator uses it.
    OperatorOnly,
}

impl SiteMode {
    /// Every mode, in the order the error messages list them.
    pub const ALL: [SiteMode; 3] = [SiteMode::Agent, SiteMode::ReadOnly, SiteMode::OperatorOnly];

    /// The mode's configuration spelling (`agent`, `read-only`, `operator-only`).
    pub fn as_str(self) -> &'static str {
        match self {
            SiteMode::Agent => "agent",
            SiteMode::ReadOnly => "read-only",
            SiteMode::OperatorOnly => "operator-only",
        }
    }

    /// Parse a mode from its exact configuration spelling (case-sensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == raw)
    }

    /// Whether this mode lets an agent send a request with `method` to the
    /// site. The method is compared case-insensitively.
    pub fn permits_method(self, method: &str) -> bool {
        match self {
            SiteMode::Agent => true,
            SiteMode::OperatorOnly => false,
            SiteMode::ReadOnly => is_safe_method(method),
        }
    }
}

impl fmt::Display for SiteMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `method` is safe per RFC 9110 §9.2.1 (`GET`, `HEAD`, `OPTIONS`,
/// `TRACE`), compared case-insensitively.
pub fn is_safe_method(method: &str) -> bool {
    ["GET", "HEAD", "OPTIONS", "TRACE"]
        .iter()
        .any(|safe| safe.eq_ignore_ascii_case(method))
}

/// A malformed `siteModes` block.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct SiteModesError(String);

impl SiteModesError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// A normalized site host: what a `site` entry names and what a request's
/// host is compared against.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SiteHost {
    /// An ASCII (punycode), lowercase domain without a trailing dot.
    Domain(String),
    /// An IP address in its WHATWG serialization (`127.0.0.1`, `[::1]`).
    Ip(String),
}

impl SiteHost {
    /// The normalized spelling (the form sent to the Electron host).
    pub fn as_str(&self) -> &str {
        match self {
            SiteHost::Domain(domain) => domain,
            SiteHost::Ip(ip) => ip,
        }
    }

    /// Normalize an already-parsed URL host. `None` for a domain with an
    /// empty label, which no rule can name. An IPv4-mapped IPv6 address
    /// (`::ffff:127.0.0.1`) reaches the IPv4 host on a dual-stack machine, so
    /// it is that IPv4 address
    /// ([RFC 4291 §2.5.5.2](https://www.rfc-editor.org/rfc/rfc4291#section-2.5.5.2)).
    fn from_url_host(host: Host<&str>) -> Option<Self> {
        match host {
            Host::Domain(domain) => {
                let domain = domain.strip_suffix('.').unwrap_or(domain).to_ascii_lowercase();
                if domain.is_empty() || domain.split('.').any(str::is_empty) {
                    return None;
                }
                Some(SiteHost::Domain(domain))
            }
            Host::Ipv6(addr) => match addr.to_ipv4_mapped() {
                Some(v4) => Some(SiteHost::Ip(v4.to_string())),
                None => Some(SiteHost::Ip(host.to_string())),
            },
            Host::Ipv4(_) => Some(SiteHost::Ip(host.to_string())),
        }
    }

    /// Whether this rule host covers `request`: the same IP address, or the
    /// same domain or one of its subdomains.
    pub fn covers(&self, request: &SiteHost) -> bool {
        match (self, request) {
            (SiteHost::Ip(rule), SiteHost::Ip(host)) => rule == host,
            (SiteHost::Domain(rule), SiteHost::Domain(host)) => {
                host == rule
                    || (host.len() > rule.len()
                        && host.ends_with(rule.as_str())
                        && host.as_bytes()[host.len() - rule.len() - 1] == b'.')
            }
            _ => false,
        }
    }
}

impl fmt::Display for SiteHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Normalize one `site` entry of the configuration.
///
/// Leading and trailing whitespace is ignored. See the module documentation
/// for what is accepted.
pub fn normalize_site(raw: &str) -> Result<SiteHost, SiteModesError> {
    let site = raw.trim();
    if site.is_empty() {
        return Err(SiteModesError::new("is empty"));
    }
    if site.contains("://") || site.contains('/') || site.contains('?') || site.contains('#') {
        return Err(SiteModesError::new(format!(
            "'{site}' is not a URL: name the host only (for example `shop.example`)"
        )));
    }
    if site.contains('*') {
        return Err(SiteModesError::new(format!(
            "'{site}' contains a wildcard: a site always covers its subdomains, so name the \
             domain itself (`shop.example`)"
        )));
    }
    // A bare IPv6 address (`::1`) is accepted for convenience; the URL host
    // parser only takes the bracketed form.
    let bracketed;
    let candidate = if site.parse::<Ipv6Addr>().is_ok() {
        bracketed = format!("[{site}]");
        bracketed.as_str()
    } else {
        site
    };
    let has_port = match candidate.strip_prefix('[') {
        Some(rest) => rest.split_once(']').is_some_and(|(_, after)| !after.is_empty()),
        None => candidate.contains(':'),
    };
    if has_port {
        return Err(SiteModesError::new(format!(
            "'{site}' includes a port: a mode applies to the host on every port, so name the host \
             only"
        )));
    }
    let host = Host::parse(candidate)
        .map_err(|err| SiteModesError::new(format!("'{site}' is not a valid host: {err}")))?;
    let host_ref = match &host {
        Host::Domain(domain) => Host::Domain(domain.as_str()),
        Host::Ipv4(addr) => Host::Ipv4(*addr),
        Host::Ipv6(addr) => Host::Ipv6(*addr),
    };
    SiteHost::from_url_host(host_ref)
        .ok_or_else(|| SiteModesError::new(format!("'{site}' has an empty label")))
}

/// One `siteModes.sites[]` entry, normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRule {
    /// The host the rule names.
    pub site: SiteHost,
    /// The mode it sets.
    pub mode: SiteMode,
    /// Who wrote the rule and why, when it was not the operator by hand
    /// (`source`): `site-pack:<extension>/<pack>` for the rule enabling a
    /// bundled site pack wrote, the pack's declared default mode for one of
    /// its domains (SITE-AREQ4's "stated reason"). It never changes what the
    /// rule matches or which requests its mode allows, but such a rule never
    /// lets a daemon-hosted browser reach a local address (the Electron
    /// host's `siteModesAdmitLocalHost`; Browser-Command.md § "From inside a
    /// sandbox"); disabling the pack removes exactly the rules carrying its
    /// source.
    pub source: Option<String>,
}

/// The longest `source` a rule may carry.
pub const MAX_RULE_SOURCE_LEN: usize = 200;

/// The `source` prefix of a rule a site pack's enablement wrote.
pub const SITE_PACK_RULE_SOURCE_PREFIX: &str = "site-pack:";

/// The `source` of the rules enabling the site pack `<extension>/<pack>`
/// writes into a profile.
pub fn site_pack_rule_source(extension: &str, pack: &str) -> String {
    format!("{SITE_PACK_RULE_SOURCE_PREFIX}{extension}/{pack}")
}

/// Validate a rule's raw `source` value: absent, or a string of 1 to
/// [`MAX_RULE_SOURCE_LEN`] characters with no control character.
fn parse_rule_source(value: Option<&Value>, label: &str) -> Result<Option<String>, SiteModesError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Value::String(source) = value else {
        return Err(SiteModesError::new(format!(
            "{label}.source must be a string"
        )));
    };
    if source.is_empty()
        || source.chars().count() > MAX_RULE_SOURCE_LEN
        || source.chars().any(char::is_control)
    {
        return Err(SiteModesError::new(format!(
            "{label}.source must be 1 to {MAX_RULE_SOURCE_LEN} characters with no control \
             character"
        )));
    }
    Ok(Some(source.clone()))
}

/// The mode that applies to one host and the rule that set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiteModeMatch<'a> {
    /// The mode in force.
    pub mode: SiteMode,
    /// The rule that matched; `None` when the policy's default applies.
    pub rule: Option<&'a SiteRule>,
}

/// A profile's validated per-site modes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SitePolicy {
    default: SiteMode,
    rules: Vec<SiteRule>,
}

impl SitePolicy {
    /// Parse the raw `siteModes` value of a profile's `metadata.json`. `None`
    /// (the key is absent) is the unrestricted policy: every site is `agent`.
    pub fn from_config(raw: Option<&Value>) -> Result<Self, SiteModesError> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        let object = raw
            .as_object()
            .ok_or_else(|| SiteModesError::new(format!("{SITE_MODES_KEY} must be an object")))?;
        let default = match object.get("default") {
            None => SiteMode::Agent,
            Some(value) => parse_mode(value, &format!("{SITE_MODES_KEY}.default"))?,
        };
        let entries = match object.get("sites") {
            None => &[][..],
            Some(Value::Array(entries)) => entries.as_slice(),
            Some(_) => {
                return Err(SiteModesError::new(format!(
                    "{SITE_MODES_KEY}.sites must be an array"
                )));
            }
        };
        let mut rules: Vec<SiteRule> = Vec::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let label = format!("{SITE_MODES_KEY}.sites[{idx}]");
            let entry = entry
                .as_object()
                .ok_or_else(|| SiteModesError::new(format!("{label} must be an object")))?;
            let site = match entry.get("site") {
                None => return Err(SiteModesError::new(format!("{label}.site is missing"))),
                Some(Value::String(site)) => normalize_site(site)
                    .map_err(|err| SiteModesError::new(format!("{label}.site {err}")))?,
                Some(_) => {
                    return Err(SiteModesError::new(format!(
                        "{label}.site must be a string"
                    )));
                }
            };
            let mode = match entry.get("mode") {
                None => return Err(SiteModesError::new(format!("{label}.mode is missing"))),
                Some(value) => parse_mode(value, &format!("{label}.mode"))?,
            };
            let source = parse_rule_source(entry.get("source"), &label)?;
            if let Some(previous) = rules.iter().position(|rule| rule.site == site) {
                return Err(SiteModesError::new(format!(
                    "{label}.site '{site}' is a duplicate of {SITE_MODES_KEY}.sites[{previous}]"
                )));
            }
            rules.push(SiteRule { site, mode, source });
        }
        Ok(Self { default, rules })
    }

    /// The mode for hosts no rule covers.
    pub fn default_mode(&self) -> SiteMode {
        self.default
    }

    /// The normalized rules, in configuration order.
    pub fn rules(&self) -> &[SiteRule] {
        &self.rules
    }

    /// Whether the policy restricts nothing: every host is `agent`.
    pub fn is_unrestricted(&self) -> bool {
        self.default == SiteMode::Agent
            && self.rules.iter().all(|rule| rule.mode == SiteMode::Agent)
    }

    /// The mode for an already-normalized host.
    pub fn mode_for_site_host(&self, host: &SiteHost) -> SiteModeMatch<'_> {
        let rule = self
            .rules
            .iter()
            .filter(|rule| rule.site.covers(host))
            .max_by_key(|rule| rule.site.as_str().len());
        SiteModeMatch {
            mode: rule.map_or(self.default, |rule| rule.mode),
            rule,
        }
    }

    /// The mode for a URL's host. `None` for a URL without a network host
    /// (`about:blank`, `data:`, `blob:`, `file:`), which no mode governs.
    ///
    /// A network URL whose host has an empty label (`.shop.example`,
    /// `shop..example`) cannot be matched against the rules, yet a browser
    /// may still resolve it (every `*.localhost` name is loopback to
    /// Chromium; a resolver or proxy may drop the stray dots). It gets the
    /// policy's most restrictive mode and no rule: the matcher fails closed.
    pub fn mode_for_url(&self, url: &Url) -> Option<SiteModeMatch<'_>> {
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return None;
        }
        match SiteHost::from_url_host(url.host()?) {
            Some(host) => Some(self.mode_for_site_host(&host)),
            None => Some(SiteModeMatch {
                mode: self.strictest_mode(),
                rule: None,
            }),
        }
    }

    /// The most restrictive mode this policy gives any host.
    pub fn strictest_mode(&self) -> SiteMode {
        let rank = |mode: SiteMode| SiteMode::ALL.iter().position(|m| *m == mode);
        self.rules
            .iter()
            .map(|rule| rule.mode)
            .chain([self.default])
            .max_by_key(|mode| rank(*mode))
            .unwrap_or(self.default)
    }

    /// Whether an agent may send a request with `method` to `url`. A URL
    /// without a network host is always allowed. A `read-only` site refuses
    /// a WebSocket whatever its handshake method (module documentation).
    pub fn permits(&self, url: &Url, method: &str) -> bool {
        self.mode_for_url(url).is_none_or(|matched| {
            let websocket = matches!(url.scheme(), "ws" | "wss");
            !(websocket && matched.mode == SiteMode::ReadOnly)
                && matched.mode.permits_method(method)
        })
    }

    /// The normalized form the Electron automation host receives (and the
    /// `normalized` form of the shared test vectors):
    /// `{ "default": <mode>, "sites": [{ "site": <host>, "mode": <mode>,
    /// "source"?: <source> }] }`, `source` only on a rule that has one.
    pub fn to_wire_json(&self) -> Value {
        json!({
            "default": self.default.as_str(),
            "sites": self
                .rules
                .iter()
                .map(|rule| {
                    let mut entry = json!({ "site": rule.site.as_str(), "mode": rule.mode.as_str() });
                    if let Some(source) = &rule.source {
                        entry["source"] = Value::String(source.clone());
                    }
                    entry
                })
                .collect::<Vec<_>>(),
        })
    }
}

/// The per-site modes of the profile whose directory is `profile_dir`, read
/// from its `metadata.json` the way the Electron automation host reads them
/// (`loadProfileSitePolicy` in `electron-app/src/main/browser-automation/site-modes.ts`):
/// only the raw `siteModes` value is consulted, so an unrelated metadata
/// problem does not block a check that only concerns the modes.
///
/// A missing metadata file is the unrestricted policy. A file that cannot be
/// read or is not a JSON object, and a malformed `siteModes` block, are
/// errors: every agent-driven path that opens a profile's pages calls this
/// first and fails closed on an error, so a typo never lifts a restriction.
pub fn load_profile_site_policy(
    profile_dir: &std::path::Path,
) -> Result<SitePolicy, SiteModesError> {
    let path = profile_dir.join(crate::METADATA_FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(SitePolicy::default()),
        Err(err) => {
            return Err(SiteModesError::new(format!(
                "{} cannot be read: {err}",
                path.display()
            )));
        }
    };
    let metadata: Value = serde_json::from_str(&text).map_err(|err| {
        SiteModesError::new(format!("{} is not valid JSON: {err}", path.display()))
    })?;
    let object = metadata
        .as_object()
        .ok_or_else(|| SiteModesError::new(format!("{} is not a JSON object", path.display())))?;
    SitePolicy::from_config(object.get(SITE_MODES_KEY)).map_err(|err| {
        SiteModesError::new(format!(
            "{} has an invalid {SITE_MODES_KEY} block: {err}",
            path.display()
        ))
    })
}

fn parse_mode(value: &Value, label: &str) -> Result<SiteMode, SiteModesError> {
    let allowed = SiteMode::ALL.map(SiteMode::as_str).join(", ");
    match value {
        Value::String(raw) => SiteMode::parse(raw).ok_or_else(|| {
            SiteModesError::new(format!("{label} '{raw}' is not one of: {allowed}"))
        }),
        _ => Err(SiteModesError::new(format!(
            "{label} must be a string, one of: {allowed}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn vectors() -> Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/browser-site-modes/vectors.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("reading {}: {err}", path.display()));
        serde_json::from_str(&text).expect("vectors.json parses")
    }

    fn policy(vectors: &Value, name: &str) -> SitePolicy {
        SitePolicy::from_config(Some(&vectors["policies"][name]["config"]))
            .unwrap_or_else(|err| panic!("policy {name}: {err}"))
    }

    #[test]
    fn shared_vectors_normalize_to_their_wire_form() {
        let vectors = vectors();
        let policies = vectors["policies"].as_object().expect("policies");
        assert!(!policies.is_empty());
        for (name, entry) in policies {
            assert_eq!(
                policy(&vectors, name).to_wire_json(),
                entry["normalized"],
                "policy {name}"
            );
        }
    }

    #[test]
    fn shared_vectors_mode_cases() {
        let vectors = vectors();
        let cases = vectors["cases"].as_array().expect("cases");
        assert!(cases.len() > 10);
        for case in cases {
            let policy = policy(&vectors, case["policy"].as_str().unwrap());
            let raw_url = case["url"].as_str().unwrap();
            let url = Url::parse(raw_url).unwrap_or_else(|err| panic!("{raw_url}: {err}"));
            let matched = policy.mode_for_url(&url);
            assert_eq!(
                matched.map(|m| m.mode.as_str()),
                case["mode"].as_str(),
                "mode for {raw_url}"
            );
            assert_eq!(
                matched.and_then(|m| m.rule).map(|rule| rule.site.as_str()),
                case["site"].as_str(),
                "matched site for {raw_url}"
            );
        }
    }

    #[test]
    fn shared_vectors_request_decisions() {
        let vectors = vectors();
        for case in vectors["requests"].as_array().expect("requests") {
            let policy = policy(&vectors, case["policy"].as_str().unwrap());
            let raw_url = case["url"].as_str().unwrap();
            let method = case["method"].as_str().unwrap();
            assert_eq!(
                policy.permits(&Url::parse(raw_url).unwrap(), method),
                case["allowed"].as_bool().unwrap(),
                "{method} {raw_url}"
            );
        }
    }

    #[test]
    fn shared_vectors_invalid_configs_are_rejected() {
        let vectors = vectors();
        for case in vectors["invalid_configs"].as_array().expect("invalid_configs") {
            let needle = case["error_contains"].as_str().unwrap();
            match SitePolicy::from_config(Some(&case["config"])) {
                Ok(policy) => panic!("{} parsed as {policy:?}", case["config"]),
                Err(err) => assert!(
                    err.to_string().contains(needle),
                    "error for {} should mention '{needle}': {err}",
                    case["config"]
                ),
            }
        }
    }

    #[test]
    fn websockets_are_refused_on_read_only_sites_only() {
        let policy = SitePolicy::from_config(Some(&json!({
            "sites": [
                { "site": "shop.example", "mode": "read-only" },
                { "site": "auction.example", "mode": "operator-only" }
            ]
        })))
        .unwrap();
        let permits = |url: &str| policy.permits(&Url::parse(url).unwrap(), "GET");
        assert!(!permits("ws://shop.example/socket"));
        assert!(!permits("wss://www.shop.example/socket"));
        assert!(!permits("wss://auction.example/socket"));
        assert!(permits("wss://agent.example/socket"));
        // Plain reads of the read-only site stay allowed.
        assert!(permits("https://shop.example/"));
    }

    #[test]
    fn profile_site_policy_is_read_from_metadata_and_fails_closed() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        // No metadata file: unrestricted.
        assert!(load_profile_site_policy(dir).unwrap().is_unrestricted());
        let metadata = dir.join(crate::METADATA_FILE_NAME);
        std::fs::write(&metadata, r#"{"profileName":"p"}"#).unwrap();
        assert!(load_profile_site_policy(dir).unwrap().is_unrestricted());
        std::fs::write(
            &metadata,
            r#"{"siteModes":{"sites":[{"site":"Shop.Example.","mode":"operator-only"}]}}"#,
        )
        .unwrap();
        let policy = load_profile_site_policy(dir).unwrap();
        assert_eq!(policy.rules()[0].site.as_str(), "shop.example");
        for (text, needle) in [
            (
                r#"{"siteModes":{"sites":[{"site":"shop.example","mode":"operator_only"}]}}"#,
                "siteModes.sites[0].mode",
            ),
            (r#"{"siteModes":null}"#, "siteModes must be an object"),
            ("{not json", "is not valid JSON"),
            ("[]", "is not a JSON object"),
        ] {
            std::fs::write(&metadata, text).unwrap();
            let err = load_profile_site_policy(dir).unwrap_err().to_string();
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn absent_config_is_unrestricted() {
        let policy = SitePolicy::from_config(None).unwrap();
        assert!(policy.is_unrestricted());
        assert_eq!(policy.default_mode(), SiteMode::Agent);
        assert!(policy.permits(&Url::parse("https://shop.example/").unwrap(), "POST"));
    }

    #[test]
    fn unrestricted_only_when_every_mode_is_agent() {
        let agent_only = SitePolicy::from_config(Some(&json!({
            "sites": [{ "site": "shop.example", "mode": "agent" }]
        })))
        .unwrap();
        assert!(agent_only.is_unrestricted());
        let read_only_default =
            SitePolicy::from_config(Some(&json!({ "default": "read-only" }))).unwrap();
        assert!(!read_only_default.is_unrestricted());
        let one_restricted = SitePolicy::from_config(Some(&json!({
            "sites": [{ "site": "shop.example", "mode": "operator-only" }]
        })))
        .unwrap();
        assert!(!one_restricted.is_unrestricted());
    }

    #[test]
    fn most_specific_rule_wins_regardless_of_order() {
        let policy = SitePolicy::from_config(Some(&json!({
            "sites": [
                { "site": "a.b.example", "mode": "agent" },
                { "site": "example", "mode": "operator-only" },
                { "site": "b.example", "mode": "read-only" }
            ]
        })))
        .unwrap();
        let mode = |url: &str| policy.mode_for_url(&Url::parse(url).unwrap()).unwrap().mode;
        assert_eq!(mode("https://x.a.b.example/"), SiteMode::Agent);
        assert_eq!(mode("https://c.b.example/"), SiteMode::ReadOnly);
        assert_eq!(mode("https://other.example/"), SiteMode::OperatorOnly);
    }

    #[test]
    fn domain_rules_never_match_ip_hosts_and_vice_versa() {
        let policy = SitePolicy::from_config(Some(&json!({
            "sites": [
                { "site": "0.1", "mode": "operator-only" },
                { "site": "10.0.0.1", "mode": "read-only" }
            ]
        })))
        .unwrap();
        // `0.1` is an IPv4 number to the WHATWG parser (0.0.0.1), not a
        // domain suffix, so it covers no `*.0.1`-looking name.
        assert_eq!(policy.rules()[0].site, SiteHost::Ip("0.0.0.1".into()));
        let mode = |url: &str| policy.mode_for_url(&Url::parse(url).unwrap()).unwrap().mode;
        assert_eq!(mode("http://0.0.0.1/"), SiteMode::OperatorOnly);
        assert_eq!(mode("http://10.0.0.1/"), SiteMode::ReadOnly);
        // An IP rule covers exactly its address: no "subdomain" of an address.
        assert_eq!(mode("http://10.0.0.10/"), SiteMode::Agent);
        assert_eq!(mode("http://x.10.0.0.1.example/"), SiteMode::Agent);
    }

    #[test]
    fn ipv4_shorthand_normalizes_like_browsers() {
        // The WHATWG host parser reads `127.1` as 127.0.0.1, as Chromium does,
        // so a rule and a request spelled differently still meet.
        assert_eq!(
            normalize_site("127.1").unwrap(),
            SiteHost::Ip("127.0.0.1".into())
        );
        assert_eq!(
            normalize_site("0x7f.0.0.1").unwrap(),
            SiteHost::Ip("127.0.0.1".into())
        );
        let duplicate = SitePolicy::from_config(Some(&json!({
            "sites": [
                { "site": "127.0.0.1", "mode": "agent" },
                { "site": "127.1", "mode": "read-only" }
            ]
        })));
        assert!(duplicate.unwrap_err().to_string().contains("duplicate"));
    }

    #[test]
    fn ipv4_mapped_rules_and_requests_are_ipv4() {
        let policy = SitePolicy::from_config(Some(&json!({
            "sites": [{ "site": "::ffff:10.0.0.1", "mode": "operator-only" }]
        })))
        .unwrap();
        assert_eq!(policy.rules()[0].site.as_str(), "10.0.0.1");
        let mode = |url: &str| policy.mode_for_url(&Url::parse(url).unwrap()).unwrap().mode;
        assert_eq!(mode("http://10.0.0.1/"), SiteMode::OperatorOnly);
        assert_eq!(mode("http://[::ffff:10.0.0.1]/"), SiteMode::OperatorOnly);
        assert_eq!(mode("http://[::ffff:a00:2]/"), SiteMode::Agent);
    }

    #[test]
    fn unmatchable_hosts_get_the_strictest_mode() {
        let policy = SitePolicy::from_config(Some(&json!({
            "default": "agent",
            "sites": [{ "site": "shop.example", "mode": "read-only" }]
        })))
        .unwrap();
        assert_eq!(policy.strictest_mode(), SiteMode::ReadOnly);
        let matched = policy.mode_for_url(&Url::parse("https://.other.example/").unwrap()).unwrap();
        assert_eq!(matched.mode, SiteMode::ReadOnly);
        assert!(matched.rule.is_none());
        assert_eq!(SitePolicy::default().strictest_mode(), SiteMode::Agent);
        // Schemes that never reach a network host are not governed.
        assert!(policy.mode_for_url(&Url::parse("file://shop.example/x").unwrap()).is_none());
    }

    #[test]
    fn localhost_names_are_plain_domains() {
        let policy = SitePolicy::from_config(Some(&json!({
            "sites": [{ "site": "localhost", "mode": "operator-only" }]
        })))
        .unwrap();
        let mode = |url: &str| policy.mode_for_url(&Url::parse(url).unwrap()).unwrap().mode;
        assert_eq!(mode("http://localhost:3000/"), SiteMode::OperatorOnly);
        assert_eq!(mode("http://shop.localhost:3000/"), SiteMode::OperatorOnly);
        // Not an alias resolution: 127.0.0.1 is a different host.
        assert_eq!(mode("http://127.0.0.1:3000/"), SiteMode::Agent);
    }

    #[test]
    fn safe_methods_are_case_insensitive() {
        for method in ["GET", "get", "Head", "OPTIONS", "trace"] {
            assert!(SiteMode::ReadOnly.permits_method(method), "{method}");
        }
        for method in [
            "POST", "post", "PUT", "PATCH", "DELETE", "CONNECT", "PROPFIND", "",
        ] {
            assert!(!SiteMode::ReadOnly.permits_method(method), "{method}");
        }
        assert!(!SiteMode::OperatorOnly.permits_method("GET"));
        assert!(SiteMode::Agent.permits_method("DELETE"));
    }

    #[test]
    fn modes_round_trip_through_serde() {
        for mode in SiteMode::ALL {
            let value = serde_json::to_value(mode).unwrap();
            assert_eq!(value, Value::String(mode.as_str().into()));
            assert_eq!(serde_json::from_value::<SiteMode>(value).unwrap(), mode);
            assert_eq!(SiteMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(SiteMode::parse("READ-ONLY"), None);
    }
}
