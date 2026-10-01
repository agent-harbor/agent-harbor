// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redirects, as a **chain**.
//!
//! Deliverable 4's last clause: *"any redirect that would re-target an
//! authenticated request"* is refused. The classic bug is auth-follows-the-redirect,
//! and the classic *test* bug is checking one hop: a single hop back to the same
//! host reads as safe, and hop two is where the attacker's host appears. So the
//! broker walks the whole chain and every hop is validated against the endpoint the
//! request was authenticated **for** — not against its predecessor, which is how a
//! chain launders itself one hop at a time.

use crate::destination::{
    BrokeredRequest, DestinationRefusal, ProviderEndpoint, normalize_host, path_is_allowlisted,
    path_is_normalized,
};
use crate::egress::AuthorizedRequest;

/// The most hops the broker will follow.
///
/// Small on purpose: a provider API that needs more than two redirects for an
/// inference call is not a shape this broker is for, and a generous bound is a
/// request-amplification primitive. The fixtures sit **exactly at** the bound and
/// **exactly one past** it, assembled from this constant so they cannot drift —
/// the census's numeric-degrade axis is `N` → `N ± 1` and `>` ↔ `>=`, and a
/// literal somebody computed once with a comment nobody re-checked is the tell
/// that a bound is untested.
pub const MAX_REDIRECT_HOPS: usize = 2;

/// One hop of a redirect chain, as the `Location` header names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RedirectHop {
    /// The host the hop points at.
    pub host: String,
    /// The path the hop points at.
    pub path: String,
}

impl RedirectHop {
    /// A hop, for a fixture.
    pub fn new(host: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            path: path.into(),
        }
    }

    /// A same-endpoint, same-path-family hop — the shape that must be **accepted**,
    /// so that "every redirect is refused" is not what the refusal fixtures are
    /// actually measuring.
    pub fn within(endpoint: ProviderEndpoint) -> Self {
        Self::new(endpoint.host(), endpoint.path_prefixes()[0])
    }
}

/// Walk a redirect chain for an already-authenticated request.
///
/// Every hop is compared against `authorized.endpoint` — the endpoint the
/// credential was injected *for* — rather than against the previous hop. Comparing
/// against the predecessor is what lets a chain walk from the provider to an
/// attacker one "same-origin" step at a time.
pub fn follow_redirects(
    authorized: &AuthorizedRequest,
    chain: &[RedirectHop],
) -> Result<(), DestinationRefusal> {
    // The bound is on the number of hops, checked BEFORE any hop is examined: a
    // chain that is both too long and re-targeting must report the length, because
    // the length is the resource bound and the re-target is a property of one hop
    // that the broker should not have been walking in the first place.
    if chain.len() > MAX_REDIRECT_HOPS {
        return Err(DestinationRefusal::RedirectChainTooLong { hops: chain.len() });
    }
    for hop in chain {
        let host = normalize_host(&hop.host);
        let same_endpoint = ProviderEndpoint::from_host(&host) == Some(authorized.endpoint);
        let allowlisted_path = path_is_normalized(&hop.path)
            && path_is_allowlisted(&hop.path, authorized.endpoint.path_prefixes());
        if !(same_endpoint && allowlisted_path) {
            return Err(DestinationRefusal::RedirectRetargetsAuthenticatedRequest {
                from: authorized.endpoint.id(),
                to: format!("https://{host}{}", hop.path),
            });
        }
    }
    Ok(())
}

/// The request a hop would produce, for a caller that wants to re-validate it from
/// scratch rather than trust [`follow_redirects`].
///
/// Exists because the broker's *own* validation is the thing under test, and a
/// second formulation of "is this hop acceptable" — build the request the hop
/// describes and run it through
/// [`validate_destination`](crate::destination::validate_destination) — is a check
/// of the first from a different direction. Expressing the expectation a second way
/// rather than calling the same function twice is what makes a disagreement
/// visible.
pub fn request_for_hop(hop: &RedirectHop) -> BrokeredRequest {
    BrokeredRequest {
        method: "GET".to_string(),
        scheme: "https".to_string(),
        host: hop.host.clone(),
        port: None,
        userinfo: false,
        path: hop.path.clone(),
        headers: Vec::new(),
    }
}
