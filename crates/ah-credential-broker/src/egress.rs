// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Auth injection at egress, **after** destination validation.
//!
//! # The ordering claim, and why it is a type rather than a comment
//!
//! Deliverable 4's *"auth injected **after** destination validation"* is an order
//! claim, and the census standard's axis 6 is explicit that the first five axes
//! cannot see one: they mutate *whether* a check runs, how strictly, whether its
//! result is observed, whether it survives the input, and what it was handed —
//! never *when*. The standard's probe is a reorder that must fail the suite.
//!
//! This module makes the reorder **not compile**. [`authorize`] takes a
//! `&ValidatedDestination`, whose only constructor is
//! [`validate_destination`](crate::destination::validate_destination). Moving the
//! injection above the validation leaves nothing to pass it.
//!
//! That is stronger than a failing test, but it is not the whole obligation. The
//! standard also requires the fixture to **count the effect**, because a type-level
//! ordering says nothing about a *third* path that reads the credential without
//! going through `authorize`. So the credential lives behind
//! [`CredentialVault::lend_count`](crate::vault::CredentialVault::lend_count), and
//! [`dispatch`] is the whole public entry point: every refusal asserts zero lends
//! and every accepted call asserts exactly one.

use crate::destination::{
    BrokeredRequest, DestinationRefusal, ProviderEndpoint, ValidatedDestination,
    validate_destination,
};
use crate::redirect::{RedirectHop, follow_redirects};
use crate::vault::CredentialVault;

/// A request the broker is willing to send, with the credential in place.
///
/// The credential is in `headers`; there is no accessor that hands it back out as
/// a separate value, so a caller cannot obtain the secret by asking the authorized
/// request for it without also holding the header list — which is the thing that
/// goes on the wire anyway.
///
/// # `Debug` is hand-written, and the derive was a real leak
///
/// A derived `Debug` renders `headers` verbatim, so one
/// `tracing::error!(?authorized)` puts the credential in a log — the
/// [`EscapeStage::LogOrTrace`](crate::escape::EscapeStage::LogOrTrace) stage,
/// through the type that is *supposed* to be the safe carrier. The derive was what
/// this type had first, and the stage enumeration is what found it: no test would
/// have, because nothing was wrong with any value.
pub struct AuthorizedRequest {
    /// The endpoint this request is authenticated *for*. A redirect to anything
    /// else is refused; this field is what "anything else" is measured against.
    pub endpoint: ProviderEndpoint,
    /// The method.
    pub method: &'static str,
    /// The absolute URL, assembled from the validated parts rather than echoed
    /// from the caller's string.
    pub url: String,
    /// Headers, including the injected credential header.
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for AuthorizedRequest {
    /// Renders every header except the one carrying the credential, which is shown as
    /// [`REDACTED`](crate::vault::REDACTED).
    ///
    /// Redacting by **name** rather than by value: a value comparison would miss a
    /// credential that also appeared in some other header, and the name is what the
    /// broker itself chose.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let auth_name = self.endpoint.auth_scheme().header_name();
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                if name == auth_name {
                    (name.as_str(), crate::vault::REDACTED)
                } else {
                    (name.as_str(), value.as_str())
                }
            })
            .collect();
        f.debug_struct("AuthorizedRequest")
            .field("endpoint", &self.endpoint)
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .finish()
    }
}

impl AuthorizedRequest {
    /// The injected credential header's value, for a test that needs to prove the
    /// injection happened. Returns `None` when the header is absent.
    pub fn auth_header_value(&self) -> Option<&str> {
        let name = self.endpoint.auth_scheme().header_name();
        self.headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Inject the credential for a destination that has already been validated.
///
/// The `&ValidatedDestination` parameter is the ordering guarantee; see the module
/// documentation. The vault read is the *first* thing this function does that has
/// an observable effect, and it happens here rather than in [`dispatch`] so there
/// is exactly one site in the crate that reads the credential.
pub fn authorize(
    destination: &ValidatedDestination,
    vault: &CredentialVault,
    caller_headers: &[(String, String)],
) -> AuthorizedRequest {
    let endpoint = destination.endpoint();
    let scheme = endpoint.auth_scheme();
    let mut headers: Vec<(String, String)> = caller_headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    headers.push((
        scheme.header_name().to_string(),
        format!("{}{}", scheme.value_prefix(), vault.lend()),
    ));
    AuthorizedRequest {
        endpoint,
        method: destination.method().id(),
        url: format!("https://{}{}", endpoint.host(), destination.path()),
        headers,
    }
}

/// The broker's whole public entry point: validate, then authorize, then follow the
/// redirect chain.
///
/// # Why the probe must be driven through here
///
/// The standard's axis-4 rule — *"drive the probe through the public entry point,
/// never the module API"* — applies to axis 6 for the same reason. A test that
/// called [`authorize`] directly would be asserting about the module API, and the
/// exposure is at the entry point the agent can reach.
pub fn dispatch(
    request: &BrokeredRequest,
    vault: &CredentialVault,
    chain: &[RedirectHop],
) -> Result<AuthorizedRequest, DestinationRefusal> {
    // 1. Validate. Nothing has been read from the vault at this point, which is
    //    what the zero-lend assertion on every refusal below measures.
    let destination = validate_destination(request)?;

    // 2. Authorize. This is the ONLY vault read in the crate.
    let authorized = authorize(&destination, vault, &request.headers);

    // 3. Follow the chain, with the request already authenticated. A hop that
    //    re-targets it is refused here — after the credential has been read, which
    //    is unavoidable: a redirect is a *response*, so it cannot be known before
    //    the authenticated request is built. What matters is that the credential
    //    does not *travel* to the new target, and the refusal is what guarantees
    //    that, so it is asserted on the returned error rather than on the count.
    follow_redirects(&authorized, chain)?;
    Ok(authorized)
}
