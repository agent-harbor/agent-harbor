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

// ===========================================================================
// SaaS connector destinations (Department SaaS Connectors M2)
// ===========================================================================
//
// The provider allowlist above is a **compile-time** closed set: four LLM
// hosts, one credential, `Authorization`/`x-api-key` injection. A department
// connector is the opposite shape — the host set is declared per connector in
// its manifest (`[connector_policy] allowed_egress_hosts`) and recorded with the
// sealed credential, the credential rides in whatever header the SaaS API wants,
// and the agent never names the credential, only a placeholder
// (`ah_broker_ref:<svc>:<cred>`, see [`crate::relay`]).
//
// What carries over unchanged is the doctrine: **validate the destination first,
// read the credential second**, with the ordering carried by a value
// ([`ConnectorDestination`]) whose only constructor is
// [`validate_connector_destination`].
//
// # SNI **and** Host, both, and equal
//
// `specs/Department-SaaS-Connectors.md` § "Out-of-Process Refresh &
// Destination-Locked Injection" releases a credential only when the TLS SNI and
// the HTTP `Host` both match the connector's `allowed_egress_hosts`. Each alone
// is forgeable by the sandboxed process that builds the request: it can dial
// `evil.example.com` and write `Host: api.stripe.com` (domain fronting in
// reverse), or present `SNI: api.stripe.com` to a listener it controls and ask
// for any `Host`. Requiring both, and requiring them to be the *same* host,
// closes both, and the comparison is exact over a normalized host:
//
// * ASCII only. A non-ASCII (IDN) host is refused outright rather than
//   converted: `xn--` labels are compared as the opaque ASCII they are, so
//   `аpi.stripe.com` (Cyrillic `а`) and its punycode form can never equal
//   `api.stripe.com`, and no IDNA table is involved to disagree with the
//   resolver's.
// * Case-insensitive (RFC 4343): `API.Stripe.COM` is the allowed host.
// * A trailing dot is **refused**, not stripped. RFC 6066 §3 forbids it in SNI,
//   and `api.stripe.com.` is a different DNS name (and HTTP origin) from
//   `api.stripe.com` that some servers route to a default virtual host.
// * Exactly one `Host` header, and no port but the default 443: a second `Host`
//   or a different port is a second destination nobody declared.
// * No userinfo anywhere (`https://api.stripe.com@evil.example/`), no backslash
//   or control character, no IP literal, no wildcard. The allowlist entries are
//   validated by the same strict rule the manifest uses
//   (`allowed_egress_hosts entries are compared by string equality`).

/// The most hosts one connector may declare. A connector that needs more than
/// this is not an API client; the cap bounds the policy a hostile manifest or
/// sealed bundle can make the broker hold.
pub const MAX_CONNECTOR_HOSTS: usize = 32;

/// The longest service or credential name in a placeholder.
pub const MAX_REF_COMPONENT_LEN: usize = ah_domain_types::egress_host::MAX_BROKER_REF_COMPONENT_LEN;

/// Whether `name` is a valid placeholder component: 1 to
/// [`MAX_REF_COMPONENT_LEN`] of ASCII letters, digits, `_` and `-`.
///
/// The rule is [`ah_domain_types::egress_host::is_valid_broker_ref_component`],
/// which the manifest validator applies to a connector's declared credential
/// `service` and `name` too, so a manifest cannot declare a placeholder this
/// parser would not read.
pub fn is_valid_ref_component(name: &str) -> bool {
    ah_domain_types::egress_host::is_valid_broker_ref_component(name)
}

/// Why a connector's egress policy could not be built.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorPolicyError {
    /// The service name is not a valid placeholder component.
    InvalidService {
        /// The name as given.
        service: String,
    },
    /// No egress host: a credential that may go nowhere is a configuration
    /// error, and an empty allowlist must never read as "anywhere".
    NoHosts,
    /// More than [`MAX_CONNECTOR_HOSTS`].
    TooManyHosts {
        /// How many were given.
        count: usize,
    },
    /// An entry is not an exact, lowercase, ASCII DNS host name.
    InvalidHost {
        /// The entry as given (truncated).
        host: String,
        /// Which rule it broke.
        reason: String,
    },
    /// A named authenticating header ([`ConnectorAuthHeader::named`]) that is
    /// not an HTTP field name, or one that frames, routes or relays the
    /// request rather than authenticating it.
    InvalidAuthHeader {
        /// The name as given (truncated).
        header: String,
        /// Which rule it broke.
        reason: &'static str,
    },
}

impl ConnectorPolicyError {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::InvalidService { .. } => "connector_policy_invalid_service",
            Self::NoHosts => "connector_policy_no_hosts",
            Self::TooManyHosts { .. } => "connector_policy_too_many_hosts",
            Self::InvalidHost { .. } => "connector_policy_invalid_host",
            Self::InvalidAuthHeader { .. } => "connector_policy_invalid_auth_header",
        }
    }
}

impl fmt::Display for ConnectorPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::InvalidService { service } => {
                write!(f, "{id}: {service:?} is not a valid service name")
            }
            Self::NoHosts => write!(f, "{id}: a connector must declare at least one egress host"),
            Self::TooManyHosts { count } => {
                write!(
                    f,
                    "{id}: {count} hosts exceeds the cap of {MAX_CONNECTOR_HOSTS}"
                )
            }
            Self::InvalidHost { host, reason } => {
                write!(f, "{id}: {host:?} is not an allowed egress host: {reason}")
            }
            Self::InvalidAuthHeader { header, reason } => {
                write!(
                    f,
                    "{id}: {header:?} cannot carry a connector credential: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ConnectorPolicyError {}

/// The rule for an `allowed_egress_hosts` entry, which is **the same rule**
/// `ExtensionManifest::validate` applies (`specs/Department-SaaS-Connectors.md`
/// § "`allowed_egress_hosts` entries"): it is the one function
/// `ah_domain_types::egress_host::validate_egress_host`, shared with the
/// manifest validator so the two cannot drift. The broker re-applies it to
/// whatever policy it is handed, so a sealed bundle or a caller cannot widen
/// the allowlist past what the manifest could.
pub fn validate_allowed_host(host: &str) -> Result<(), String> {
    ah_domain_types::egress_host::validate_egress_host(host)
}

/// The one header a connector credential authenticates with: the only place
/// the relay substitutes its placeholder (`specs/Department-SaaS-Connectors.md`
/// § Destination lock, rule 3).
///
/// Binding the credential to one header is what keeps the secret out of
/// headers an API may reflect back to the client: a placeholder in any other
/// header is refused before the secret is read. Every built-in connector sends
/// its credential as `Authorization: Bearer <placeholder>`
/// (`ah-mcp-connector`'s `bearer_auth`), so [`Self::Bearer`] is the default a
/// policy is built with; [`Self::Named`] is for a credential whose API takes
/// the key alone in a header of its own (`X-Api-Key: <key>`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ConnectorAuthHeader {
    /// `Authorization: Bearer <placeholder>` (RFC 6750 §2.1,
    /// <https://www.rfc-editor.org/rfc/rfc6750#section-2.1>). The scheme is
    /// compared without regard to case (RFC 9110 §11.1).
    #[default]
    Bearer,
    /// The named header (lowercase), whose whole value is the placeholder.
    /// Built only by [`Self::named`].
    Named(String),
}

impl ConnectorAuthHeader {
    /// The longest header name accepted for [`Self::Named`].
    pub const MAX_NAME_LEN: usize = 64;

    /// A named authenticating header.
    ///
    /// The name must be an HTTP field name (an RFC 9110 §5.6.2 token, at most
    /// [`Self::MAX_NAME_LEN`] bytes), and not one whose job is to frame, route
    /// or relay the request (`Host`, `Content-Length`, the hop-by-hop headers,
    /// `Proxy-Authorization`, `Cookie`) or one the broker owns (`ah-`): a
    /// secret substituted there would reach something other than the API's
    /// authentication.
    pub fn named(name: &str) -> Result<Self, ConnectorPolicyError> {
        let refuse = |reason| ConnectorPolicyError::InvalidAuthHeader {
            header: truncated(name),
            reason,
        };
        let is_tchar =
            |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
        if name.is_empty() || name.len() > Self::MAX_NAME_LEN {
            return Err(refuse("a header name is 1 to 64 bytes"));
        }
        if !name.bytes().all(is_tchar) {
            return Err(refuse("not an HTTP field name"));
        }
        let lowered = name.to_ascii_lowercase();
        if matches!(
            lowered.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "te"
                | "trailer"
                | "upgrade"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "cookie"
        ) || lowered.starts_with("ah-")
        {
            return Err(refuse("the header frames, routes or relays the request"));
        }
        Ok(Self::Named(lowered))
    }

    /// The header's name, lowercase.
    pub fn header_name(&self) -> &str {
        match self {
            Self::Bearer => "authorization",
            Self::Named(name) => name,
        }
    }

    /// The scheme the value starts with, if the header has one.
    pub const fn scheme(&self) -> Option<&'static str> {
        match self {
            Self::Bearer => Some("Bearer"),
            Self::Named(_) => None,
        }
    }

    /// Whether `value` is this header's form around the placeholder at
    /// `placeholder`: optional surrounding whitespace, the scheme (any case)
    /// and at least one space when the header has one, and nothing else.
    pub fn is_form_of(&self, value: &str, placeholder: std::ops::Range<usize>) -> bool {
        let ows = [' ', '\t'];
        let (Some(before), Some(after)) =
            (value.get(..placeholder.start), value.get(placeholder.end..))
        else {
            return false;
        };
        if !after.trim_matches(ows).is_empty() {
            return false;
        }
        let before = before.trim_start_matches(ows);
        match self.scheme() {
            None => before.is_empty(),
            Some(scheme) => {
                before.get(..scheme.len()).is_some_and(|word| word.eq_ignore_ascii_case(scheme))
                    && before.len() > scheme.len()
                    && before[scheme.len()..].bytes().all(|byte| byte == b' ')
            }
        }
    }
}

/// Where one connector's credential may be sent, where its token endpoint
/// lives, and the one header it is carried in.
///
/// Built only by [`Self::new`], which re-validates every host, so a policy that
/// exists is a policy that obeys the manifest's host rule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorEgressPolicy {
    service: String,
    hosts: Vec<String>,
    token_hosts: Vec<String>,
    auth_header: ConnectorAuthHeader,
}

impl ConnectorEgressPolicy {
    /// A policy for `service` releasing its credential to `hosts` only.
    ///
    /// `token_hosts` are the hosts of the OAuth token endpoint used to refresh
    /// (empty for a static credential). They are a **separate** list: the
    /// refresh token is a more powerful secret than the access token and goes
    /// only to the issuer, never to an API host.
    pub fn new(
        service: &str,
        hosts: &[String],
        token_hosts: &[String],
    ) -> Result<Self, ConnectorPolicyError> {
        if !is_valid_ref_component(service) {
            return Err(ConnectorPolicyError::InvalidService {
                service: truncated(service),
            });
        }
        if hosts.is_empty() {
            return Err(ConnectorPolicyError::NoHosts);
        }
        for list in [hosts, token_hosts] {
            if list.len() > MAX_CONNECTOR_HOSTS {
                return Err(ConnectorPolicyError::TooManyHosts { count: list.len() });
            }
            for host in list {
                validate_allowed_host(host).map_err(|reason| {
                    ConnectorPolicyError::InvalidHost {
                        host: truncated(host),
                        reason,
                    }
                })?;
            }
        }
        let dedup = |list: &[String]| {
            let mut out: Vec<String> = Vec::with_capacity(list.len());
            for host in list {
                if !out.contains(host) {
                    out.push(host.clone());
                }
            }
            out
        };
        Ok(Self {
            service: service.to_string(),
            hosts: dedup(hosts),
            token_hosts: dedup(token_hosts),
            auth_header: ConnectorAuthHeader::default(),
        })
    }

    /// The policy with its credential bound to `auth_header` instead of the
    /// default `Authorization: Bearer`.
    #[must_use]
    pub fn with_auth_header(mut self, auth_header: ConnectorAuthHeader) -> Self {
        self.auth_header = auth_header;
        self
    }

    /// The one header the credential is substituted into (rule 3).
    pub fn auth_header(&self) -> &ConnectorAuthHeader {
        &self.auth_header
    }

    /// The service name.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// The hosts the credential may be sent to.
    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    /// The hosts a token refresh may be sent to.
    pub fn token_hosts(&self) -> &[String] {
        &self.token_hosts
    }

    /// The policy restricted to the hosts that are in **both** `self` and
    /// `other`. Used to combine the hosts sealed with a credential with the
    /// hosts the connector manifest declares: a host in only one of them is not
    /// one both parties agreed to. Fails when nothing is left.
    pub fn intersect_hosts(&self, other: &[String]) -> Result<Self, ConnectorPolicyError> {
        let hosts: Vec<String> = self.hosts.iter().filter(|h| other.contains(h)).cloned().collect();
        Self::new(&self.service, &hosts, &self.token_hosts)
            .map(|policy| policy.with_auth_header(self.auth_header.clone()))
    }
}

/// Cap an attacker-controlled string echoed into a diagnostic.
fn truncated(text: &str) -> String {
    const MAX: usize = 64;
    let mut out: String = text.chars().take(MAX).collect();
    if text.chars().count() > MAX {
        out.push('…');
    }
    out
}

/// What the broker observed about an outbound request before it releases a
/// credential into it.
///
/// Every field is something the **sandboxed process** chose, so none is
/// trusted: the destination check compares them against the policy and against
/// each other.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObservedEgress {
    /// The TLS ClientHello `server_name`. `None` when the client sent none
    /// (an IP-literal connection), which is refused.
    pub sni: Option<String>,
    /// Every `Host` header (HTTP/1.1) or `:authority` pseudo-header (HTTP/2)
    /// value, as received. A well-formed request has exactly one.
    pub host_headers: Vec<String>,
    /// The authority of an absolute-form request target, when the request line
    /// carried one (`GET https://host/path HTTP/1.1`). It must agree with the
    /// `Host`; RFC 9112 §3.2.2 makes it win over the header, which is exactly
    /// the disagreement a smuggler uses.
    pub target_authority: Option<String>,
}

impl ObservedEgress {
    /// An observation of a well-formed request: SNI and a single `Host` equal to
    /// `host`.
    pub fn to(host: &str) -> Self {
        Self {
            sni: Some(host.to_string()),
            host_headers: vec![host.to_string()],
            target_authority: None,
        }
    }
}

/// Why a connector destination was refused. Stable ids, no secret in any
/// payload (hosts are not secrets, and are truncated).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorRefusal {
    /// No TLS server name was presented.
    SniMissing,
    /// No `Host` header.
    HostHeaderMissing,
    /// More than one `Host` header.
    DuplicateHostHeader {
        /// How many were seen.
        count: usize,
    },
    /// A host that is not plain ASCII (including any IDN `U-label`).
    NonAsciiHost {
        /// Where it was seen (`sni`, `host`, `target`, `redirect`).
        source: &'static str,
    },
    /// A trailing dot (a different DNS name from the allowed one).
    TrailingDot {
        /// Where it was seen.
        source: &'static str,
    },
    /// A host with characters no DNS name has (whitespace, control, `\`, `@`,
    /// `/`, `%`, brackets, an empty or over-long label, an IP literal).
    MalformedHost {
        /// Where it was seen.
        source: &'static str,
        /// The value (truncated).
        value: String,
    },
    /// Userinfo in a URL or authority (`user@host`).
    UserinfoInUrl {
        /// Where it was seen.
        source: &'static str,
    },
    /// A port other than 443.
    NonDefaultPort {
        /// Where it was seen.
        source: &'static str,
    },
    /// SNI and Host name different hosts.
    SniHostMismatch {
        /// The normalized SNI.
        sni: String,
        /// The normalized Host.
        host: String,
    },
    /// The absolute-form request target names a different host from `Host`.
    TargetHostMismatch {
        /// The normalized `Host`.
        host: String,
        /// The normalized target authority.
        target: String,
    },
    /// The (agreed) host is not in the connector's allowlist.
    HostNotAllowlisted {
        /// The normalized host.
        host: String,
    },
    /// A URL that is not `https`.
    SchemeNotHttps,
    /// A URL carrying a character that URL parsers disagree about
    /// (backslash, whitespace, control, non-ASCII, `%` in the authority).
    MalformedUrl,
    /// A redirect leaves the host the credential was released to.
    RedirectLeavesDestination {
        /// The host the credential was released to.
        from: String,
        /// The redirect target's host.
        to: String,
    },
    /// More redirect hops than [`MAX_REDIRECT_HOPS`](crate::redirect::MAX_REDIRECT_HOPS).
    RedirectChainTooLong {
        /// How many hops there were.
        hops: usize,
    },
}

impl ConnectorRefusal {
    /// The stable, greppable identifier. Exhaustive: a refusal without an id does
    /// not compile.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::SniMissing => "connector_sni_missing",
            Self::HostHeaderMissing => "connector_host_header_missing",
            Self::DuplicateHostHeader { .. } => "connector_duplicate_host_header",
            Self::NonAsciiHost { .. } => "connector_non_ascii_host",
            Self::TrailingDot { .. } => "connector_trailing_dot",
            Self::MalformedHost { .. } => "connector_malformed_host",
            Self::UserinfoInUrl { .. } => "connector_userinfo_in_url",
            Self::NonDefaultPort { .. } => "connector_non_default_port",
            Self::SniHostMismatch { .. } => "connector_sni_host_mismatch",
            Self::TargetHostMismatch { .. } => "connector_target_host_mismatch",
            Self::HostNotAllowlisted { .. } => "connector_host_not_allowlisted",
            Self::SchemeNotHttps => "connector_scheme_not_https",
            Self::MalformedUrl => "connector_malformed_url",
            Self::RedirectLeavesDestination { .. } => "connector_redirect_leaves_destination",
            Self::RedirectChainTooLong { .. } => "connector_redirect_chain_too_long",
        }
    }

    /// Every shape with a placeholder payload, so a sweep can drive the closed
    /// set (same contract as [`DestinationRefusal::all_shapes`]).
    pub fn all_shapes() -> Vec<Self> {
        vec![
            Self::SniMissing,
            Self::HostHeaderMissing,
            Self::DuplicateHostHeader { count: 2 },
            Self::NonAsciiHost { source: "sni" },
            Self::TrailingDot { source: "sni" },
            Self::MalformedHost {
                source: "sni",
                value: String::new(),
            },
            Self::UserinfoInUrl { source: "target" },
            Self::NonDefaultPort { source: "host" },
            Self::SniHostMismatch {
                sni: String::new(),
                host: String::new(),
            },
            Self::TargetHostMismatch {
                host: String::new(),
                target: String::new(),
            },
            Self::HostNotAllowlisted {
                host: String::new(),
            },
            Self::SchemeNotHttps,
            Self::MalformedUrl,
            Self::RedirectLeavesDestination {
                from: String::new(),
                to: String::new(),
            },
            Self::RedirectChainTooLong { hops: 0 },
        ]
    }
}

impl fmt::Display for ConnectorRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::SniMissing => write!(f, "{id}: the connection presented no TLS server name"),
            Self::HostHeaderMissing => write!(f, "{id}: the request carried no Host header"),
            Self::DuplicateHostHeader { count } => {
                write!(f, "{id}: the request carried {count} Host headers")
            }
            Self::NonAsciiHost { source } => write!(f, "{id}: the {source} host is not ASCII"),
            Self::TrailingDot { source } => {
                write!(f, "{id}: the {source} host ends in a dot")
            }
            Self::MalformedHost { source, value } => {
                write!(
                    f,
                    "{id}: the {source} host {value:?} is not a plain DNS name"
                )
            }
            Self::UserinfoInUrl { source } => write!(f, "{id}: the {source} carries userinfo"),
            Self::NonDefaultPort { source } => {
                write!(f, "{id}: the {source} names a port other than 443")
            }
            Self::SniHostMismatch { sni, host } => {
                write!(
                    f,
                    "{id}: SNI {sni:?} and Host {host:?} name different hosts"
                )
            }
            Self::TargetHostMismatch { host, target } => write!(
                f,
                "{id}: the request target names {target:?} but Host names {host:?}"
            ),
            Self::HostNotAllowlisted { host } => {
                write!(
                    f,
                    "{id}: {host:?} is not in the connector's allowed egress hosts"
                )
            }
            Self::SchemeNotHttps => write!(f, "{id}: the URL is not https"),
            Self::MalformedUrl => write!(
                f,
                "{id}: the URL contains characters parsers disagree about"
            ),
            Self::RedirectLeavesDestination { from, to } => write!(
                f,
                "{id}: a request authenticated for {from:?} may not be redirected to {to:?}"
            ),
            Self::RedirectChainTooLong { hops } => {
                write!(f, "{id}: refusing a redirect chain of {hops} hops")
            }
        }
    }
}

impl std::error::Error for ConnectorRefusal {}

/// Normalize a host name (no port) for exact comparison, or refuse it.
///
/// See the section comment above for each rule and why.
pub fn normalize_connector_host(
    raw: &str,
    source: &'static str,
) -> Result<String, ConnectorRefusal> {
    if raw.len() > MAX_HOST_LEN {
        return Err(ConnectorRefusal::MalformedHost {
            source,
            value: truncated(raw),
        });
    }
    if !raw.is_ascii() {
        return Err(ConnectorRefusal::NonAsciiHost { source });
    }
    if raw.contains('@') {
        return Err(ConnectorRefusal::UserinfoInUrl { source });
    }
    if raw.ends_with('.') {
        return Err(ConnectorRefusal::TrailingDot { source });
    }
    let lowered = raw.to_ascii_lowercase();
    // The same structural rule an allowlist entry obeys, applied to the
    // observed host, so a host that could never be on the allowlist is refused
    // as malformed rather than reported as merely "not allowlisted".
    if validate_allowed_host(&lowered).is_err() {
        return Err(ConnectorRefusal::MalformedHost {
            source,
            value: truncated(raw),
        });
    }
    Ok(lowered)
}

/// Split an authority (`host` or `host:443`) into a normalized host, refusing
/// userinfo and any port but the default.
fn normalize_connector_authority(
    raw: &str,
    source: &'static str,
) -> Result<String, ConnectorRefusal> {
    // OWS around a field value is not part of it (RFC 9110 §5.5).
    let raw = raw.trim_matches([' ', '\t']);
    // Whitespace or a control byte inside the field is a header-splitting or
    // two-hosts-in-one-value attempt, whatever else the value says.
    if raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(ConnectorRefusal::MalformedHost {
            source,
            value: truncated(raw),
        });
    }
    if raw.contains('@') {
        return Err(ConnectorRefusal::UserinfoInUrl { source });
    }
    let (host, port) = match raw.rsplit_once(':') {
        // An IPv6 literal contains colons; it is refused as malformed below.
        Some((host, port)) if !host.contains(':') && !host.starts_with('[') => (host, Some(port)),
        _ => (raw, None),
    };
    if let Some(port) = port {
        if port != "443" {
            return Err(ConnectorRefusal::NonDefaultPort { source });
        }
    }
    normalize_connector_host(host, source)
}

/// A destination the broker has judged releasable: SNI and `Host` agree, and
/// name a host in the connector's allowlist.
///
/// Like [`ValidatedDestination`], the only constructor is the validating
/// function and the field is private: reading a credential for a destination
/// that was not validated does not typecheck.
#[derive(Debug)]
pub struct ConnectorDestination {
    host: String,
    /// Private, unit-valued: blocks struct-literal construction elsewhere.
    _sealed: (),
}

impl ConnectorDestination {
    /// The validated, normalized host.
    pub fn host(&self) -> &str {
        &self.host
    }
}

/// Judge an outbound request against one connector's policy.
///
/// Order, structural first: SNI present and well-formed; exactly one `Host`,
/// well-formed, default port; SNI equals Host; the absolute-form target (if
/// any) equals Host; the host is allowlisted. A request failing two checks
/// reports the earlier, and every arm has a fixture built so the earlier ones
/// pass.
///
/// Pure: it does not read the credential, dial, or log.
pub fn validate_connector_destination(
    policy: &ConnectorEgressPolicy,
    observed: &ObservedEgress,
) -> Result<ConnectorDestination, ConnectorRefusal> {
    // Bound the work before doing any of it (census axis 4): the observation
    // comes from the sandbox.
    if observed.host_headers.len() > 1 {
        return Err(ConnectorRefusal::DuplicateHostHeader {
            count: observed.host_headers.len(),
        });
    }
    let sni = observed.sni.as_deref().ok_or(ConnectorRefusal::SniMissing)?;
    let sni = normalize_connector_host(sni, "sni")?;
    let host_header = observed.host_headers.first().ok_or(ConnectorRefusal::HostHeaderMissing)?;
    let host = normalize_connector_authority(host_header, "host")?;
    if sni != host {
        return Err(ConnectorRefusal::SniHostMismatch { sni, host });
    }
    if let Some(target) = observed.target_authority.as_deref() {
        let target = normalize_connector_authority(target, "target")?;
        if target != host {
            return Err(ConnectorRefusal::TargetHostMismatch { host, target });
        }
    }
    if !policy.hosts.contains(&host) {
        return Err(ConnectorRefusal::HostNotAllowlisted { host });
    }
    Ok(ConnectorDestination { host, _sealed: () })
}

/// The authority part of an absolute or protocol-relative URL, or `None` for a
/// relative reference (which stays on the current host).
///
/// Strict where URL parsers are lenient: the WHATWG parser treats `\` as `/`
/// and silently strips tab and newline, which turns
/// `https://api.stripe.com\.evil.example/` and `https://evil.example\@api.stripe.com/`
/// into different hosts for different consumers. Here any such byte is
/// refused outright ([`ConnectorRefusal::MalformedUrl`]), so there is exactly
/// one reading.
pub fn url_authority(url: &str) -> Result<Option<&str>, ConnectorRefusal> {
    if url.len() > MAX_PATH_LEN + MAX_HOST_LEN + 16 {
        return Err(ConnectorRefusal::MalformedUrl);
    }
    if url.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\' || b >= 0x80) {
        return Err(ConnectorRefusal::MalformedUrl);
    }
    let after_scheme = if let Some((scheme, rest)) = url.split_once("://") {
        // `://` must come before any `/`, `?`, `#`, so a path that merely
        // contains `://` (a relative redirect) is not read as a scheme.
        if scheme.contains(['/', '?', '#']) {
            return Ok(None);
        }
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(ConnectorRefusal::SchemeNotHttps);
        }
        rest
    } else if let Some(rest) = url.strip_prefix("//") {
        rest
    } else {
        // A reference with a scheme but no `//` (`https:evil.example`) is read
        // by the WHATWG parser as an absolute URL for a special scheme, and as
        // an opaque non-HTTP reference for any other. Neither is a relative
        // path, so a colon before the first `/`, `?` or `#` is refused.
        let first_delimiter = url.find(['/', '?', '#']).unwrap_or(url.len());
        if url[..first_delimiter].contains(':') {
            return Err(ConnectorRefusal::SchemeNotHttps);
        }
        return Ok(None);
    };
    let end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    if authority.contains('@') {
        return Err(ConnectorRefusal::UserinfoInUrl { source: "redirect" });
    }
    Ok(Some(authority))
}

/// Whether following `location` from a request released to `from` keeps the
/// credential on the same host.
///
/// A relative reference stays put. An absolute or protocol-relative one must
/// name exactly `from` after the same normalization as the original request —
/// not merely "an allowlisted host": the credential was released for one host,
/// and a redirect to a sibling host (`api.example.com` to `files.example.com`)
/// is a request to a destination nobody validated for this call.
pub fn check_connector_redirect(
    from: &ConnectorDestination,
    location: &str,
) -> Result<(), ConnectorRefusal> {
    let Some(authority) = url_authority(location)? else {
        return Ok(());
    };
    let to = normalize_connector_authority(authority, "redirect")?;
    if to != from.host {
        return Err(ConnectorRefusal::RedirectLeavesDestination {
            from: from.host.clone(),
            to,
        });
    }
    Ok(())
}

/// Walk a redirect chain (the `Location` values, in order) for a request
/// released to `from`. Every hop is compared with `from`, not with its
/// predecessor, for the reason [`crate::redirect::follow_redirects`] states.
pub fn check_connector_redirect_chain(
    from: &ConnectorDestination,
    chain: &[&str],
) -> Result<(), ConnectorRefusal> {
    if chain.len() > crate::redirect::MAX_REDIRECT_HOPS {
        return Err(ConnectorRefusal::RedirectChainTooLong { hops: chain.len() });
    }
    for location in chain {
        check_connector_redirect(from, location)?;
    }
    Ok(())
}

#[cfg(test)]
mod connector_tests {
    //! Tests for the SaaS connector destination lock.
    //!
    //! # What is faked, and why
    //!
    //! Nothing here is mocked at a boundary this crate owns. The destination
    //! check is a pure function of an [`ObservedEgress`] value, so each fixture
    //! *is* the observation a sandboxed process could produce (this crate opens
    //! no sockets, by design: see the crate docs), and the relay under test is
    //! the real [`ConnectorRelay`]. The one stand-in is [`NoTokenService`], an
    //! [`OAuthTokenService`] whose `refresh`/`persist` **panic**: these
    //! connectors hold static keys, so any call to it is a bug, and a panic is
    //! the strongest way to assert "no refresh happened". The OAuth refresh path
    //! is exercised against a real local HTTP issuer in
    //! `ah-cli/src/credentials/service_credentials.rs` and against a recording
    //! service in `relay.rs`.

    use super::*;
    use crate::relay::{
        ConnectorRelay, EgressRequest, OAuthTokenService, PersistError, PersistRequest,
        RefreshRequest, RefreshedTokens, SubstitutionRefusal, TokenRefreshError,
    };

    struct NoTokenService;

    impl OAuthTokenService for NoTokenService {
        fn refresh(&self, _: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError> {
            panic!("a static credential must never trigger a token refresh");
        }
        fn persist(&self, _: &PersistRequest<'_>) -> Result<(), PersistError> {
            panic!("a static credential must never persist tokens");
        }
    }

    const STRIPE_KEY: &str = "STRIPE-RESTRICTED-KEY-VALUE-NOT-A-REAL-KEY";

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn stripe_relay() -> (ConnectorRelay, String) {
        let policy = ConnectorEgressPolicy::new("stripe", &hosts(&["api.stripe.com"]), &[])
            .expect("a valid policy");
        let mut relay = ConnectorRelay::new();
        let reference = relay
            .register_static("stripe-restricted-key", policy, STRIPE_KEY.to_string())
            .expect("a valid binding");
        (relay, reference.placeholder())
    }

    fn bearer(placeholder: &str) -> Vec<(String, String)> {
        vec![("Authorization".to_string(), format!("Bearer {placeholder}"))]
    }

    fn send(
        relay: &mut ConnectorRelay,
        observed: &ObservedEgress,
        headers: &[(String, String)],
    ) -> Result<crate::relay::SubstitutedRequest, SubstitutionRefusal> {
        relay.substitute(
            &EgressRequest {
                observed,
                target: "/v1/balance",
                headers,
                body: b"",
            },
            &NoTokenService,
            1_000,
        )
    }

    fn destination_refusal(
        result: Result<crate::relay::SubstitutedRequest, SubstitutionRefusal>,
    ) -> ConnectorRefusal {
        match result.expect_err("the request must be refused") {
            SubstitutionRefusal::Destination { refusal, .. } => refusal,
            other => panic!("expected a destination refusal, got {other}"),
        }
    }

    /// Plan verification (Department-SaaS-Connectors M2): a `stripe-restricted-key`
    /// bound to `api.stripe.com` is substituted on requests to `api.stripe.com`
    /// and refused fail-closed when the sandbox sends the placeholder to
    /// `evil.example.com`, with the secret read exactly once overall.
    #[test]
    fn test_egress_broker_refuses_credential_substitution_on_non_allowlisted_host() {
        let (mut relay, placeholder) = stripe_relay();
        assert_eq!(placeholder, "ah_broker_ref:stripe:stripe-restricted-key");
        let headers = bearer(&placeholder);

        // Positive control: the allowlisted host gets the real key, exactly once.
        let ok = send(&mut relay, &ObservedEgress::to("api.stripe.com"), &headers)
            .expect("the allowlisted host is served");
        let injected: Vec<(&str, &str)> = ok.headers().collect();
        assert_eq!(
            injected,
            vec![("authorization", format!("Bearer {STRIPE_KEY}").as_str())]
        );
        assert_eq!(ok.injected_header_names(), vec!["authorization"]);
        assert_eq!(relay.lend_count(), 1);

        // The same placeholder sent to a host that is not allowlisted is refused,
        // and the secret is not read again.
        let refusal = destination_refusal(send(
            &mut relay,
            &ObservedEgress::to("evil.example.com"),
            &headers,
        ));
        assert_eq!(
            refusal,
            ConnectorRefusal::HostNotAllowlisted {
                host: "evil.example.com".into()
            }
        );
        assert_eq!(refusal.id(), "connector_host_not_allowlisted");
        assert_eq!(
            relay.lend_count(),
            1,
            "a refusal must not read the credential"
        );

        // A refusal never echoes the secret.
        let error = send(
            &mut relay,
            &ObservedEgress::to("evil.example.com"),
            &headers,
        )
        .expect_err("refused")
        .to_string();
        assert!(!error.contains(STRIPE_KEY), "{error}");
        assert_eq!(relay.lend_count(), 1);
    }

    #[test]
    fn sni_and_host_must_both_name_the_allowlisted_host() {
        let (mut relay, placeholder) = stripe_relay();
        let headers = bearer(&placeholder);
        // Dial the attacker, claim the victim's Host.
        let observed = ObservedEgress {
            sni: Some("evil.example.com".into()),
            host_headers: vec!["api.stripe.com".into()],
            target_authority: None,
        };
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::SniHostMismatch {
                sni: "evil.example.com".into(),
                host: "api.stripe.com".into()
            }
        );
        // The mirror image: the victim's SNI, the attacker's Host.
        let observed = ObservedEgress {
            sni: Some("api.stripe.com".into()),
            host_headers: vec!["evil.example.com".into()],
            target_authority: None,
        };
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::SniHostMismatch {
                sni: "api.stripe.com".into(),
                host: "evil.example.com".into()
            }
        );
        // No SNI (an IP-literal connection), no Host, two Hosts.
        let mut observed = ObservedEgress::to("api.stripe.com");
        observed.sni = None;
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::SniMissing
        );
        let mut observed = ObservedEgress::to("api.stripe.com");
        observed.host_headers.clear();
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::HostHeaderMissing
        );
        let mut observed = ObservedEgress::to("api.stripe.com");
        observed.host_headers.push("evil.example.com".into());
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::DuplicateHostHeader { count: 2 }
        );
        // An absolute-form target that disagrees with Host.
        let mut observed = ObservedEgress::to("api.stripe.com");
        observed.target_authority = Some("evil.example.com".into());
        assert_eq!(
            destination_refusal(send(&mut relay, &observed, &headers)),
            ConnectorRefusal::TargetHostMismatch {
                host: "api.stripe.com".into(),
                target: "evil.example.com".into()
            }
        );
        // ...and one that agrees is fine.
        let mut observed = ObservedEgress::to("api.stripe.com");
        observed.target_authority = Some("API.stripe.com:443".into());
        send(&mut relay, &observed, &headers).expect("an agreeing target authority is served");
        assert_eq!(relay.lend_count(), 1);
    }

    #[test]
    fn case_dot_unicode_punycode_port_and_userinfo_tricks_fail_closed() {
        let (mut relay, placeholder) = stripe_relay();
        let headers = bearer(&placeholder);
        let host_only = |sni: &str, host: &str| ObservedEgress {
            sni: Some(sni.to_string()),
            host_headers: vec![host.to_string()],
            target_authority: None,
        };

        // Positive controls: DNS is case-insensitive (RFC 4343), the default port
        // may be written, and surrounding OWS is not part of the field value.
        for (sni, host) in [
            ("API.Stripe.COM", "api.stripe.com"),
            ("api.stripe.com", "API.STRIPE.COM"),
            ("api.stripe.com", "api.stripe.com:443"),
            ("api.stripe.com", "  api.stripe.com \t"),
        ] {
            send(&mut relay, &host_only(sni, host), &headers)
                .unwrap_or_else(|e| panic!("{sni} / {host:?} must be served: {e}"));
        }
        let lends_after_controls = relay.lend_count();
        assert_eq!(lends_after_controls, 4);

        let cases: Vec<(&str, &str, &str)> = vec![
            // A trailing dot is a different DNS name; refused, not stripped.
            (
                "api.stripe.com.",
                "api.stripe.com",
                "connector_trailing_dot",
            ),
            (
                "api.stripe.com",
                "api.stripe.com.",
                "connector_trailing_dot",
            ),
            // Non-ASCII: a Cyrillic `а` look-alike, and fullwidth dots.
            (
                "\u{0430}pi.stripe.com",
                "\u{0430}pi.stripe.com",
                "connector_non_ascii_host",
            ),
            (
                "api\u{3002}stripe.com",
                "api\u{3002}stripe.com",
                "connector_non_ascii_host",
            ),
            // A punycode label is opaque ASCII, never mapped to its Unicode form.
            (
                "xn--pi-7cd.stripe.com",
                "xn--pi-7cd.stripe.com",
                "connector_host_not_allowlisted",
            ),
            // Suffix / prefix / subdomain / parent tricks.
            (
                "api.stripe.com.evil.example",
                "api.stripe.com.evil.example",
                "connector_host_not_allowlisted",
            ),
            (
                "evil.api.stripe.com",
                "evil.api.stripe.com",
                "connector_host_not_allowlisted",
            ),
            (
                "xapi.stripe.com",
                "xapi.stripe.com",
                "connector_host_not_allowlisted",
            ),
            ("stripe.com", "stripe.com", "connector_host_not_allowlisted"),
            // Userinfo in the Host, both orders.
            (
                "api.stripe.com",
                "api.stripe.com@evil.example",
                "connector_userinfo_in_url",
            ),
            (
                "api.stripe.com",
                "evil.example@api.stripe.com",
                "connector_userinfo_in_url",
            ),
            // Ports.
            (
                "api.stripe.com",
                "api.stripe.com:8443",
                "connector_non_default_port",
            ),
            (
                "api.stripe.com",
                "api.stripe.com:",
                "connector_non_default_port",
            ),
            (
                "api.stripe.com",
                "api.stripe.com:0443",
                "connector_non_default_port",
            ),
            // Characters URL parsers disagree about, IP literals, empties.
            (
                "api.stripe.com",
                "api.stripe.com\\.evil.example",
                "connector_malformed_host",
            ),
            (
                "api.stripe.com",
                "api.stripe.com/",
                "connector_malformed_host",
            ),
            (
                "api.stripe.com",
                "api.stripe.com%2eevil.example",
                "connector_malformed_host",
            ),
            (
                "api.stripe.com",
                "api.stripe.com\r\nX: y",
                "connector_malformed_host",
            ),
            (
                "api.stripe.com",
                "api.stripe.com evil.example",
                "connector_malformed_host",
            ),
            ("1.2.3.4", "1.2.3.4", "connector_malformed_host"),
            ("[::1]", "[::1]", "connector_malformed_host"),
            ("", "", "connector_malformed_host"),
            (
                "api..stripe.com",
                "api..stripe.com",
                "connector_malformed_host",
            ),
            ("*.stripe.com", "*.stripe.com", "connector_malformed_host"),
        ];
        for (sni, host, expected) in cases {
            let refusal = destination_refusal(send(&mut relay, &host_only(sni, host), &headers));
            assert_eq!(
                refusal.id(),
                expected,
                "SNI {sni:?} Host {host:?}: {refusal}"
            );
        }
        assert_eq!(
            relay.lend_count(),
            lends_after_controls,
            "no refusal may read the credential"
        );
    }

    #[test]
    fn a_policy_obeys_the_manifest_host_rule() {
        let ok = |list: &[&str]| ConnectorEgressPolicy::new("stripe", &hosts(list), &[]);
        assert!(ok(&["api.stripe.com", "files.stripe.com"]).is_ok());
        // Duplicates collapse rather than widening anything.
        assert_eq!(
            ok(&["api.stripe.com", "api.stripe.com"]).unwrap().hosts().len(),
            1
        );
        for bad in [
            "*.stripe.com",
            "API.stripe.com",
            "https://api.stripe.com",
            "api.stripe.com/v1",
            "api.stripe.com:443",
            "user@api.stripe.com",
            "api.stripe.com.",
            ".api.stripe.com",
            "api..stripe.com",
            "stripe",
            "1.2.3.4",
            "-api.stripe.com",
            "api-.stripe.com",
            "\u{0430}pi.stripe.com",
            "api_stripe.com",
            "",
        ] {
            let err = ok(&[bad]).expect_err(bad);
            assert_eq!(err.id(), "connector_policy_invalid_host", "{bad}: {err}");
        }
        assert_eq!(ok(&[]).unwrap_err().id(), "connector_policy_no_hosts");
        let many: Vec<String> =
            (0..=MAX_CONNECTOR_HOSTS).map(|i| format!("h{i}.example.com")).collect();
        assert_eq!(
            ConnectorEgressPolicy::new("stripe", &many, &[]).unwrap_err().id(),
            "connector_policy_too_many_hosts"
        );
        // The service name is a placeholder component.
        for bad in [
            "",
            "a:b",
            "a b",
            "a.b",
            &"x".repeat(MAX_REF_COMPONENT_LEN + 1),
        ] {
            assert_eq!(
                ConnectorEgressPolicy::new(bad, &hosts(&["api.stripe.com"]), &[])
                    .unwrap_err()
                    .id(),
                "connector_policy_invalid_service"
            );
        }
        // The exact-length boundary is accepted.
        assert!(
            ConnectorEgressPolicy::new(
                &"x".repeat(MAX_REF_COMPONENT_LEN),
                &hosts(&["a.example.com"]),
                &[]
            )
            .is_ok()
        );
        // Intersection keeps only hosts both sides declared, and never empties silently.
        let policy = ok(&["api.stripe.com", "files.stripe.com"]).unwrap();
        let narrowed = policy
            .intersect_hosts(&hosts(&["files.stripe.com", "other.example.com"]))
            .unwrap();
        assert_eq!(narrowed.hosts(), ["files.stripe.com".to_string()]);
        assert_eq!(
            policy.intersect_hosts(&hosts(&["other.example.com"])).unwrap_err().id(),
            "connector_policy_no_hosts"
        );
    }

    fn released_to(host: &str) -> ConnectorDestination {
        let policy = ConnectorEgressPolicy::new("stripe", &hosts(&[host]), &[]).unwrap();
        validate_connector_destination(&policy, &ObservedEgress::to(host)).unwrap()
    }

    #[test]
    fn redirects_may_not_leave_the_host_the_credential_was_released_to() {
        let from = released_to("api.stripe.com");
        // Allowed: relative references and the same host in any case / with port 443.
        for location in [
            "/v1/charges?page=2",
            "v1/charges",
            "?page=2",
            "#frag",
            "https://api.stripe.com/v1/other",
            "HTTPS://API.STRIPE.COM/v1",
            "https://api.stripe.com:443/v1",
            "//api.stripe.com/v1",
            "/redirect?next=https://evil.example/",
        ] {
            check_connector_redirect(&from, location)
                .unwrap_or_else(|e| panic!("{location} must be followed: {e}"));
        }
        // Refused, each with the id that names why.
        let cases: Vec<(&str, &str)> = vec![
            (
                "https://evil.example/",
                "connector_redirect_leaves_destination",
            ),
            ("//evil.example/", "connector_redirect_leaves_destination"),
            (
                "https://files.stripe.com/",
                "connector_redirect_leaves_destination",
            ),
            (
                "https://api.stripe.com.evil.example/",
                "connector_redirect_leaves_destination",
            ),
            ("https://api.stripe.com:8443/", "connector_non_default_port"),
            ("http://api.stripe.com/", "connector_scheme_not_https"),
            ("ftp://api.stripe.com/", "connector_scheme_not_https"),
            ("https:evil.example", "connector_scheme_not_https"),
            ("javascript:alert(1)", "connector_scheme_not_https"),
            (
                "https://api.stripe.com@evil.example/",
                "connector_userinfo_in_url",
            ),
            (
                "https://evil.example@api.stripe.com/",
                "connector_userinfo_in_url",
            ),
            (
                "https://api.stripe.com\\@evil.example/",
                "connector_malformed_url",
            ),
            (
                "https://api.stripe.com\\.evil.example/",
                "connector_malformed_url",
            ),
            (
                "https://api.stripe.com\t.evil.example/",
                "connector_malformed_url",
            ),
            (
                "https://api.stripe.com\n.evil.example/",
                "connector_malformed_url",
            ),
            ("https://api.stripe.com /", "connector_malformed_url"),
            ("https://\u{0430}pi.stripe.com/", "connector_malformed_url"),
            ("https://api.stripe.com./", "connector_trailing_dot"),
            ("https://1.2.3.4/", "connector_malformed_host"),
        ];
        for (location, expected) in cases {
            let refusal = check_connector_redirect(&from, location).expect_err(location);
            assert_eq!(refusal.id(), expected, "{location:?}: {refusal}");
        }
        // An absurdly long Location is refused before it is parsed.
        let long = format!("/{}", "a".repeat(MAX_PATH_LEN + MAX_HOST_LEN + 16));
        assert_eq!(
            check_connector_redirect(&from, &long).unwrap_err().id(),
            "connector_malformed_url"
        );
    }

    #[test]
    fn a_redirect_chain_is_judged_against_the_origin_not_the_previous_hop() {
        let from = released_to("api.stripe.com");
        let at_bound: Vec<&str> = vec!["/a"; crate::redirect::MAX_REDIRECT_HOPS];
        check_connector_redirect_chain(&from, &at_bound).expect("a chain at the bound is followed");
        let over: Vec<&str> = vec!["/a"; crate::redirect::MAX_REDIRECT_HOPS + 1];
        assert_eq!(
            check_connector_redirect_chain(&from, &over).unwrap_err(),
            ConnectorRefusal::RedirectChainTooLong {
                hops: crate::redirect::MAX_REDIRECT_HOPS + 1
            }
        );
        // Every hop is compared with the origin: a second hop that leaves is caught
        // although the first stayed.
        assert_eq!(
            check_connector_redirect_chain(&from, &["/ok", "https://evil.example/"])
                .unwrap_err()
                .id(),
            "connector_redirect_leaves_destination"
        );
    }

    #[test]
    fn every_connector_refusal_has_a_unique_stable_id() {
        let shapes = ConnectorRefusal::all_shapes();
        let mut ids: Vec<&str> = shapes.iter().map(ConnectorRefusal::id).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before, "ids must be unique");
        assert_eq!(before, 15);
        for shape in &shapes {
            assert!(shape.to_string().starts_with(shape.id()), "{shape}");
        }
    }
}
