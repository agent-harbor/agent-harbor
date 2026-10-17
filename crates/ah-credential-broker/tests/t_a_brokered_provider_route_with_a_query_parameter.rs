// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M20 residual 3** named verification test
//! `t_a_brokered_provider_route_with_a_query_parameter`, closed by **M26 unit 7**.
//!
//! # Which of the two resolutions shipped
//!
//! The residual offered two: build a validated query grammar for the relay, or
//! state the constraint so a provider added later is checked against it rather
//! than discovering it at a customer's first request. **The constraint was
//! stated**, in two places that cannot drift apart from the code:
//!
//! 1. `ProviderEndpoint::PATH_PREFIXES_ARE_QUERY_FREE` — a `const` assertion the
//!    `provider_endpoints!` macro emits per declared prefix. Adding
//!    `"/v1beta/models?key="` to a declaration **does not compile**. That is the
//!    half a test cannot carry, because a test can be deleted.
//! 2. This file — the half a `const` cannot carry, because "no `?` in the literal"
//!    is not the same claim as "this path is actually *accepted* with no query".
//!    Only driving each declared prefix through the real `validate_destination`
//!    settles the second, and that is what the sweep below does.
//!
//! # Why a grammar was NOT built
//!
//! `validate_destination` judges a **path**: `path_is_allowlisted` compares at a
//! segment boundary and `path_is_normalized` refuses percent-encoded separators.
//! A query string is neither, and `BrokeredRequest` has no query field at all, so
//! forwarding one would mean passing bytes to the provider that nothing in the
//! crate looked at. Every entry in `ProviderEndpoint::ALL` is addressable without
//! one — which the sweep here is what establishes — so the fail-closed choice is
//! available at no cost to any provider the build serves.
//!
//! # What this file does NOT claim
//!
//! It does not claim a query string is a security risk. The refusal is a
//! **limitation**, and recording it as a control would be the mirror of the defect
//! this unit exists to find: a disclosure that is wrong by being too alarming
//! mis-sets the next author's budget exactly as an understated one does.

// Unix only, and only because the library is: `ah_credential_broker` is
// `#![cfg(unix)]`, so the modules this file imports do not exist elsewhere.
#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_credential_broker::destination::{
    BrokeredRequest, ProviderEndpoint, path_is_allowlisted, path_is_normalized,
    validate_destination,
};
use ah_credential_broker::relay::{
    RELAY_TARGET_HOST_HEADER, RelayRefusal, brokered_request_from_relay,
};

/// The relay header the forward operation needs, by the crate's own spelling.
fn target_host_header(host: &str) -> Vec<(String, String)> {
    vec![(RELAY_TARGET_HOST_HEADER.to_string(), host.to_string())]
}

/// A counting allocator, because the ORDER of the query refusal is not
/// observable in any return value.
///
/// Axis 6 has failed repeatedly in this campaign for one reason: when two
/// orderings produce the same value, no assertion on that value can tell them
/// apart. `brokered_request_from_relay`'s query refusal is the function's **first
/// statement**, ahead of the per-header sweep that lowercases every name and
/// clones every value — and moving it below that sweep returns the
/// byte-identical `QueryStringNotPermitted`. "Refused before copying" and
/// "copied, then refused" are indistinguishable at the API boundary, so the
/// instrument has to be a RESOURCE.
struct Counting;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATED.fetch_add(new_size.saturating_sub(layout.size()), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTER: Counting = Counting;

#[test]
fn t_a_brokered_provider_route_with_a_query_parameter() {
    // ---- (0) THE COMPILE-TIME HALF, read so it is evaluated ----------------
    //
    // An associated `const` that nobody reads is not guaranteed to be
    // const-evaluated, which would make it the decorative check this unit exists
    // to remove. Reading it here is what arms it.
    ProviderEndpoint::assert_path_prefixes_are_query_free();

    // ---- (1) THE POSITIVE INVARIANT: every host is addressable QUERY-FREE --
    //
    // Driven through the real `validate_destination`, not by reading the literal:
    // a prefix with no `?` in it could still be refused for some other reason,
    // and then the endpoint would not in fact be addressable at all.
    let mut declared = 0usize;
    let mut addressable_hosts = 0usize;
    for endpoint in ProviderEndpoint::ALL {
        let mut query_free_paths = 0usize;
        for prefix in endpoint.path_prefixes() {
            declared += 1;
            assert!(
                !prefix.contains('?') && !prefix.contains('#'),
                "`{prefix}` is not addressable without a query; the `const` in (0) should have \
                 refused this at compile time, so this assertion firing means the const was \
                 removed"
            );
            assert!(
                path_is_normalized(prefix),
                "a declared prefix must itself be a normalized path, or it is not addressable"
            );
            assert!(
                path_is_allowlisted(prefix, endpoint.path_prefixes()),
                "a declared prefix must match its own endpoint exactly"
            );

            let mut request = BrokeredRequest::to(*endpoint);
            request.path = (*prefix).to_string();
            let validated = validate_destination(&request)
                .unwrap_or_else(|refusal| panic!("`{prefix}` must be addressable: {refusal}"));
            assert_eq!(validated.endpoint(), *endpoint);
            assert_eq!(validated.path(), *prefix);
            query_free_paths += 1;
        }
        assert!(
            query_free_paths >= 1,
            "`{}` must have at least one allowlisted path addressable with no query, or a \
             provider that needs one has been added and this build cannot serve it",
            endpoint.host()
        );
        addressable_hosts += 1;
    }
    // The sweep must not be vacuous: a `for` over an empty `ALL` satisfies every
    // assertion above. Both figures are asserted against independently
    // transcribed bare literals rather than against `ALL.len()`, which is the
    // quantity under test.
    assert_eq!(addressable_hosts, 4, "four provider endpoints are declared");
    assert_eq!(
        declared, 11,
        "eleven path prefixes are declared across them (3 + 3 + 2 + 3); if a provider or a \
         route was added, this count moves and the sweep above has been re-driven"
    );

    // ---- (2) THE REFUSAL, by its own id, at the relay ----------------------
    let refusal = brokered_request_from_relay(
        "POST",
        ProviderEndpoint::GoogleGenerativeLanguage.path_prefixes()[0],
        Some("key=secret"),
        &target_host_header(ProviderEndpoint::GoogleGenerativeLanguage.host()),
    )
    .expect_err("a relayed request carrying a query string is refused");
    assert_eq!(
        refusal.id(),
        "broker_relay_query_string_not_permitted",
        "the id is the audit record's key and is asserted by name, not by message: {refusal}"
    );
    assert!(
        matches!(refusal, RelayRefusal::QueryStringNotPermitted { .. }),
        "and by variant, so swapping the payload cannot pass: {refusal}"
    );

    // ---- (3) THE ONE-VARIABLE POSITIVE CONTROL -----------------------------
    //
    // Without this, (2) is satisfied by a relay that refuses every request. The
    // ONE variable is the query: same method, same path, same host, same headers.
    let accepted = brokered_request_from_relay(
        "POST",
        ProviderEndpoint::GoogleGenerativeLanguage.path_prefixes()[0],
        None,
        &target_host_header(ProviderEndpoint::GoogleGenerativeLanguage.host()),
    )
    .expect("the same request with no query is relayed");
    assert_eq!(
        accepted.path,
        ProviderEndpoint::GoogleGenerativeLanguage.path_prefixes()[0]
    );
    validate_destination(&accepted).expect("and the broker validates it");

    // And the EMPTY query, which is the shape that is not a query. `?` with
    // nothing after it is what a URL builder emits for an empty parameter map, so
    // refusing it would refuse a request that carries no query at all.
    let empty = brokered_request_from_relay(
        "POST",
        ProviderEndpoint::GoogleGenerativeLanguage.path_prefixes()[0],
        Some(""),
        &target_host_header(ProviderEndpoint::GoogleGenerativeLanguage.host()),
    )
    .expect("an empty query string is not a query string");
    assert_eq!(empty.path, accepted.path);

    // ---- (4) THE TWO SEAMS SHARE ONE SOURCE OF TRUTH -----------------------
    //
    // The proxy refuses a query before the agent's bytes leave the process and
    // the broker refuses one on arrival. That is the same refusal moved earlier,
    // not a second check with a second id — so the id the proxy quotes is read
    // from this enum rather than transcribed. Asserting that here is what stops
    // the two from drifting into two different audit codes for one cause.
    let from_enum = RelayRefusal::QueryStringNotPermitted {
        query: String::new(),
    }
    .id();
    assert_eq!(from_enum, refusal.id(), "one cause, one id");
}

/// The echoed query is bounded, because a refusal is not a reason to copy an
/// unbounded attacker string into an error value.
///
/// Both controls, adjacent across the bound: the longest query that is echoed
/// WHOLE, and the shortest one that is truncated. The cap is read from the crate
/// so the fixtures cannot separate from it, and the rendered length is then
/// checked against an independently transcribed bare literal so a mutation that
/// moves the cap cannot carry the controls with it.
#[test]
fn t_the_echoed_query_is_bounded_at_the_cap_and_one_past_it() {
    let cap = RelayRefusal::MAX_ECHOED_QUERY_LEN;
    assert_eq!(
        cap, 64,
        "transcribed independently of the constant it checks"
    );

    let at_cap = "k".repeat(cap);
    let one_past = "k".repeat(cap + 1);
    for (query, expect_ellipsis, label) in [
        (at_cap, false, "at the cap"),
        (one_past, true, "one past it"),
    ] {
        let refusal = brokered_request_from_relay(
            "POST",
            ProviderEndpoint::Anthropic.path_prefixes()[0],
            Some(&query),
            &target_host_header(ProviderEndpoint::Anthropic.host()),
        )
        .expect_err("a query string is refused whatever its length");
        let RelayRefusal::QueryStringNotPermitted { query: echoed } = &refusal else {
            panic!("{label}: the refusal must be the query one: {refusal}");
        };
        assert_eq!(
            echoed.contains('\u{2026}'),
            expect_ellipsis,
            "{label}: the ellipsis marks truncation and must appear only past the cap; echoed \
             {} characters",
            echoed.chars().count()
        );
        let expected = if expect_ellipsis { 65 } else { 64 };
        assert_eq!(
            echoed.chars().count(),
            expected,
            "{label}: the echoed query is capped at 64 characters plus the one-character \
             ellipsis when it truncated"
        );
    }
}

/// The query refusal happens BEFORE the per-header copying, measured as a
/// RESOURCE because both orders return the same refusal.
///
/// # What is predicted, and it is the effect rather than the error
///
/// A prediction naming the error would be unfalsifiable here: the error is
/// identical in both orders. So the prediction is the *effect* — a hostile
/// envelope (a 1 MiB query beside 64 headers each carrying a 4 KiB value, about
/// 256 KiB of header payload) must be refused having allocated on the order of
/// the echoed diagnostic and nothing resembling the header payload.
///
/// # O(1), not zero, and saying so is the point
///
/// The refusal itself builds the truncated echo — at most
/// `MAX_ECHOED_QUERY_LEN` characters plus an ellipsis — so the floor is a small
/// constant rather than nothing. Reporting it as zero would be rounding a
/// measurement toward the target.
///
/// # The positive control is not optional
///
/// "Few bytes on refusal" is also satisfied by a function that never copies
/// anything, so the same envelope **without** a query is measured too, and it
/// must allocate *substantially more* — that is what proves the header sweep is
/// real work the refusal is skipping.
#[test]
fn t_the_query_refusal_precedes_the_per_header_copying() {
    let query = "k".repeat(1024 * 1024);
    let value = "v".repeat(4096);
    let mut headers = target_host_header(ProviderEndpoint::Anthropic.host());
    for index in 0..64 {
        headers.push((format!("X-Pad-{index}"), value.clone()));
    }
    let path = ProviderEndpoint::Anthropic.path_prefixes()[0];

    // THE HOSTILE CALL. The counter is read immediately either side of the one
    // call, so nothing else in this test is inside the measurement.
    let before = ALLOCATED.load(Ordering::Relaxed);
    let refused = brokered_request_from_relay("POST", path, Some(&query), &headers);
    let hostile_bytes = ALLOCATED.load(Ordering::Relaxed) - before;
    let refusal = refused.expect_err("the hostile envelope is refused");
    assert_eq!(
        refusal.id(),
        "broker_relay_query_string_not_permitted",
        "{refusal}"
    );

    // THE POSITIVE CONTROL, one variable changed: the same envelope with no
    // query, which must do the per-header work.
    let before = ALLOCATED.load(Ordering::Relaxed);
    let accepted = brokered_request_from_relay("POST", path, None, &headers);
    let honest_bytes = ALLOCATED.load(Ordering::Relaxed) - before;
    let accepted = accepted.expect("the same envelope with no query is relayed");
    assert_eq!(
        accepted.headers.len(),
        64,
        "the sweep really did forward the padding headers"
    );

    // The bound is a RATIO against a measurement taken under the same
    // conditions, plus an absolute ceiling well under the header payload. An
    // absolute bound alone is the one that rots across machines; a ratio alone
    // cannot catch both orders allocating a lot.
    assert!(
        hostile_bytes < 4096,
        "the query refusal must precede the per-header copying: it allocated \
         {hostile_bytes} bytes, which is the order of the 256 KiB of header payload rather \
         than of the {cap}-character echoed diagnostic",
        cap = RelayRefusal::MAX_ECHOED_QUERY_LEN
    );
    assert!(
        honest_bytes > hostile_bytes * 8,
        "the control must show the header sweep is real work the refusal skips; refusal \
         {hostile_bytes} bytes vs accepted {honest_bytes} bytes. Without this gap, the \
         assertion above is satisfied by a function that copies nothing in either order"
    );
}
