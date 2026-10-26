// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authenticated endpoint sources (`[data-sources."endpoint:<name>"]`, SDS10;
//! `specs/Sensitive-Data-Sources.md` § "Authenticated endpoints" and
//! § "Authenticated endpoints as implemented (SDS10)").
//!
//! ```toml
//! [data-sources."endpoint:analytics-db"]
//! protocol = "postgres"                 # postgres | http | grpc | tls (mysql and redis: not yet)
//! upstream = "postgres://analytics_ro@db.internal.example:5432/analytics"
//! credential = "vault:analytics-readonly"   # a credential reference, never a value
//! agent-access = "granted"
//! read-only = true                      # default true
//! allowed-operations = ["SELECT *", "EXPLAIN *"]
//! allow-dynamic = true                  # default false
//! read-budget = { rows-per-hour = 50000, bytes-per-hour = "20MiB" }
//! ```
//!
//! **Two kinds of keys.** The *definition* of an endpoint (`protocol`,
//! `upstream`, `credential`, `upstream-tls`, `upstream-ca`, `auth-header`)
//! says where the broker connects and with which secret. Like a directory's
//! `path`, it is set only by a layer that may widen (the user's and the
//! organization's): a repository that could repoint an endpoint would choose
//! which service receives the user's credential. A narrow-only layer's
//! definition keys are ignored and reported. The *policy* keys (`read-only`,
//! `allowed-operations`, `allow-dynamic`, `read-budget.rows-per-hour`,
//! `read-budget.bytes-per-hour`, plus the `agent-access`, `allowed-providers`
//! and `allowed-accounts` every source has) are security-critical keys of
//! [`crate::policy_floor`], folded with [`crate::policy_floor::narrow_layer`]:
//! a narrow-only layer may turn `read-only` on, `allow-dynamic` off, drop an
//! allowed operation or lower a budget, never the reverse.
//!
//! **Fail-closed defaults.** `read-only` defaults to `true`, `allow-dynamic`
//! to `false` and `allowed-operations` to the empty list: an allowlist arms
//! an endpoint (as `[sudo] allowed-commands` arms the sudo broker), so an
//! endpoint without one admits nothing unless `allow-dynamic` lets a human
//! approve each operation.
//!
//! **Opaque protocols.** `tls` forwards an opaque stream and only presents a
//! client certificate. It cannot enforce `read-only`, operation allowlists or
//! budgets, so a configuration that sets any of those keys on a `tls`
//! endpoint is rejected rather than silently unenforced.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The longest endpoint name; the environment variable naming its URL is
/// derived from it.
pub const MAX_ENDPOINT_NAME_LEN: usize = 64;

/// Default rows an agent session may read from one endpoint per sliding hour.
pub const DEFAULT_ENDPOINT_ROWS_PER_HOUR: u64 = 10_000;

/// The prefix of the environment variable that carries an endpoint's
/// secret-free connection URL into the session.
pub const ENDPOINT_URL_ENV_PREFIX: &str = "AH_ENDPOINT_";
/// The suffix of that variable.
pub const ENDPOINT_URL_ENV_SUFFIX: &str = "_URL";

/// The longest accepted operation pattern.
pub const MAX_OPERATION_PATTERN_LEN: usize = 1024;

/// `protocol`: what the broker speaks to the session and the upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EndpointProtocol {
    /// PostgreSQL frontend/backend protocol v3.
    Postgres,
    /// MySQL (not supported yet: refused at configuration time).
    Mysql,
    /// Redis RESP (not supported yet: refused at configuration time).
    Redis,
    /// HTTP/1.1 or HTTP/2 requests.
    Http,
    /// gRPC over HTTP/2.
    Grpc,
    /// An opaque TCP stream wrapped in TLS with a client certificate.
    Tls,
}

impl EndpointProtocol {
    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Redis => "redis",
            Self::Http => "http",
            Self::Grpc => "grpc",
            Self::Tls => "tls",
        }
    }

    /// Whether the broker for this protocol exists.
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Mysql | Self::Redis)
    }

    /// Whether the broker sees individual operations (statements, calls),
    /// and so can enforce `read-only`, allowlists and budgets.
    pub const fn is_inspectable(self) -> bool {
        !matches!(self, Self::Tls)
    }
}

/// `upstream-tls`: whether the broker protects its upstream connection with
/// TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UpstreamTlsMode {
    /// TLS, with the server's certificate verified against the system roots
    /// and `upstream-ca` (the default for every upstream that is not on the
    /// loopback interface).
    Verify,
    /// Plaintext (the default for a loopback upstream). Refused for `tls`.
    Disable,
}

/// A reference to the credential the broker presents upstream. Only the
/// vault is accepted: `vault:<name>` names the vault service credential of
/// that name (`ah credentials add --service … --credential <name>`), so the
/// secret is encrypted at rest and never written into configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialReference {
    /// The vault service credential's name.
    pub name: String,
}

impl CredentialReference {
    /// Parse `vault:<name>`.
    ///
    /// # Errors
    ///
    /// Any other scheme, or a name outside `[A-Za-z0-9][A-Za-z0-9._-]*` of at
    /// most 128 characters. The error never repeats the value: a user who
    /// pasted a secret where a reference belongs must not find it in a log.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some(name) = raw.strip_prefix("vault:") else {
            return Err(
                "a credential must be a reference of the form `vault:<name>` (a vault service \
                 credential), never a value"
                    .to_string(),
            );
        };
        let valid = !name.is_empty()
            && name.len() <= 128
            && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            return Err(
                "the vault credential name must be letters, digits, `.`, `_` and `-`".to_string(),
            );
        }
        Ok(Self {
            name: name.to_string(),
        })
    }

    /// The canonical spelling (`vault:<name>`).
    pub fn as_string(&self) -> String {
        format!("vault:{}", self.name)
    }
}

/// Where the broker connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointUpstream {
    /// A PostgreSQL server.
    Postgres {
        host: String,
        port: u16,
        /// The role the broker authenticates as.
        user: String,
        /// The database it connects to (the user's name when the URL names
        /// none, as PostgreSQL does).
        database: String,
    },
    /// An HTTP or gRPC service, at this base URL (`https://api.example.test`
    /// or `http://127.0.0.1:8080/base`), without credentials, query or
    /// fragment.
    Http {
        /// `http` or `https`.
        scheme: String,
        host: String,
        port: u16,
        /// The base path, without a trailing `/` (empty for the root).
        base_path: String,
    },
    /// A TLS server (`host:port`).
    Tls { host: String, port: u16 },
}

impl EndpointUpstream {
    /// The upstream's host.
    pub fn host(&self) -> &str {
        match self {
            Self::Postgres { host, .. } | Self::Http { host, .. } | Self::Tls { host, .. } => host,
        }
    }

    /// The upstream's port.
    pub fn port(&self) -> u16 {
        match self {
            Self::Postgres { port, .. } | Self::Http { port, .. } | Self::Tls { port, .. } => *port,
        }
    }

    /// Whether the upstream is on the loopback interface (`localhost`,
    /// `127.0.0.0/8`, `::1`).
    pub fn is_loopback(&self) -> bool {
        is_loopback_host(self.host())
    }
}

/// Whether `host` names the loopback interface.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// The effective row and byte budget of one endpoint, per agent session and
/// sliding hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointBudget {
    pub rows_per_hour: u64,
    pub bytes_per_hour: u64,
}

/// A resolved endpoint source, defined by a layer that may widen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSource {
    /// `endpoint:<name>`.
    pub source: String,
    /// `<name>`.
    pub name: String,
    pub protocol: EndpointProtocol,
    pub upstream: EndpointUpstream,
    pub credential: CredentialReference,
    /// Whether the upstream connection uses TLS.
    pub upstream_tls: UpstreamTlsMode,
    /// An extra trust anchor (PEM) for the upstream's certificate.
    pub upstream_ca: Option<PathBuf>,
    /// For `http` and `grpc`: the header that carries the credential
    /// (`authorization`, the default, sends `Bearer <secret>`; any other
    /// header carries the secret as is). Lowercase.
    pub auth_header: String,
    /// Whether the broker refuses every operation that may write.
    pub read_only: bool,
    /// The operations admitted without approval.
    pub allowed_operations: Vec<OperationPattern>,
    /// Whether an operation outside the allowlist may be approved by a
    /// human, one at a time.
    pub allow_dynamic: bool,
    pub budget: EndpointBudget,
    /// The agent-facing policy (`agent-access`, the LLM governance).
    pub agent: super::SourceAgentPolicy,
}

impl EndpointSource {
    /// The environment variable that carries this endpoint's URL.
    pub fn url_env(&self) -> String {
        endpoint_url_env(&self.name)
    }
}

/// `AH_ENDPOINT_<NAME>_URL`, with the name upper-cased and every character
/// other than a letter or digit replaced by `_`.
pub fn endpoint_url_env(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{ENDPOINT_URL_ENV_PREFIX}{stem}{ENDPOINT_URL_ENV_SUFFIX}")
}

/// Whether `key` names an endpoint URL variable (`AH_ENDPOINT_<NAME>_URL`),
/// which only the daemon's own brokers set.
pub fn is_endpoint_url_env(key: &str) -> bool {
    key.len() > ENDPOINT_URL_ENV_PREFIX.len() + ENDPOINT_URL_ENV_SUFFIX.len()
        && key.starts_with(ENDPOINT_URL_ENV_PREFIX)
        && key.ends_with(ENDPOINT_URL_ENV_SUFFIX)
}

/// Whether `name` is a valid endpoint name (`[a-z0-9][a-z0-9._-]*`, at most
/// [`MAX_ENDPOINT_NAME_LEN`]).
pub fn valid_endpoint_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ENDPOINT_NAME_LEN
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// One `allowed-operations` entry: a glob over an operation's canonical text,
/// where `*` matches any run of characters (including none) and `?` exactly
/// one; every other character matches itself. There are no character
/// classes, so `[`, `]` and `\` are literal and a pattern means what it
/// shows.
///
/// What an operation's canonical text is depends on the protocol: a SQL
/// statement with its comments removed and its whitespace collapsed
/// (`SELECT id FROM t WHERE x = 1`), compared without regard to ASCII case;
/// an HTTP request's `METHOD /path` (`GET /v1/items/7`), or a gRPC call's
/// `/package.Service/Method`, compared exactly.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OperationPattern {
    pattern: String,
}

impl OperationPattern {
    /// Parse an entry.
    ///
    /// # Errors
    ///
    /// An empty or overlong pattern, or one with a control character.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let pattern = raw.trim();
        if pattern.is_empty() || pattern.len() > MAX_OPERATION_PATTERN_LEN {
            return Err(format!(
                "an allowed operation is 1 to {MAX_OPERATION_PATTERN_LEN} characters long"
            ));
        }
        if pattern.chars().any(char::is_control) {
            return Err("an allowed operation contains a control character".to_string());
        }
        Ok(Self {
            pattern: pattern.to_string(),
        })
    }

    /// The pattern as configured.
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Whether `operation` matches, with ASCII case ignored when
    /// `ignore_ascii_case`.
    pub fn matches(&self, operation: &str, ignore_ascii_case: bool) -> bool {
        glob_matches(
            self.pattern.as_bytes(),
            operation.as_bytes(),
            ignore_ascii_case,
        )
    }
}

/// Iterative wildcard matching with single-star backtracking: linear in
/// practice and never exponential, whatever the pattern.
fn glob_matches(pattern: &[u8], text: &[u8], ignore_ascii_case: bool) -> bool {
    let eq = |a: u8, b: u8| {
        if ignore_ascii_case {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    };
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while t < text.len() {
        if p < pattern.len()
            && (pattern[p] == b'?' || (pattern[p] != b'*' && eq(pattern[p], text[t])))
        {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_text = t;
            p += 1;
        } else if let Some(star_at) = star {
            p = star_at + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// The parts of an `upstream` that the broker needs, parsed without the
/// credential: a URL that carries a password is refused, and the error never
/// repeats the URL.
pub(super) fn parse_upstream(
    protocol: EndpointProtocol,
    raw: &str,
) -> Result<EndpointUpstream, String> {
    let raw = raw.trim();
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the upstream contains whitespace or a control character".to_string());
    }
    match protocol {
        EndpointProtocol::Postgres => {
            let rest = raw
                .strip_prefix("postgres://")
                .or_else(|| raw.strip_prefix("postgresql://"))
                .ok_or_else(|| {
                    "a postgres upstream is a URL `postgres://<user>@<host>[:<port>][/<database>]`"
                        .to_string()
                })?;
            if rest.contains('?') || rest.contains('#') {
                return Err(
                    "a postgres upstream takes no query or fragment (the broker chooses its own \
                     connection parameters)"
                        .to_string(),
                );
            }
            let (authority, path) = match rest.split_once('/') {
                Some((authority, path)) => (authority, path),
                None => (rest, ""),
            };
            let Some((userinfo, hostport)) = authority.rsplit_once('@') else {
                return Err(
                    "a postgres upstream must name the role: `postgres://<user>@<host>`"
                        .to_string(),
                );
            };
            if userinfo.contains(':') {
                return Err(
                    "the postgres upstream carries a password; the password belongs in the \
                     vault credential the `credential` key names, never in the URL"
                        .to_string(),
                );
            }
            let user = percent_decode(userinfo)?;
            if user.is_empty() {
                return Err("a postgres upstream must name the role".to_string());
            }
            let (host, port) = split_host_port(hostport, 5432)?;
            let database = if path.is_empty() {
                user.clone()
            } else {
                percent_decode(path)?
            };
            if database.contains('/') || database.is_empty() {
                return Err("the postgres upstream's database name is invalid".to_string());
            }
            Ok(EndpointUpstream::Postgres {
                host,
                port,
                user,
                database,
            })
        }
        EndpointProtocol::Http | EndpointProtocol::Grpc => {
            let (scheme, rest, default_port) = if let Some(rest) = raw.strip_prefix("https://") {
                ("https", rest, 443)
            } else if let Some(rest) = raw.strip_prefix("http://") {
                ("http", rest, 80)
            } else {
                return Err(format!(
                    "a {} upstream is an `http://` or `https://` base URL",
                    protocol.as_str()
                ));
            };
            if rest.contains('?') || rest.contains('#') {
                return Err("the upstream base URL takes no query or fragment".to_string());
            }
            let (authority, path) = match rest.find('/') {
                Some(index) => (&rest[..index], &rest[index..]),
                None => (rest, ""),
            };
            if authority.contains('@') {
                return Err(
                    "the upstream URL carries credentials; they belong in the vault credential \
                     the `credential` key names"
                        .to_string(),
                );
            }
            let (host, port) = split_host_port(authority, default_port)?;
            if path.split('/').any(|segment| segment == ".." || segment == ".") {
                return Err("the upstream base path contains `.` or `..`".to_string());
            }
            Ok(EndpointUpstream::Http {
                scheme: scheme.to_string(),
                host,
                port,
                base_path: path.trim_end_matches('/').to_string(),
            })
        }
        EndpointProtocol::Tls => {
            let hostport = raw.strip_prefix("tls://").unwrap_or(raw);
            if hostport.contains('/') || hostport.contains('@') {
                return Err("a tls upstream is `<host>:<port>`".to_string());
            }
            let (host, port) = split_host_port(hostport, 0)?;
            if port == 0 {
                return Err("a tls upstream must name its port".to_string());
            }
            Ok(EndpointUpstream::Tls { host, port })
        }
        EndpointProtocol::Mysql | EndpointProtocol::Redis => Err(format!(
            "the {} broker is not supported yet",
            protocol.as_str()
        )),
    }
}

/// `host[:port]` or `[v6]:port`.
fn split_host_port(raw: &str, default_port: u16) -> Result<(String, u16), String> {
    let (host, port, bracketed) = if let Some(rest) = raw.strip_prefix('[') {
        let (host, after) =
            rest.split_once(']').ok_or_else(|| "an IPv6 host is missing `]`".to_string())?;
        let port = match after.strip_prefix(':') {
            Some(port) => Some(port),
            None if after.is_empty() => None,
            None => return Err("invalid text after an IPv6 host".to_string()),
        };
        (host.to_string(), port, true)
    } else {
        match raw.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), Some(port), false),
            None => (raw.to_string(), None, false),
        }
    };
    let valid_host = if bracketed {
        host.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        !host.is_empty()
            && host.len() <= 253
            && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    if !valid_host {
        return Err("the upstream's host is invalid".to_string());
    }
    let port = match port {
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| "the upstream's port is invalid".to_string())?,
        None => default_port,
    };
    Ok((host.to_ascii_lowercase(), port))
}

/// Decode `%XX` escapes (user and database names may need them).
fn percent_decode(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| "invalid `%` escape in the upstream".to_string())?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| "the upstream is not UTF-8".to_string())?;
    if decoded.chars().any(|c| c.is_control()) {
        return Err("the upstream contains a control character".to_string());
    }
    Ok(decoded)
}

/// Validate an `auth-header` name: an HTTP token that is not a header the
/// broker itself manages.
pub(super) fn parse_auth_header(raw: &str) -> Result<String, String> {
    let name = raw.trim().to_ascii_lowercase();
    let token = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !token {
        return Err("auth-header must be an HTTP header name".to_string());
    }
    if matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "proxy-authorization"
            | "cookie"
            | "content-type"
    ) {
        return Err(format!("auth-header cannot be {name:?}"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_globs_match_literally_except_star_and_question_mark() {
        let select = OperationPattern::parse("SELECT *").unwrap();
        assert!(select.matches("SELECT id FROM t", true));
        assert!(select.matches("select 1", true));
        assert!(!select.matches("select 1", false));
        assert!(!select.matches("UPDATE t SET x = 1", true));
        assert!(!select.matches(" SELECT 1", true), "anchored at the start");
        let exact = OperationPattern::parse("GET /v1/items/?").unwrap();
        assert!(exact.matches("GET /v1/items/7", false));
        assert!(!exact.matches("GET /v1/items/77", false));
        let literal = OperationPattern::parse("GET /a[b]").unwrap();
        assert!(literal.matches("GET /a[b]", false));
        assert!(!literal.matches("GET /ab", false));
        let middle = OperationPattern::parse("GET /v1/*/details").unwrap();
        assert!(middle.matches("GET /v1/a/b/details", false));
        assert!(!middle.matches("GET /v1/a/b/details/x", false));
        // A pathological pattern finishes quickly.
        let many = OperationPattern::parse(&"*a".repeat(40)).unwrap();
        assert!(!many.matches(&"a".repeat(39), false));
        assert!(OperationPattern::parse("").is_err());
        assert!(OperationPattern::parse("SELECT\n*").is_err());
    }

    #[test]
    fn upstreams_parse_without_credentials() {
        assert_eq!(
            parse_upstream(
                EndpointProtocol::Postgres,
                "postgres://analytics_ro@db.internal.example:6432/analytics"
            )
            .unwrap(),
            EndpointUpstream::Postgres {
                host: "db.internal.example".into(),
                port: 6432,
                user: "analytics_ro".into(),
                database: "analytics".into()
            }
        );
        assert_eq!(
            parse_upstream(EndpointProtocol::Postgres, "postgresql://ro@127.0.0.1").unwrap(),
            EndpointUpstream::Postgres {
                host: "127.0.0.1".into(),
                port: 5432,
                user: "ro".into(),
                database: "ro".into()
            }
        );
        let leaked = "postgres://ro:hunter2-fixture@db.example.test/x";
        let error = parse_upstream(EndpointProtocol::Postgres, leaked).unwrap_err();
        assert!(!error.contains("hunter2-fixture"), "{error}");
        for bad in [
            "db.example.test:5432",
            "postgres://db.example.test",
            "postgres://ro@db.example.test/x?sslmode=disable",
            "postgres://ro@db.example.test:0/x",
            "postgres://ro@db example/x",
        ] {
            assert!(
                parse_upstream(EndpointProtocol::Postgres, bad).is_err(),
                "{bad}"
            );
        }
        assert_eq!(
            parse_upstream(EndpointProtocol::Http, "https://api.example.test/base/").unwrap(),
            EndpointUpstream::Http {
                scheme: "https".into(),
                host: "api.example.test".into(),
                port: 443,
                base_path: "/base".into()
            }
        );
        for bad in [
            "ftp://api.example.test",
            "https://user:pw@api.example.test",
            "https://api.example.test/?q=1",
            "https://api.example.test/../x",
        ] {
            assert!(
                parse_upstream(EndpointProtocol::Http, bad).is_err(),
                "{bad}"
            );
        }
        assert_eq!(
            parse_upstream(EndpointProtocol::Tls, "mq.example.test:5671").unwrap(),
            EndpointUpstream::Tls {
                host: "mq.example.test".into(),
                port: 5671
            }
        );
        assert!(parse_upstream(EndpointProtocol::Tls, "mq.example.test").is_err());
        assert!(parse_upstream(EndpointProtocol::Mysql, "mysql://x@y").is_err());
    }

    #[test]
    fn credential_references_name_the_vault_and_never_echo_values() {
        assert_eq!(
            CredentialReference::parse("vault:analytics-readonly").unwrap().name,
            "analytics-readonly"
        );
        for bad in [
            "hunter2-fixture",
            "env:PGPASSWORD",
            "vault:",
            "vault:a b",
            "vault:-x",
        ] {
            let error = CredentialReference::parse(bad).unwrap_err();
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn url_variables_are_derived_from_the_name() {
        assert_eq!(
            endpoint_url_env("analytics-db"),
            "AH_ENDPOINT_ANALYTICS_DB_URL"
        );
        assert_eq!(endpoint_url_env("a.b_c"), "AH_ENDPOINT_A_B_C_URL");
        assert!(valid_endpoint_name("analytics-db"));
        assert!(!valid_endpoint_name("Analytics"));
        assert!(!valid_endpoint_name(""));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("db.example.test"));
    }

    #[test]
    fn auth_headers_are_tokens_the_broker_does_not_manage() {
        assert_eq!(parse_auth_header("X-Api-Key").unwrap(), "x-api-key");
        for bad in ["Host", "cookie", "x api", "", "proxy-authorization"] {
            assert!(parse_auth_header(bad).is_err(), "{bad}");
        }
    }
}
