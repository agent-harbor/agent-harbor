// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the capture building blocks never let out (SAA-AREQ5): secure text
//! fields, private and incognito browser windows, capture-protected surfaces,
//! the configured deny lists of applications and URLs, and any time capture
//! is paused.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "SAA-AREQ5" and § "Capture
//! building blocks as implemented (SDS15)".
//!
//! # Fail closed
//!
//! Every rule here answers "may this be captured?", and every state the rule
//! cannot establish answers **no**: a window whose application cannot be
//! identified while a deny list is configured, a browser window whose URL
//! cannot be read while URL patterns are configured, a window whose capture
//! protection the platform cannot report, an unparseable URL. Such a window
//! is excluded with [`ExclusionReason::UnknownState`]. Over-exclusion costs a
//! missing archive entry; under-exclusion would store a password.
//!
//! # Matching
//!
//! **Applications** ([`AppPattern`]): an entry is compared, case-insensitively,
//! with every identity the platform reports for the window's application
//! (application id, bundle id, and the application name: X11 `WM_CLASS`, the
//! process name). `*` matches any run of characters. A window with no
//! identity at all is excluded whenever a deny list is configured.
//!
//! **URLs** ([`UrlPattern`]): `host`, `host:port`, `host/path-prefix`, or
//! `scheme://host[:port][/path-prefix]`; a leading `*.` is accepted and means
//! the same as the bare host, and so does a leading `www.` (Chromium's bar
//! hides it, so `www.bank.example` must match the `bank.example/…` it
//! shows). Hosts compare after IDNA (UTS #46) mapping to
//! ASCII, so `bücher.example` and `xn--bcher-kva.example` are one host, and
//! case-insensitively, without a trailing dot; a host covers its
//! subdomains. Userinfo in the observed URL is never mistaken for the host
//! (`https://bank.example@other.example/` is on `other.example`), and a
//! pattern with userinfo, a query or a fragment is refused. Ports compare
//! with the scheme's default filled in (`https://h/` is port 443). A path
//! prefix matches at a segment boundary, case-insensitively and after
//! percent-decoding, so `/Private`, `/private/` and `/%70rivate` are all
//! under `/private`. A URL shown without a scheme (browsers hide `https://`)
//! matches a pattern's scheme and port whatever they are.
//!
//! WHATWG URL Standard (the parser the `url` crate implements):
//! <https://url.spec.whatwg.org/>; UTS #46 (IDNA):
//! <https://www.unicode.org/reports/tr46/>.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_desktop_guiassert::contract::Node;
use serde::Serialize;

/// Why a window (or the whole screen) was not captured. Recorded instead of
/// the content, and nothing else about the window is: the reason names a
/// rule, never the application, title or URL that matched it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExclusionReason {
    /// Capture is paused (configuration, or a [`PauseGate`]), including a
    /// pause that raced a capture in progress.
    Paused,
    /// A private or incognito browser window.
    PrivateWindow,
    /// The platform marks the window as protected from capture.
    CaptureProtected,
    /// The window's application is on the deny list.
    DeniedApp,
    /// The window shows a URL on the deny list.
    DeniedUrl,
    /// A state the rules need could not be established (an accessibility
    /// timeout, an unidentifiable application, an unreadable URL): excluded
    /// because it might have been any of the above.
    UnknownState,
    /// An Agent Harbor window of our own (the Electron GUI, the TUI's terminal,
    /// or a browser tab showing the daemon's WebUI). Excluded by default so the
    /// archive cannot launder Agent Harbor content past its budgets and masking
    /// (`specs/Screen-Activity-Archive.md` § "SAA-AREQ9"; SDS27 deliverable 5).
    AgentHarborWindow,
    /// The live page of an open approval request (`specs/Interactive-Login-Requests.md`
    /// APR-AREQ3): the person's own payment, identity or address entry. Never
    /// recorded, whatever the deny lists and the Agent Harbor opt-in say.
    ApprovalSurface,
}

/// The verdict on one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowVerdict {
    Allowed,
    Excluded(ExclusionReason),
}

/// A malformed deny-list entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} pattern {pattern:?}: {reason}")]
pub struct PatternError {
    pub kind: &'static str,
    pub pattern: String,
    pub reason: String,
}

fn pattern_error(kind: &'static str, pattern: &str, reason: impl Into<String>) -> PatternError {
    PatternError {
        kind,
        pattern: pattern.to_string(),
        reason: reason.into(),
    }
}

// ---------------------------------------------------------------------------
// Applications
// ---------------------------------------------------------------------------

/// One application deny-list entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPattern {
    /// Lowercased, split at `*`.
    parts: Vec<String>,
    wildcard: bool,
}

impl AppPattern {
    /// Parse an entry (see the module documentation).
    pub fn parse(raw: &str) -> Result<Self, PatternError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().all(|c| c == '*') {
            return Err(pattern_error(
                "application",
                raw,
                "an entry must name something (an empty or all-`*` entry would match every \
                 application)",
            ));
        }
        let lower = trimmed.to_lowercase();
        Ok(Self {
            wildcard: lower.contains('*'),
            parts: lower.split('*').map(str::to_string).collect(),
        })
    }

    /// Whether `identity` (an application id, bundle id or name) matches.
    pub fn matches(&self, identity: &str) -> bool {
        let candidate = identity.trim().to_lowercase();
        if candidate.is_empty() {
            return false;
        }
        if !self.wildcard {
            return candidate == self.parts[0];
        }
        glob_match(&self.parts, &candidate)
    }
}

/// `parts` are the pieces between `*`s: the first must be a prefix, the last
/// a suffix, the rest appear in order.
fn glob_match(parts: &[String], candidate: &str) -> bool {
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return false;
    };
    if !candidate.starts_with(first.as_str()) {
        return false;
    }
    let mut rest = &candidate[first.len()..];
    let middle = &parts[1..parts.len() - 1];
    for part in middle {
        match rest.find(part.as_str()) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last.as_str())
}

// ---------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------

/// One URL deny-list entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlPattern {
    scheme: Option<String>,
    host: String,
    port: Option<u16>,
    /// Lowercased, percent-decoded, without a trailing `/` (empty: any path).
    path_prefix: String,
}

/// A URL as a browser window showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedUrl {
    /// `None` when the browser showed no scheme.
    scheme: Option<String>,
    host: Option<String>,
    /// The port, the scheme's default filled in; `None` when unknown.
    port: Option<u16>,
    path: String,
}

/// Lowercase ASCII host without a trailing dot, as the `url` crate gives it
/// (IDNA-mapped for the special schemes).
fn host_of(url: &url::Url) -> Option<String> {
    let host = match url.host()? {
        url::Host::Domain(d) => d.to_ascii_lowercase(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => format!("[{ip}]"),
    };
    let host = host.trim_end_matches('.').to_string();
    (!host.is_empty()).then_some(host)
}

/// Percent-decode (invalid escapes stay literal) and lowercase, so a path
/// prefix cannot be dodged by escaping or case.
fn normalized_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8_lossy(&out).to_lowercase();
    decoded.trim_end_matches('/').to_string()
}

fn split_scheme(raw: &str) -> (Option<&str>, &str) {
    match raw.find("://") {
        Some(i)
            if i > 0
                && raw[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            (Some(&raw[..i]), &raw[i + 3..])
        }
        _ => (None, raw),
    }
}

impl UrlPattern {
    /// Parse an entry (see the module documentation).
    pub fn parse(raw: &str) -> Result<Self, PatternError> {
        let err = |reason: &str| pattern_error("URL", raw, reason);
        let trimmed = raw.trim();
        let (scheme, rest) = split_scheme(trimmed);
        let rest = rest.strip_prefix("*.").unwrap_or(rest);
        if rest.is_empty() {
            return Err(err("a URL pattern needs a host"));
        }
        let explicit_port = authority_port(rest).map_err(|reason| err(&reason))?;
        // A placeholder scheme that is special (so the host is IDNA-mapped)
        // and has a known default port.
        let url = url::Url::parse(&format!("{}://{rest}", scheme.unwrap_or("https")))
            .map_err(|e| err(&e.to_string()))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(err("a URL pattern may not carry userinfo"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(err("a URL pattern may not carry a query or a fragment"));
        }
        let host = host_of(&url).ok_or_else(|| err("a URL pattern needs a host"))?;
        // Chromium's address bar hides a leading `www.` (with the scheme)
        // until it is focused, so `www.bank.example` must also match the
        // `bank.example/…` the bar shows. Dropping the label makes the
        // pattern cover the bare host and all its subdomains: more, never
        // less, than was asked for. A host with nothing but `www.` before
        // its last label (`www.example`) is kept as written.
        let host = match host.strip_prefix("www.") {
            Some(bare) if bare.contains('.') => bare.to_string(),
            _ => host,
        };
        Ok(Self {
            scheme: scheme.map(str::to_ascii_lowercase),
            host,
            port: explicit_port,
            path_prefix: normalized_path(url.path()),
        })
    }

    /// Whether `url` falls under this pattern.
    pub fn matches(&self, url: &ObservedUrl) -> bool {
        let Some(host) = &url.host else {
            return false;
        };
        let host_matches = *host == self.host
            || (!self.host.starts_with('[')
                && host.len() > self.host.len()
                && host.ends_with(&self.host)
                && host.as_bytes()[host.len() - self.host.len() - 1] == b'.');
        if !host_matches {
            return false;
        }
        // An unknown scheme or port matches whatever the pattern names: the
        // window may be exactly what the pattern excludes.
        if matches!((&self.scheme, &url.scheme), (Some(want), Some(have)) if want != have) {
            return false;
        }
        if matches!((self.port, url.port), (Some(want), Some(have)) if want != have) {
            return false;
        }
        if self.path_prefix.is_empty() {
            return true;
        }
        let path = &url.path;
        path == &self.path_prefix
            || (path.starts_with(&self.path_prefix)
                && path.as_bytes().get(self.path_prefix.len()) == Some(&b'/'))
    }
}

/// The port written in `rest`'s authority, if any (parsed by hand because
/// the `url` crate drops a port equal to the placeholder scheme's default).
fn authority_port(rest: &str) -> Result<Option<u16>, String> {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let after_host = match host_port.strip_prefix('[') {
        Some(v6) => match v6.find(']') {
            Some(i) => &v6[i + 1..],
            None => return Err("an unterminated IPv6 address".into()),
        },
        None => match host_port.rfind(':') {
            Some(i) => &host_port[i..],
            None => "",
        },
    };
    match after_host.strip_prefix(':') {
        None => Ok(None),
        Some("") => Err("an empty port".into()),
        Some(port) => port
            .parse::<u16>()
            .map(Some)
            .map_err(|_| format!("port {port:?} is not a number from 0 to 65535")),
    }
}

impl ObservedUrl {
    /// Parse what a browser's address bar shows. `None` when it is not a URL
    /// (which, with URL patterns configured, excludes the window).
    pub fn parse(shown: &str) -> Option<Self> {
        let shown = shown.trim();
        if shown.is_empty() || shown.chars().any(char::is_whitespace) {
            return None;
        }
        let (scheme, _) = split_scheme(shown);
        // `about:blank`, `data:…`: a scheme without `//`. Told apart from
        // `host:port` by what follows the colon.
        let opaque = scheme.is_none()
            && shown.split_once(':').is_some_and(|(head, tail)| {
                !head.is_empty()
                    && head.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                    && !tail.starts_with(|c: char| c.is_ascii_digit())
            });
        let (url, scheme_known) = if scheme.is_some() || opaque {
            (url::Url::parse(shown).ok()?, true)
        } else {
            // `example.com/inbox`: browsers hide the scheme. Parsed as
            // https for the host and path only; the scheme and port stay
            // unknown unless the text names a port.
            (url::Url::parse(&format!("https://{shown}")).ok()?, false)
        };
        let explicit = if scheme_known {
            None
        } else {
            authority_port(shown).ok().flatten()
        };
        Some(Self {
            scheme: scheme_known.then(|| url.scheme().to_ascii_lowercase()),
            host: host_of(&url),
            port: if scheme_known {
                url.port_or_known_default()
            } else {
                explicit
            },
            path: normalized_path(url.path()),
        })
    }
}

// ---------------------------------------------------------------------------
// Private windows and browsers
// ---------------------------------------------------------------------------

/// Window-title endings with which browsers mark a private window, compared
/// lowercased: Chromium and Chrome append " (Incognito)" to the window's
/// accessible title, Brave " (Private)", Edge "InPrivate", Firefox and its
/// forks "Private Browsing" ("… — Mozilla Firefox Private Browsing").
pub const PRIVATE_TITLE_SUFFIXES: &[&str] = &[
    "(incognito)",
    "(private)",
    "private browsing",
    "inprivate",
    "[inprivate]",
    "(inprivate)",
];

/// Title fragments that mark a private window anywhere in the title, compared
/// lowercased: Edge puts "[InPrivate]" before its own name.
pub const PRIVATE_TITLE_INFIXES: &[&str] = &["[inprivate]"];

/// Applications whose every window is private: Tor Browser, and Mullvad
/// Browser, which runs in permanent private browsing mode and so shows no
/// private marker in its titles (a Firefox fork with
/// `browser.privatebrowsing.autostart`).
pub const ALWAYS_PRIVATE_APPS: &[&str] = &[
    "torbrowser",
    "tor browser",
    "org.torproject.*",
    "mullvadbrowser",
    "mullvad browser",
    "net.mullvad.mullvadbrowser",
];

/// Applications that are web browsers, so a window of theirs whose URL
/// cannot be read is an unknown state when URL patterns are configured.
///
/// Every identity a platform may report counts: the X11 `WM_CLASS`
/// (`microsoft-edge`), the AT-SPI application name (`Microsoft Edge`) and a
/// Flatpak or Snap application id (`com.microsoft.Edge`, `com.opera.Opera`,
/// `chromium_chromium`), so each browser is matched in all of its spellings.
pub const BROWSER_APPS: &[&str] = &[
    "*chromium*",
    "*chrome*",
    "*firefox*",
    "*brave*",
    "*msedge*",
    "microsoft-edge*",
    "*microsoft edge*",
    "com.microsoft.edge*",
    "*vivaldi*",
    "*opera*",
    "*mullvad*browser*",
    "*epiphany*",
    "safari",
    "com.apple.safari*",
    "*librewolf*",
    "*waterfox*",
    "*floorp*",
    "torbrowser",
    "tor browser",
    "org.torproject.*",
    "org.mozilla.*",
];

/// Accessible names of browsers' address bars, compared lowercased: Chromium
/// "Address and search bar", Firefox "Search or enter address", Safari
/// "Smart Search field", Epiphany and generic "Address", "Location", "URL".
pub const ADDRESS_BAR_NAMES: &[&str] = &[
    "address and search bar",
    "search or enter address",
    "smart search field",
    "address",
    "address bar",
    "location",
    "url",
];

/// Application identities of Agent Harbor's own windows (SAA-AREQ9), matched
/// against every identity the platform reports: the Electron GUI's bundle id
/// (`com.agentharbor.AgentHarbor`, `electron-app/electron-builder.yml`), its
/// X11 `WM_CLASS` / package name (`agent-harbor-gui`), its product name
/// (`Agent Harbor`), and the `ah` process that hosts the TUI. These are
/// matched exactly or as globs like any other [`AppPattern`], so `ah` matches
/// only a window whose application identity is exactly `ah`, never a substring
/// of another name.
pub const AGENT_HARBOR_APPS: &[&str] = &[
    "com.agentharbor.*",
    "agent-harbor-gui",
    "agent harbor",
    "agent-harbor",
    "ah",
];

/// The application identity (X11 `WM_CLASS`, Wayland `app_id`) that Agent
/// Harbor gives the browser window of an approval request's prepared surface,
/// followed by the request id: `ah-approval-surface-<request id>`. The window
/// is launched with Chromium's `--class` switch
/// (<https://peter.sh/experiments/chromium-command-line-switches/#class>), so
/// the platform reports it as the window's application identity.
pub const APPROVAL_SURFACE_APP_ID_PREFIX: &str = "ah-approval-surface-";

/// [`AppPattern`] source matching every approval surface window.
pub const APPROVAL_SURFACE_APPS: &[&str] = &["ah-approval-surface-*"];

/// The application identity of the window of approval request `request_id`.
pub fn approval_surface_app_id(request_id: &str) -> String {
    format!("{APPROVAL_SURFACE_APP_ID_PREFIX}{request_id}")
}

fn patterns(raw: &[&str]) -> Vec<AppPattern> {
    raw.iter().filter_map(|p| AppPattern::parse(p).ok()).collect()
}

/// Whether a title or accessible window name marks a private window.
pub fn has_private_marker(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    PRIVATE_TITLE_SUFFIXES.iter().any(|s| lower.ends_with(s))
        || PRIVATE_TITLE_INFIXES.iter().any(|s| lower.contains(s))
}

/// Whether `node` is a secure text field: GuiAssert's `protected` state (its
/// C3, the AT-SPI `password text` role and macOS `AXSecureTextField`) or a
/// password role spelled natively.
pub fn is_secure_field(node: &Node) -> bool {
    node.states.iter().any(|s| s == "protected")
        || [node.role.as_str(), node.native_role.as_str()].iter().any(|role| {
            let role = role.to_ascii_lowercase();
            role == "password text" || role == "password-text" || role == "axsecuretextfield"
        })
}

/// What a browser window's URL is known to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlFact {
    /// Not a browser window.
    NotABrowser,
    /// The address bar's text.
    Shown(String),
    /// A browser window whose address bar could not be read.
    Unknown,
}

/// What the rules look at for one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFacts {
    /// Every identity the platform gives the window's application
    /// (application id, bundle id, name); empty when it gives none.
    pub identities: Vec<String>,
    /// The window title.
    pub title: Option<String>,
    /// The accessible name of the window node (Chromium marks incognito
    /// there).
    pub accessible_name: Option<String>,
    pub url: UrlFact,
    /// `None`: the platform cannot say.
    pub capture_protected: Option<bool>,
}

// ---------------------------------------------------------------------------
// The policy
// ---------------------------------------------------------------------------

/// The exclusion rules in force.
#[derive(Debug, Clone)]
pub struct ExclusionPolicy {
    paused: bool,
    deny_apps: Vec<AppPattern>,
    deny_urls: Vec<UrlPattern>,
    always_private: Vec<AppPattern>,
    browsers: Vec<AppPattern>,
    /// Agent Harbor's own application identities (SAA-AREQ9). Non-empty by
    /// default; cleared only by the archive-Agent-Harbor opt-in.
    agent_harbor: Vec<AppPattern>,
    /// The windows of open approval surfaces (APR-AREQ3). Unlike the Agent
    /// Harbor list this is never cleared: the surface shows what the person
    /// types into a payment, identity or address field.
    approval_surface: Vec<AppPattern>,
    /// The daemon's WebUI origins (`host[:port]`), so a browser tab showing
    /// the WebUI is recognised by its URL even when its application is a
    /// generic browser (SAA-AREQ9). Supplied at runtime; empty until set.
    agent_harbor_origins: Vec<UrlPattern>,
    enforce: bool,
}

impl ExclusionPolicy {
    /// The rules for `paused` and the configured deny lists (strings in the
    /// syntax of the module documentation). A malformed entry is an error: the
    /// caller must refuse to capture rather than capture what it meant to
    /// exclude.
    pub fn new(
        paused: bool,
        deny_apps: &[String],
        deny_urls: &[String],
    ) -> Result<Self, PatternError> {
        Ok(Self {
            paused,
            deny_apps: deny_apps.iter().map(|p| AppPattern::parse(p)).collect::<Result<_, _>>()?,
            deny_urls: deny_urls.iter().map(|p| UrlPattern::parse(p)).collect::<Result<_, _>>()?,
            always_private: patterns(ALWAYS_PRIVATE_APPS),
            browsers: patterns(BROWSER_APPS),
            agent_harbor: patterns(AGENT_HARBOR_APPS),
            approval_surface: patterns(APPROVAL_SURFACE_APPS),
            agent_harbor_origins: Vec::new(),
            enforce: true,
        })
    }

    /// Also recognise the WebUI by the daemon's web `origins` (SAA-AREQ9): a
    /// browser tab whose URL is under one of them is an Agent Harbor window
    /// even though its application is a generic browser. Each origin is a
    /// [`UrlPattern`] (`host`, `host:port`, `scheme://host[:port]`); a
    /// malformed one is an error, so capture refuses rather than archive the
    /// WebUI. The daemon passes the origins `ah webui` binds.
    pub fn with_agent_harbor_origins(mut self, origins: &[String]) -> Result<Self, PatternError> {
        self.agent_harbor_origins =
            origins.iter().map(|p| UrlPattern::parse(p)).collect::<Result<_, _>>()?;
        Ok(self)
    }

    /// The archive-Agent-Harbor opt-in (SAA-AREQ9): stop excluding Agent
    /// Harbor's own windows by this rule, because the user chose to archive
    /// them. The entries they then produce must be stored at the sensitivity
    /// of the source they show — that routing is not yet wired, so this is
    /// used only by tests and negative controls for now.
    pub fn archiving_agent_harbor_windows(mut self) -> Self {
        self.agent_harbor.clear();
        self.agent_harbor_origins.clear();
        self
    }

    /// The always-on rules only: no pause, empty deny lists.
    pub fn always_on() -> Self {
        Self::new(false, &[], &[]).expect("empty lists parse")
    }

    /// **Negative controls only**: a policy that excludes nothing, not even
    /// secure fields, so a test can show that the scene it captures with the
    /// real policy really contains what the policy removes. Compiled only
    /// with the `negative-control` feature, which no shipped binary enables.
    #[cfg(feature = "negative-control")]
    pub fn disabled_for_negative_control() -> Self {
        Self {
            enforce: false,
            ..Self::always_on()
        }
    }

    /// Whether the rules are applied (false only for a negative control).
    pub fn enforces(&self) -> bool {
        self.enforce
    }

    /// Whether capture is paused by configuration.
    pub fn paused(&self) -> bool {
        self.enforce && self.paused
    }

    /// Whether URL patterns are configured (a deny list, or the WebUI origins
    /// that mark an Agent Harbor browser tab), so a browser window whose URL
    /// cannot be read is an unknown state that fails closed.
    pub fn has_url_patterns(&self) -> bool {
        !self.deny_urls.is_empty() || !self.agent_harbor_origins.is_empty()
    }

    /// Whether `identities` name one of Agent Harbor's own applications
    /// (SAA-AREQ9).
    pub fn is_agent_harbor_app(&self, identities: &[&str]) -> bool {
        identities.iter().any(|id| self.agent_harbor.iter().any(|p| p.matches(id)))
    }

    /// Whether `identities` name the window of an open approval surface
    /// (APR-AREQ3).
    pub fn is_approval_surface(&self, identities: &[&str]) -> bool {
        identities.iter().any(|id| self.approval_surface.iter().any(|p| p.matches(id)))
    }

    /// Whether `identities` name a web browser.
    pub fn is_browser(&self, identities: &[String]) -> bool {
        identities.iter().any(|id| self.browsers.iter().any(|p| p.matches(id)))
    }

    /// Whether a secure field is removed (always, unless a negative control).
    pub fn removes_secure_fields(&self) -> bool {
        self.enforce
    }

    /// The verdict on one window (see the module documentation for the rules
    /// and why an unknown state excludes).
    pub fn assess(&self, facts: &WindowFacts) -> WindowVerdict {
        use ExclusionReason as R;
        if !self.enforce {
            return WindowVerdict::Allowed;
        }
        if self.paused {
            return WindowVerdict::Excluded(R::Paused);
        }
        let identities: Vec<&str> =
            facts.identities.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        // APR-AREQ3: the live page of an approval request is never recorded.
        // Checked before every other rule, and by identity alone, so that no
        // configuration (a deny list, the archive-Agent-Harbor opt-in) and no
        // unreadable state of the window can let a frame of it out.
        if self.is_approval_surface(&identities) {
            return WindowVerdict::Excluded(R::ApprovalSurface);
        }
        // SAA-AREQ9: Agent Harbor's own windows are excluded by default, like a
        // password field, so the archive cannot launder content past the read
        // budgets and masking that govern it. The GUI and TUI are recognised by
        // application identity; the WebUI, which runs in a generic browser, by
        // the daemon's origin in the window's URL (checked in the URL section
        // below so an unreadable bar fails closed as an unknown state).
        if self.is_agent_harbor_app(&identities) {
            return WindowVerdict::Excluded(R::AgentHarborWindow);
        }
        if !self.deny_apps.is_empty() {
            if identities.is_empty() {
                return WindowVerdict::Excluded(R::UnknownState);
            }
            if identities.iter().any(|id| self.deny_apps.iter().any(|p| p.matches(id))) {
                return WindowVerdict::Excluded(R::DeniedApp);
            }
        }
        let marked_private = [&facts.title, &facts.accessible_name]
            .into_iter()
            .flatten()
            .any(|t| has_private_marker(t));
        if marked_private
            || identities.iter().any(|id| self.always_private.iter().any(|p| p.matches(id)))
        {
            return WindowVerdict::Excluded(R::PrivateWindow);
        }
        match facts.capture_protected {
            Some(true) => return WindowVerdict::Excluded(R::CaptureProtected),
            None => return WindowVerdict::Excluded(R::UnknownState),
            Some(false) => {}
        }
        if self.deny_urls.is_empty() && self.agent_harbor_origins.is_empty() {
            return WindowVerdict::Allowed;
        }
        match &facts.url {
            UrlFact::NotABrowser => WindowVerdict::Allowed,
            UrlFact::Unknown => WindowVerdict::Excluded(R::UnknownState),
            UrlFact::Shown(shown) => match ObservedUrl::parse(shown) {
                None => WindowVerdict::Excluded(R::UnknownState),
                // The WebUI is checked first: a daemon-served tab is an Agent
                // Harbor window whatever else a deny list might also say.
                Some(url) if self.agent_harbor_origins.iter().any(|p| p.matches(&url)) => {
                    WindowVerdict::Excluded(R::AgentHarborWindow)
                }
                Some(url) if self.deny_urls.iter().any(|p| p.matches(&url)) => {
                    WindowVerdict::Excluded(R::DeniedUrl)
                }
                Some(_) => WindowVerdict::Allowed,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Pause
// ---------------------------------------------------------------------------

/// A pause switch shared by whoever pauses capture (a UI, a hotkey) and every
/// capture in progress.
///
/// A capture takes a [`PauseTicket`] before it reads anything and checks it
/// again before it releases anything ([`PauseGate::still_valid`]). A pause
/// that lands in between, even one already lifted again, invalidates the
/// ticket, so a capture that raced a pause is discarded whole rather than
/// released half-paused.
#[derive(Debug, Clone, Default)]
pub struct PauseGate {
    /// `generation << 1 | paused`. Every pause and resume bumps the
    /// generation.
    state: Arc<AtomicU64>,
}

/// Proof that capture was not paused when a capture began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseTicket(u64);

impl PauseGate {
    /// An unpaused gate.
    pub fn new() -> Self {
        Self::default()
    }

    /// Pause capture.
    pub fn pause(&self) {
        self.flip(true);
    }

    /// Resume capture.
    pub fn resume(&self) {
        self.flip(false);
    }

    fn flip(&self, paused: bool) {
        let _ = self.state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
            Some(((s >> 1).wrapping_add(1) << 1) | u64::from(paused))
        });
    }

    /// Whether capture is paused now.
    pub fn is_paused(&self) -> bool {
        self.state.load(Ordering::SeqCst) & 1 == 1
    }

    /// A ticket for a capture that begins now, or `None` while paused.
    pub fn ticket(&self) -> Option<PauseTicket> {
        let state = self.state.load(Ordering::SeqCst);
        (state & 1 == 0).then_some(PauseTicket(state))
    }

    /// Whether no pause (or resume) happened since `ticket` was taken.
    pub fn still_valid(&self, ticket: PauseTicket) -> bool {
        self.state.load(Ordering::SeqCst) == ticket.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(p: &str) -> UrlPattern {
        UrlPattern::parse(p).unwrap_or_else(|e| panic!("{e}"))
    }

    fn shown(s: &str) -> ObservedUrl {
        ObservedUrl::parse(s).unwrap_or_else(|| panic!("{s} does not parse"))
    }

    fn facts(identities: &[&str], title: &str, url: UrlFact) -> WindowFacts {
        WindowFacts {
            identities: identities.iter().map(|s| s.to_string()).collect(),
            title: Some(title.to_string()),
            accessible_name: None,
            url,
            capture_protected: Some(false),
        }
    }

    #[test]
    fn url_patterns_match_hosts_case_insensitively_and_cover_subdomains() {
        let p = url("Bank.Example");
        for yes in [
            "https://bank.example/",
            "https://BANK.EXAMPLE/login",
            "http://www.bank.example:8080/x",
            "bank.example/statements",
            "https://bank.example./",
        ] {
            assert!(p.matches(&shown(yes)), "{yes}");
        }
        for no in [
            "https://notbank.example/",
            "https://bank.example.other.test/",
            "https://example/",
        ] {
            assert!(!p.matches(&shown(no)), "{no}");
        }
        assert_eq!(url("*.bank.example"), p);
    }

    /// SDS15 review: Chromium shows `bank.example/statements` for
    /// `https://www.bank.example/statements` while its bar is not focused,
    /// so a `www.` pattern matched nothing the bar showed.
    #[test]
    fn a_www_pattern_matches_the_host_a_browser_shows_without_it() {
        let p = url("www.bank.example");
        assert!(p.matches(&shown("bank.example/statements")));
        assert!(p.matches(&shown("https://www.bank.example/statements")));
        assert!(p.matches(&shown("https://bank.example/")));
        assert!(!p.matches(&shown("https://notbank.example/")));
        assert_eq!(
            url("https://www.bank.example/a"),
            url("https://bank.example/a")
        );
        // A two-label host keeps its `www.`.
        assert!(!url("www.example").matches(&shown("https://example/")));
    }

    /// SDS15 review: a browser installed as a Flatpak reports its
    /// application id (`com.microsoft.Edge`, `com.opera.Opera`) and an
    /// AT-SPI name with a space (`Microsoft Edge`); none of them was
    /// recognised, so with URL patterns set a window whose bar could not be
    /// read was captured instead of failing closed.
    #[test]
    fn browsers_are_recognised_in_every_spelling_their_platform_reports() {
        let policy = ExclusionPolicy::new(false, &[], &["bank.example".into()]).unwrap();
        for identity in [
            "com.microsoft.Edge",
            "Microsoft Edge",
            "microsoft-edge",
            "com.opera.Opera",
            "Opera",
            "org.chromium.Chromium",
            "com.google.Chrome",
            "org.mozilla.firefox",
            "firefox_firefox",
            "com.brave.Browser",
        ] {
            assert!(policy.is_browser(&[identity.to_string()]), "{identity}");
        }
        // Mullvad Browser is always private: it shows no marker.
        for identity in ["Mullvad Browser", "net.mullvad.MullvadBrowser"] {
            assert_eq!(
                ExclusionPolicy::always_on().assess(&facts(
                    &[identity],
                    "Start",
                    UrlFact::NotABrowser
                )),
                WindowVerdict::Excluded(ExclusionReason::PrivateWindow)
            );
        }
    }

    #[test]
    fn userinfo_is_never_the_host() {
        // The host of `https://bank.example@other.example/` is other.example.
        let trick = shown("https://bank.example@other.example/");
        assert!(!url("bank.example").matches(&trick));
        assert!(url("other.example").matches(&trick));
        assert!(url("other.example").matches(&shown("https://user:pw@other.example:8443/")));
        assert!(UrlPattern::parse("user@bank.example").is_err());
        assert!(UrlPattern::parse("https://user:pw@bank.example/").is_err());
    }

    #[test]
    fn ports_compare_with_scheme_defaults() {
        let any_port = url("bank.example");
        let tls = url("bank.example:443");
        let alt = url("https://bank.example:8443");
        assert!(any_port.matches(&shown("https://bank.example:8443/")));
        assert!(
            tls.matches(&shown("https://bank.example/")),
            "443 is https's default"
        );
        assert!(
            !tls.matches(&shown("http://bank.example/")),
            "80 is not 443"
        );
        assert!(alt.matches(&shown("https://bank.example:8443/a")));
        assert!(!alt.matches(&shown("https://bank.example/a")));
        assert!(
            !alt.matches(&shown("http://bank.example:8443/a")),
            "scheme differs"
        );
        // A bar without a scheme or port: the port is unknown, so it matches.
        assert!(alt.matches(&shown("bank.example/a")));
        // ...but a bar that shows a port is held to it.
        assert!(!alt.matches(&shown("bank.example:9000/a")));
        // The http placeholder default (80) is kept when written.
        assert!(url("bank.example:80").matches(&shown("http://bank.example/")));
        assert!(!url("bank.example:80").matches(&shown("https://bank.example/")));
        assert!(UrlPattern::parse("bank.example:99999").is_err());
        assert!(UrlPattern::parse("bank.example:").is_err());
    }

    #[test]
    fn idn_hosts_compare_in_ascii() {
        let unicode = url("bücher.example");
        let ascii = url("xn--bcher-kva.example");
        assert_eq!(unicode, ascii);
        assert!(unicode.matches(&shown("https://xn--bcher-kva.example/")));
        assert!(ascii.matches(&shown("https://BÜCHER.example/regal")));
        assert!(ascii.matches(&shown("bücher.example/regal")));
        assert!(!ascii.matches(&shown("https://bucher.example/")));
    }

    #[test]
    fn path_prefixes_match_at_segment_boundaries_case_and_escape_insensitively() {
        let p = url("mail.example/private");
        for yes in [
            "https://mail.example/private",
            "https://mail.example/private/",
            "https://mail.example/Private/inbox?x=1",
            "https://mail.example/%70rivate/inbox",
            "https://sub.mail.example/private#frag",
        ] {
            assert!(p.matches(&shown(yes)), "{yes}");
        }
        for no in [
            "https://mail.example/privateer",
            "https://mail.example/",
            "https://mail.example/public/private",
        ] {
            assert!(!p.matches(&shown(no)), "{no}");
        }
        assert!(url("mail.example/private/").matches(&shown("https://mail.example/private")));
        assert!(UrlPattern::parse("mail.example/x?q=1").is_err());
        assert!(UrlPattern::parse("mail.example/x#f").is_err());
        assert!(UrlPattern::parse("https://").is_err());
        assert!(UrlPattern::parse("   ").is_err());
    }

    #[test]
    fn ip_hosts_match_exactly() {
        let v4 = url("192.0.2.10");
        assert!(v4.matches(&shown("http://192.0.2.10:8080/")));
        assert!(!v4.matches(&shown("http://192.0.2.100/")));
        let v6 = url("[2001:db8::1]");
        assert!(v6.matches(&shown("https://[2001:db8::1]/a")));
        assert!(!v6.matches(&shown("https://[2001:db8::2]/a")));
    }

    #[test]
    fn non_urls_are_not_parsed() {
        assert!(ObservedUrl::parse("").is_none());
        assert!(ObservedUrl::parse("search words here").is_none());
        // A scheme with no host never matches a host pattern.
        assert!(!url("example").matches(&shown("about:blank")));
    }

    #[test]
    fn app_patterns_are_case_insensitive_globs() {
        let exact = AppPattern::parse("org.Example.Vault").unwrap();
        assert!(exact.matches("ORG.EXAMPLE.VAULT"));
        assert!(!exact.matches("org.example.vault2"));
        let glob = AppPattern::parse("org.example.*").unwrap();
        assert!(glob.matches("org.example.Notes"));
        assert!(!glob.matches("org.examples"));
        let mid = AppPattern::parse("*pass*xc").unwrap();
        assert!(mid.matches("KeePassXC"));
        assert!(!mid.matches("keepass"));
        assert!(!exact.matches(""));
        for bad in ["", "  ", "*", "**"] {
            assert!(AppPattern::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn private_windows_are_recognised_by_title_name_or_application() {
        let policy = ExclusionPolicy::always_on();
        for title in [
            "Inbox - Chromium (Incognito)",
            "New Tab - Brave (Private)",
            "Page — Mozilla Firefox Private Browsing",
            "Start - [InPrivate] - Microsoft Edge",
            "Start - Microsoft Edge InPrivate",
        ] {
            assert_eq!(
                policy.assess(&facts(&["app"], title, UrlFact::NotABrowser)),
                WindowVerdict::Excluded(ExclusionReason::PrivateWindow),
                "{title}"
            );
        }
        let mut by_name = facts(&["chromium"], "Inbox - Chromium", UrlFact::NotABrowser);
        by_name.accessible_name = Some("Inbox - Chromium (Incognito)".into());
        assert_eq!(
            policy.assess(&by_name),
            WindowVerdict::Excluded(ExclusionReason::PrivateWindow)
        );
        assert_eq!(
            policy.assess(&facts(&["TorBrowser"], "Welcome", UrlFact::NotABrowser)),
            WindowVerdict::Excluded(ExclusionReason::PrivateWindow)
        );
        // A page *about* incognito mode is not a private window.
        assert_eq!(
            policy.assess(&facts(
                &["chromium"],
                "Incognito mode explained - Chromium",
                UrlFact::NotABrowser
            )),
            WindowVerdict::Allowed
        );
    }

    #[test]
    fn a_missing_app_id_falls_back_to_the_name_and_no_identity_fails_closed() {
        let policy = ExclusionPolicy::new(false, &["org.example.Vault".into()], &[]).unwrap();
        // X11: no application id, the WM_CLASS name is the identity.
        assert_eq!(
            policy.assess(&facts(
                &["Org.example.vault"],
                "Vault",
                UrlFact::NotABrowser
            )),
            WindowVerdict::Excluded(ExclusionReason::DeniedApp)
        );
        assert_eq!(
            policy.assess(&facts(&["python3"], "Notes", UrlFact::NotABrowser)),
            WindowVerdict::Allowed
        );
        assert_eq!(
            policy.assess(&facts(&["", "  "], "Notes", UrlFact::NotABrowser)),
            WindowVerdict::Excluded(ExclusionReason::UnknownState),
            "no identity while a deny list is configured"
        );
        // Without a deny list an anonymous window is not in doubt.
        assert_eq!(
            ExclusionPolicy::always_on().assess(&facts(&[], "Notes", UrlFact::NotABrowser)),
            WindowVerdict::Allowed
        );
    }

    #[test]
    fn unknown_states_exclude() {
        let policy = ExclusionPolicy::new(false, &[], &["bank.example".into()]).unwrap();
        assert_eq!(
            policy.assess(&facts(&["chromium"], "Bank", UrlFact::Unknown)),
            WindowVerdict::Excluded(ExclusionReason::UnknownState)
        );
        assert_eq!(
            policy.assess(&facts(
                &["chromium"],
                "Bank",
                UrlFact::Shown("not a url".into())
            )),
            WindowVerdict::Excluded(ExclusionReason::UnknownState)
        );
        assert_eq!(
            policy.assess(&facts(
                &["chromium"],
                "Bank",
                UrlFact::Shown("https://bank.example/".into())
            )),
            WindowVerdict::Excluded(ExclusionReason::DeniedUrl)
        );
        assert_eq!(
            policy.assess(&facts(
                &["chromium"],
                "News",
                UrlFact::Shown("https://news.example/".into())
            )),
            WindowVerdict::Allowed
        );
        let mut protected = facts(&["app"], "Player", UrlFact::NotABrowser);
        protected.capture_protected = None;
        assert_eq!(
            policy.assess(&protected),
            WindowVerdict::Excluded(ExclusionReason::UnknownState)
        );
        protected.capture_protected = Some(true);
        assert_eq!(
            policy.assess(&protected),
            WindowVerdict::Excluded(ExclusionReason::CaptureProtected)
        );
        // Without URL patterns, an unreadable bar is not in doubt.
        assert_eq!(
            ExclusionPolicy::always_on().assess(&facts(&["chromium"], "Bank", UrlFact::Unknown)),
            WindowVerdict::Allowed
        );
    }

    #[test]
    fn paused_policy_excludes_everything() {
        let policy = ExclusionPolicy::new(true, &[], &[]).unwrap();
        assert!(policy.paused());
        assert_eq!(
            policy.assess(&facts(&["notes"], "Notes", UrlFact::NotABrowser)),
            WindowVerdict::Excluded(ExclusionReason::Paused)
        );
    }

    #[test]
    fn a_malformed_entry_refuses_the_policy() {
        assert!(ExclusionPolicy::new(false, &["*".into()], &[]).is_err());
        assert!(ExclusionPolicy::new(false, &[], &["a@b.example".into()]).is_err());
    }

    /// SAA-AREQ9 (SDS27): Agent Harbor's own GUI and TUI windows are excluded
    /// by default, identified by application identity, with no deny list
    /// configured. A non-Agent-Harbor window is still allowed, so the rule is
    /// not a blanket exclusion.
    #[test]
    fn agent_harbor_gui_and_tui_windows_are_excluded_by_default() {
        let policy = ExclusionPolicy::always_on();
        for identity in [
            "com.agentharbor.AgentHarbor",
            "agent-harbor-gui",
            "Agent Harbor",
            "ah",
        ] {
            assert_eq!(
                policy.assess(&facts(&[identity], "History", UrlFact::NotABrowser)),
                WindowVerdict::Excluded(ExclusionReason::AgentHarborWindow),
                "{identity}"
            );
        }
        // A window of a different application with a similar-looking name is
        // not swept up: matching is exact/glob, not substring.
        for other in ["ahoy", "graham", "bash"] {
            assert_eq!(
                policy.assess(&facts(&[other], "Notes", UrlFact::NotABrowser)),
                WindowVerdict::Allowed,
                "{other}"
            );
        }
    }

    /// SAA-AREQ9: the WebUI runs in a generic browser, so it is recognised by
    /// the daemon's origin in the tab's URL. A browser tab on another site is
    /// allowed; the WebUI tab is excluded as an Agent Harbor window, not merely
    /// as a denied URL.
    #[test]
    fn the_webui_tab_is_excluded_by_the_daemon_origin() {
        let policy = ExclusionPolicy::always_on()
            .with_agent_harbor_origins(&["localhost:8081".into()])
            .expect("origins parse");
        assert_eq!(
            policy.assess(&facts(
                &["firefox"],
                "Agent Harbor",
                UrlFact::Shown("http://localhost:8081/history".into())
            )),
            WindowVerdict::Excluded(ExclusionReason::AgentHarborWindow)
        );
        assert_eq!(
            policy.assess(&facts(
                &["firefox"],
                "Docs",
                UrlFact::Shown("https://news.example/".into())
            )),
            WindowVerdict::Allowed
        );
        // A browser tab whose bar cannot be read, with WebUI origins set,
        // fails closed rather than being archived.
        assert_eq!(
            policy.assess(&facts(&["firefox"], "Agent Harbor", UrlFact::Unknown)),
            WindowVerdict::Excluded(ExclusionReason::UnknownState)
        );
    }

    /// The archive-Agent-Harbor opt-in stops the default exclusion, so a user
    /// who chooses to archive Agent Harbor windows gets them (routing them at
    /// source sensitivity is separate, outstanding work).
    #[test]
    fn the_opt_in_stops_excluding_agent_harbor_windows() {
        let policy = ExclusionPolicy::always_on()
            .with_agent_harbor_origins(&["localhost:8081".into()])
            .expect("origins parse")
            .archiving_agent_harbor_windows();
        assert_eq!(
            policy.assess(&facts(
                &["com.agentharbor.AgentHarbor"],
                "History",
                UrlFact::NotABrowser
            )),
            WindowVerdict::Allowed
        );
        assert_eq!(
            policy.assess(&facts(
                &["firefox"],
                "Agent Harbor",
                UrlFact::Shown("http://localhost:8081/history".into())
            )),
            WindowVerdict::Allowed
        );
    }

    #[test]
    fn secure_fields_are_recognised_by_state_or_role() {
        let node = |role: &str, native: &str, states: &[&str]| Node {
            path: "/a".into(),
            role: role.into(),
            native_role: native.into(),
            name: None,
            value: None,
            text: None,
            description: None,
            bounds: None,
            states: states.iter().map(|s| s.to_string()).collect(),
            actions: Vec::new(),
            child_count: 0,
            children: Vec::new(),
        };
        assert!(is_secure_field(&node(
            "text-field",
            "password text",
            &["protected"]
        )));
        assert!(is_secure_field(&node("text-field", "text", &["protected"])));
        assert!(is_secure_field(&node(
            "text-field",
            "AXSecureTextField",
            &[]
        )));
        assert!(is_secure_field(&node("password text", "edit", &[])));
        assert!(!is_secure_field(&node("text-field", "text", &["focused"])));
    }

    #[test]
    fn a_pause_invalidates_tickets_taken_before_it_even_after_resuming() {
        let gate = PauseGate::new();
        let ticket = gate.ticket().expect("not paused");
        assert!(gate.still_valid(ticket));
        gate.pause();
        assert!(gate.is_paused() && gate.ticket().is_none());
        assert!(!gate.still_valid(ticket));
        gate.resume();
        assert!(!gate.is_paused());
        assert!(
            !gate.still_valid(ticket),
            "a pause in between invalidates it"
        );
        let fresh = gate.ticket().unwrap();
        assert!(gate.still_valid(fresh));
        let shared = gate.clone();
        shared.pause();
        assert!(!gate.still_valid(fresh));
    }
}
