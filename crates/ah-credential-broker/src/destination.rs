// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker's destination allowlist: **which** requests it will carry, and the
//! typed refusal for every other request.
//!
//! TPWI M18 deliverable 4: *"The broker API is **not a general proxy**: only
//! normalized provider requests to allowlisted provider hosts and paths, auth
//! injected **after** destination validation, rejecting arbitrary `CONNECT`,
//! arbitrary URLs, and any redirect that would re-target an authenticated
//! request."*
//!
//! # The allowlist is a closed domain, so it gets the compiler
//!
//! Per the census standard: an address space or an enum is closed, and a closed
//! domain gets an exhaustive sweep *and* a compiler refusal. [`provider_endpoints!`]
//! emits the enum, [`ProviderEndpoint::ALL`], and four exhaustive `match`es from
//! **one** declaration, so an entry added without a host, without a path rule,
//! without an auth scheme or without a list position does not compile. That is the
//! M0 label-registry defect made unrepresentable rather than tested for.
//!
//! # Why path prefixes and not a regex
//!
//! A prefix is decidable, and the degradation the census's axis 2 probes —
//! equality loosened to `starts_with` — is *already* the semantics here, which
//! means it needs the opposite protection: the prefix must be checked at a
//! **segment boundary**, or `/v1/messagesX` and `/v1/messages/../../admin` both
//! pass. [`path_is_allowlisted`] states that and its fixtures include the
//! extension, prefix, empty and case shapes the standard makes mandatory for any
//! identity comparison.

use std::fmt;

/// Declare the closed provider endpoint set together with its host, its accepted
/// path prefixes, and the auth scheme the broker injects for it.
///
/// One declaration, four exhaustive `match`es and one `ALL`, for the reason the
/// sibling macro in `ah_config_types::policy_floor` exists: a second list is a
/// second source of truth, and only one of them is ever enforced.
macro_rules! provider_endpoints {
    (
        $(
            $(#[$meta:meta])*
            $variant:ident => $id:literal, $host:literal, [$($prefix:literal),+ $(,)?], $scheme:expr;
        )+
    ) => {
        /// One allowlisted provider endpoint.
        ///
        /// Declared by `provider_endpoints!`; adding a variant without a host, a
        /// path rule or an auth scheme does not compile.
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
        pub enum ProviderEndpoint {
            $( $(#[$meta])* $variant, )+
        }

        impl ProviderEndpoint {
            /// Every allowlisted endpoint, in declaration order. Emitted from the
            /// same declaration as the variants, so it cannot omit one.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];

            /// The stable identifier used in refusals and audit records.
            pub const fn id(self) -> &'static str {
                match self { $( Self::$variant => $id, )+ }
            }

            /// The one accepted host, compared **exactly** after normalization.
            pub const fn host(self) -> &'static str {
                match self { $( Self::$variant => $host, )+ }
            }

            /// The accepted path prefixes, each matched at a segment boundary.
            pub const fn path_prefixes(self) -> &'static [&'static str] {
                match self { $( Self::$variant => &[$($prefix),+], )+ }
            }

            /// How the broker presents the credential for this endpoint.
            pub const fn auth_scheme(self) -> AuthScheme {
                match self { $( Self::$variant => $scheme, )+ }
            }

            /// Resolve a normalized host to its endpoint, if it is allowlisted.
            pub fn from_host(host: &str) -> Option<Self> {
                match host {
                    $( $host => Some(Self::$variant), )+
                    _ => None,
                }
            }

            /// Every declared path is addressable with **no query string** —
            /// checked by the compiler, per declared prefix (M26 unit 7, closing
            /// M20 residual 3).
            ///
            /// The relay refuses a query string
            /// ([`RelayRefusal::QueryStringNotPermitted`](crate::relay::RelayRefusal::QueryStringNotPermitted)),
            /// so a provider route that needs one cannot be served by this build.
            /// That was a true limitation nothing checked: it held because every
            /// prefix below happens to be query-free, and the next provider added
            /// here would have discovered it at a customer's first request. M20
            /// residual 3 offered two resolutions — build a query grammar, or state
            /// the constraint so a later provider is checked against it. The
            /// constraint was chosen, and *stating* it is this constant: adding
            /// `"/v1beta/models?key="` to a declaration does not compile.
            ///
            /// It is a `const` rather than a test because a test can be deleted and
            /// because the declaration is where the decision is made. The
            /// addressability half — that each prefix really is accepted by
            /// `validate_destination` with no query — is not expressible at compile
            /// time and is swept by
            /// `t_a_brokered_provider_route_with_a_query_parameter`.
            const PATH_PREFIXES_ARE_QUERY_FREE: () = {
                $( $( assert!(path_prefix_carries_no_query($prefix)); )+ )+
            };

            /// Force [`Self::PATH_PREFIXES_ARE_QUERY_FREE`] to be evaluated.
            ///
            /// An unused associated `const` is not guaranteed to be const-evaluated,
            /// which would make the assertion above exactly the decorative check
            /// this unit exists to remove. Reading it from a shipped `const fn` the
            /// crate's own tests call is what makes the compiler the enforcement
            /// point.
            pub const fn assert_path_prefixes_are_query_free() {
                Self::PATH_PREFIXES_ARE_QUERY_FREE
            }
        }
    };
}

/// Whether a declared path prefix is addressable without a query string.
///
/// `const` so the answer is the compiler's. A prefix containing `?` would mean
/// the broker's allowlist decision is made about a string whose query half
/// nothing validates; a prefix containing `#` would mean a fragment, which never
/// crosses the wire at all and so can only be a declaration mistake.
///
/// Deliberately **not** a re-implementation of [`path_is_normalized`]: that
/// function judges a caller's path and a second copy of it here would be a second
/// source of truth. This answers one question — is there a query in the
/// declaration — and `t_a_brokered_provider_route_with_a_query_parameter` drives
/// every declared prefix through the real `validate_destination` for the rest.
const fn path_prefix_carries_no_query(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'?' || bytes[index] == b'#' {
            return false;
        }
        index += 1;
    }
    true
}

/// How a provider expects the credential to be presented.
///
/// A closed set rather than a format string: a format string is one `{}` away
/// from putting the secret in a URL, and a URL reaches access logs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthScheme {
    /// `Authorization: Bearer <secret>`.
    BearerAuthorization,
    /// `x-api-key: <secret>` — Anthropic's messages API.
    XApiKeyHeader,
}

impl AuthScheme {
    /// Every scheme.
    pub const ALL: &'static [Self] = &[Self::BearerAuthorization, Self::XApiKeyHeader];

    /// The header name the secret is carried in.
    ///
    /// Exhaustive: a scheme that does not name a header does not compile, and
    /// there is deliberately no arm that returns a query-parameter name — a
    /// secret in a query string is a secret in every access log between here and
    /// the provider.
    pub const fn header_name(self) -> &'static str {
        match self {
            Self::BearerAuthorization => "authorization",
            Self::XApiKeyHeader => "x-api-key",
        }
    }

    /// The header value prefix, if the scheme has one.
    pub const fn value_prefix(self) -> &'static str {
        match self {
            Self::BearerAuthorization => "Bearer ",
            Self::XApiKeyHeader => "",
        }
    }
}

provider_endpoints! {
    /// Anthropic's messages API. `x-api-key`, not `Authorization`.
    Anthropic => "anthropic", "api.anthropic.com",
        ["/v1/messages", "/v1/models", "/v1/complete"], AuthScheme::XApiKeyHeader;
    /// OpenAI's chat/responses APIs.
    OpenAi => "openai", "api.openai.com",
        ["/v1/chat/completions", "/v1/responses", "/v1/models"], AuthScheme::BearerAuthorization;
    /// Google's Generative Language API.
    GoogleGenerativeLanguage => "google-generativelanguage", "generativelanguage.googleapis.com",
        ["/v1beta/models", "/v1/models"], AuthScheme::BearerAuthorization;
    /// xAI's API.
    XAi => "xai", "api.x.ai",
        ["/v1/chat/completions", "/v1/messages", "/v1/models"], AuthScheme::BearerAuthorization;
}

/// Why the broker refused to carry a request.
///
/// A closed set with stable ids, because an operator greps a refusal and a test
/// asserts one. Every arm is reachable from a fixture — the sweep in
/// `tests/t_broker_api_refuses_arbitrary_destinations.rs` drives
/// [`Self::ALL`] through an exhaustive `match`, so a variant added without a
/// fixture does not compile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DestinationRefusal {
    /// A tunnelling verb. The broker is not a proxy; it has no CONNECT.
    TunnellingMethodRefused {
        /// The method that was asked for.
        method: String,
    },
    /// Not `https`. A `http://` provider request would put the injected
    /// credential on the wire in the clear.
    SchemeNotHttps {
        /// The scheme that was asked for.
        scheme: String,
    },
    /// The request carried userinfo (`https://user:pass@host/…`), which some URL
    /// consumers read as the authority and others do not.
    UrlCarriesUserinfo,
    /// The host is not on the allowlist.
    HostNotAllowlisted {
        /// The normalized host.
        host: String,
    },
    /// The host is allowlisted but the path is not one of its prefixes.
    PathNotAllowlisted {
        /// The allowlisted endpoint.
        endpoint: &'static str,
        /// The path that was asked for.
        path: String,
    },
    /// The path was not normalized: it carried a `..` segment, a `//` empty
    /// segment, or percent-encoding of `/`. Normalizing here rather than refusing
    /// would be a second URL parser, and two parsers is how a bypass is built.
    PathNotNormalized {
        /// The path that was asked for.
        path: String,
    },
    /// A caller-supplied header would collide with the one the broker injects, so
    /// the agent could pin the credential header to a value of its own.
    CallerSuppliedAuthHeader {
        /// The header the caller tried to set.
        header: String,
    },
    /// A redirect would move an authenticated request to a different endpoint.
    RedirectRetargetsAuthenticatedRequest {
        /// Where the request was authenticated for.
        from: &'static str,
        /// Where the redirect points.
        to: String,
    },
    /// The redirect chain was longer than the broker follows.
    RedirectChainTooLong {
        /// How many hops were seen.
        hops: usize,
    },
    /// A non-default port. The allowlist is host+path; a port is a third
    /// dimension nobody declared, so it is refused rather than defaulted.
    NonDefaultPort {
        /// The port that was asked for.
        port: u16,
    },
    /// The path is longer than [`MAX_PATH_LEN`].
    ///
    /// Census **axis 4**: the first three axes interrogate predicates and none of
    /// them asks what hostile input does to the *process*. Every path check here is
    /// linear, but [`path_is_normalized`] allocates a lowercased copy, and the
    /// request arrives from the agent — which is the untrusted side of this
    /// boundary. A cap is cheaper than an argument about which scan is linear.
    PathTooLong {
        /// How long it was.
        length: usize,
    },
    /// The host is longer than [`MAX_HOST_LEN`].
    ///
    /// Census **axis 4**, and this one was found by running the axis rather than by
    /// reading the code: [`normalize_host`] allocates a lowercased **copy** of the host,
    /// and the host arrives from the agent. Without a cap, a 100 MB host string is a 100 MB
    /// allocation performed *inside the check that exists to refuse that host* — and it
    /// happens before the allowlist comparison, so the refusal cannot prevent it. The cap
    /// is the whole fix, and its position (before `normalize_host`, not after) is the
    /// point.
    ///
    /// The bound is RFC 1035's 255-octet limit on a domain name, which is a fact about
    /// DNS rather than a number somebody picked.
    HostTooLong {
        /// How long it was.
        length: usize,
    },
    /// More headers than [`MAX_HEADERS`].
    ///
    /// Same axis: the reserved-name scan is O(headers × schemes), and while
    /// `schemes` is 2 today, "it is small" is a property of the current table
    /// rather than of the check.
    TooManyHeaders {
        /// How many there were.
        count: usize,
    },
}

impl DestinationRefusal {
    /// The stable, greppable identifier.
    ///
    /// Exhaustive `match`: a refusal without an id does not compile.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::TunnellingMethodRefused { .. } => "broker_tunnelling_method_refused",
            Self::SchemeNotHttps { .. } => "broker_scheme_not_https",
            Self::UrlCarriesUserinfo => "broker_url_carries_userinfo",
            Self::HostNotAllowlisted { .. } => "broker_host_not_allowlisted",
            Self::PathNotAllowlisted { .. } => "broker_path_not_allowlisted",
            Self::PathNotNormalized { .. } => "broker_path_not_normalized",
            Self::CallerSuppliedAuthHeader { .. } => "broker_caller_supplied_auth_header",
            Self::RedirectRetargetsAuthenticatedRequest { .. } => {
                "broker_redirect_retargets_authenticated_request"
            }
            Self::RedirectChainTooLong { .. } => "broker_redirect_chain_too_long",
            Self::NonDefaultPort { .. } => "broker_non_default_port",
            Self::HostTooLong { .. } => "broker_host_too_long",
            Self::PathTooLong { .. } => "broker_path_too_long",
            Self::TooManyHeaders { .. } => "broker_too_many_headers",
        }
    }

    /// Every refusal shape, with a placeholder payload, so a sweep can drive the
    /// closed set. The payloads are never inspected: the sweep asserts over
    /// [`Self::id`] and over an exhaustive `match` on the discriminant.
    pub fn all_shapes() -> Vec<Self> {
        vec![
            Self::TunnellingMethodRefused {
                method: String::new(),
            },
            Self::SchemeNotHttps {
                scheme: String::new(),
            },
            Self::UrlCarriesUserinfo,
            Self::HostNotAllowlisted {
                host: String::new(),
            },
            Self::PathNotAllowlisted {
                endpoint: "",
                path: String::new(),
            },
            Self::PathNotNormalized {
                path: String::new(),
            },
            Self::CallerSuppliedAuthHeader {
                header: String::new(),
            },
            Self::RedirectRetargetsAuthenticatedRequest {
                from: "",
                to: String::new(),
            },
            Self::RedirectChainTooLong { hops: 0 },
            Self::NonDefaultPort { port: 0 },
            Self::HostTooLong { length: 0 },
            Self::PathTooLong { length: 0 },
            Self::TooManyHeaders { count: 0 },
        ]
    }
}

impl fmt::Display for DestinationRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::TunnellingMethodRefused { method } => {
                write!(f, "{id}: the broker is not a proxy and has no {method}")
            }
            Self::SchemeNotHttps { scheme } => {
                write!(f, "{id}: refusing a {scheme:?} destination")
            }
            Self::UrlCarriesUserinfo => write!(f, "{id}: the URL carries userinfo"),
            Self::HostNotAllowlisted { host } => {
                write!(f, "{id}: {host:?} is not an allowlisted provider host")
            }
            Self::PathNotAllowlisted { endpoint, path } => {
                write!(
                    f,
                    "{id}: {path:?} is not an allowlisted path for {endpoint}"
                )
            }
            Self::PathNotNormalized { path } => write!(f, "{id}: {path:?} is not normalized"),
            Self::CallerSuppliedAuthHeader { header } => {
                write!(f, "{id}: the caller may not set {header:?}")
            }
            Self::RedirectRetargetsAuthenticatedRequest { from, to } => write!(
                f,
                "{id}: a request authenticated for {from} may not be redirected to {to:?}"
            ),
            Self::RedirectChainTooLong { hops } => {
                write!(f, "{id}: refusing a redirect chain of {hops} hops")
            }
            Self::NonDefaultPort { port } => write!(f, "{id}: refusing port {port}"),
            Self::HostTooLong { length } => write!(
                f,
                "{id}: refusing a {length}-byte host (the cap is {MAX_HOST_LEN})"
            ),
            Self::PathTooLong { length } => write!(
                f,
                "{id}: refusing a {length}-byte path (the cap is {MAX_PATH_LEN})"
            ),
            Self::TooManyHeaders { count } => write!(
                f,
                "{id}: refusing {count} headers (the cap is {MAX_HEADERS})"
            ),
        }
    }
}

impl std::error::Error for DestinationRefusal {}

/// The only HTTP methods the broker carries. A closed set, so `CONNECT` is not
/// "refused" — it is absent.
///
/// The refusal arm still exists because the *wire* carries a method string, and
/// the broker must name what it rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokeredMethod {
    /// A read.
    Get,
    /// An inference call.
    Post,
}

impl BrokeredMethod {
    /// Every carried method.
    pub const ALL: &'static [Self] = &[Self::Get, Self::Post];

    /// The wire spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }

    /// Parse a wire method. `None` for everything else, including `CONNECT`,
    /// `TRACE` and any lowercase spelling — the wire form is uppercase
    /// (RFC 9110 §9.1: the method token is case-sensitive), so accepting
    /// `connect` would be a second spelling of a verb this type exists not to
    /// have.
    pub fn from_wire(method: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|carried| carried.id() == method)
    }
}

/// A request as it arrives at the broker, before anything has been validated.
///
/// There is deliberately **no** credential or authorization field: the type a
/// caller can build cannot carry auth, so "the agent supplies its own bearer
/// token and the broker forwards it" is not expressible.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokeredRequest {
    /// The wire method, unparsed, so a tunnelling verb can be named in the refusal.
    pub method: String,
    /// The scheme (`https`).
    pub scheme: String,
    /// The host, as supplied.
    pub host: String,
    /// The port, when the caller named one.
    pub port: Option<u16>,
    /// Whether the URL carried `user:pass@`.
    pub userinfo: bool,
    /// The absolute path.
    pub path: String,
    /// Caller-supplied headers, lowercased names.
    pub headers: Vec<(String, String)>,
}

impl BrokeredRequest {
    /// A well-formed POST to an endpoint's first allowlisted path — the shape every
    /// negative fixture is a one-variable mutation of.
    pub fn to(endpoint: ProviderEndpoint) -> Self {
        Self {
            method: BrokeredMethod::Post.id().to_string(),
            scheme: "https".to_string(),
            host: endpoint.host().to_string(),
            port: None,
            userinfo: false,
            path: endpoint.path_prefixes()[0].to_string(),
            headers: Vec::new(),
        }
    }
}

/// A destination that has passed **every** check.
///
/// # This type is the ordering claim
///
/// Deliverable 4 says auth is injected *after* destination validation. An ordering
/// claim is invisible to the first five census axes, and the standard's answer is
/// a reorder probe — but a reorder probe can only fail a suite, and a suite can be
/// changed. So the order is carried by a **value** instead: the only constructor of
/// a `ValidatedDestination` is [`validate_destination`], the field is private, the
/// type is not `Default` and not `Clone`, and
/// [`crate::egress::authorize`](crate::egress::authorize) takes one by reference.
/// Injecting auth before validating the destination is therefore not *refused*; it
/// does not typecheck.
#[derive(Debug)]
pub struct ValidatedDestination {
    endpoint: ProviderEndpoint,
    method: BrokeredMethod,
    path: String,
    /// Private, unit-valued: blocks struct-literal construction from any other
    /// module or crate, so the constructor above really is the only one.
    _sealed: (),
}

impl ValidatedDestination {
    /// The endpoint this destination resolved to.
    pub const fn endpoint(&self) -> ProviderEndpoint {
        self.endpoint
    }

    /// The carried method.
    pub const fn method(&self) -> BrokeredMethod {
        self.method
    }

    /// The validated path.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// The longest request path the broker will even look at.
///
/// Generous next to any real provider route and small next to a hostile one. The
/// fixtures sit **exactly at** it and **exactly one past** it, assembled from this
/// constant, because the census's numeric-degrade axis is `>` ↔ `>=` and `N` → `N ± 1`
/// and a fixture built from a literal somebody computed once is the tell that a bound
/// is untested.
pub const MAX_PATH_LEN: usize = 2048;

/// The longest host the broker will even normalize.
///
/// RFC 1035 section 2.3.4 caps a domain name at 255 octets, so this is a fact about DNS
/// rather than a number somebody picked — which matters, because a bound nobody can
/// justify is a bound the next edit widens.
pub const MAX_HOST_LEN: usize = 255;

/// The most headers the broker will scan.
pub const MAX_HEADERS: usize = 64;

/// Normalize a host for comparison: lowercase, and one trailing dot removed.
///
/// The comparison downstream is **exact**, and it is exact over *normalized*
/// values rather than raw bytes — which is why the mandatory case-variant fixture
/// for this comparison is a **positive** control (`API.Anthropic.COM` must be
/// accepted) rather than a refusal.
pub fn normalize_host(host: &str) -> String {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    trimmed.to_ascii_lowercase()
}

/// Whether `path` is under one of `prefixes`, at a **segment boundary**.
///
/// A bare `starts_with` accepts `/v1/messagesX` for the prefix `/v1/messages`, and
/// that is not hygiene: the provider routes on the path, so a different route is a
/// different API. Equality or a `/`-terminated extension, and nothing else.
pub fn path_is_allowlisted(path: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        path == *prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Whether a path is already normalized, i.e. safe to compare against a prefix.
///
/// Refuses rather than rewrites. A normalizer here would be a **second** URL
/// parser sitting behind the one that produced this string, and two parsers that
/// disagree is the whole mechanism of a path-traversal bypass.
pub fn path_is_normalized(path: &str) -> bool {
    if !path.starts_with('/') || path.contains("//") {
        return false;
    }
    if path.split('/').any(|segment| segment == "." || segment == "..") {
        return false;
    }
    // A percent-encoded separator or dot re-introduces the segments above after
    // the provider decodes them. `%2f`/`%2F`/`%2e`/`%2E` cover both cases.
    let lowered = path.to_ascii_lowercase();
    !(lowered.contains("%2f") || lowered.contains("%2e"))
}

/// The header names a caller may never set, because the broker owns them.
///
/// Derived from [`AuthScheme::ALL`] rather than written out, so a scheme added
/// without reserving its header is impossible.
pub fn reserved_header_names() -> Vec<&'static str> {
    AuthScheme::ALL.iter().map(|scheme| scheme.header_name()).collect()
}

/// Validate a destination, or refuse it.
///
/// # Order within this function
///
/// The checks are ordered from *cheapest and most structural* to *most specific*,
/// and the order is asserted by fixtures that fail two checks at once: a
/// `CONNECT` to an unknown host must report the tunnelling refusal, because the
/// broker's identity ("not a proxy") outranks a statement about one host. Every
/// arm's refusal value is asserted by a fixture constructed so the earlier arms
/// **pass** — a fixture failing two arms tests the earlier one and leaves the
/// later one uncovered.
///
/// # This function has no side effect, deliberately
///
/// It does not read the vault, does not dial, and does not log the request. The
/// standard's rule is to locate the *effect*, and the effect that matters here —
/// lending the credential — lives in [`crate::egress`], gated on this function's
/// return value.
pub fn validate_destination(
    request: &BrokeredRequest,
) -> Result<ValidatedDestination, DestinationRefusal> {
    // 1. Is this a request at all, or a tunnel? The broker's identity comes first.
    let Some(method) = BrokeredMethod::from_wire(&request.method) else {
        return Err(DestinationRefusal::TunnellingMethodRefused {
            method: request.method.clone(),
        });
    };

    // 2. Transport. An injected credential over cleartext is the credential
    //    disclosed, so this outranks any question about which host it is.
    if request.scheme != "https" {
        return Err(DestinationRefusal::SchemeNotHttps {
            scheme: request.scheme.clone(),
        });
    }
    if request.userinfo {
        return Err(DestinationRefusal::UrlCarriesUserinfo);
    }
    match request.port {
        None | Some(443) => {}
        Some(port) => return Err(DestinationRefusal::NonDefaultPort { port }),
    }

    // 3. The host. The LENGTH cap comes first, and its position is the whole point:
    //    `normalize_host` allocates a lowercased copy, so a 100 MB host string is a
    //    100 MB allocation performed inside the check that exists to refuse it. A cap
    //    checked after the allocation is not a cap.
    if request.host.len() > MAX_HOST_LEN {
        return Err(DestinationRefusal::HostTooLong {
            length: request.host.len(),
        });
    }
    let host = normalize_host(&request.host);
    let Some(endpoint) = ProviderEndpoint::from_host(&host) else {
        return Err(DestinationRefusal::HostNotAllowlisted { host });
    };

    // 4. The resource bounds, BEFORE the scans they bound. This is the position that
    //    matters: a cap checked after the work it caps is not a cap. Axis 4's rule is
    //    to locate the effect — here the effect is the allocation `path_is_normalized`
    //    makes and the O(headers) sweep below — and both are downstream of this line.
    if request.path.len() > MAX_PATH_LEN {
        return Err(DestinationRefusal::PathTooLong {
            length: request.path.len(),
        });
    }
    if request.headers.len() > MAX_HEADERS {
        return Err(DestinationRefusal::TooManyHeaders {
            count: request.headers.len(),
        });
    }

    // 5. The path: normalized first, then allowlisted. Normalization is a
    //    precondition of the prefix comparison, so it must precede it — a `..`
    //    path that also fails the prefix check must report the normalization
    //    refusal, because the other answer would be computed from a string whose
    //    meaning is not yet fixed.
    if !path_is_normalized(&request.path) {
        return Err(DestinationRefusal::PathNotNormalized {
            path: request.path.clone(),
        });
    }
    if !path_is_allowlisted(&request.path, endpoint.path_prefixes()) {
        return Err(DestinationRefusal::PathNotAllowlisted {
            endpoint: endpoint.id(),
            path: request.path.clone(),
        });
    }

    // 6. The caller may not pre-set the header the broker is about to write.
    let reserved = reserved_header_names();
    for (name, _) in &request.headers {
        let lowered = name.to_ascii_lowercase();
        if reserved.contains(&lowered.as_str()) {
            return Err(DestinationRefusal::CallerSuppliedAuthHeader { header: lowered });
        }
    }

    Ok(ValidatedDestination {
        endpoint,
        method,
        path: request.path.clone(),
        _sealed: (),
    })
}
