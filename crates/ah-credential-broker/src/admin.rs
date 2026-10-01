// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker's operation surface, and why it has **no debug endpoints in
//! production**.
//!
//! TPWI M18 deliverable 5, first clause.
//!
//! # Why this is not a flag
//!
//! "No debug endpoints in production" is a **reachability** claim, not a value
//! check. A `if !config.debug_endpoints { return 404 }` is one `if` away from
//! reachable, the `if` is deletable (census axis 1), and the census's own rule is to
//! *prefer a design a mutation cannot express over one a test happens to notice*.
//!
//! So the debug surface is not disabled — it does not **exist** in a production
//! build:
//!
//! - [`BrokerOperation`] is the closed set of operations the router dispatches, and
//!   its `match` is exhaustive with no wildcard arm. There is no debug variant.
//! - The introspection handlers live behind `#[cfg(feature = "insecure-debug-endpoints")]`.
//! - Enabling that feature outside a `cfg(test)` build is a **`compile_error!`**, so
//!   the shape "someone turned the debug feature on for a release" is a build
//!   failure rather than a runtime exposure.
//!
//! That last point is what makes this measurable rather than asserted:
//! `cargo check -p ah-credential-broker --features insecure-debug-endpoints` fails,
//! and the failure is the evidence.

use std::fmt;

// The reachability guard. `cfg(test)` is true for this crate's unit tests and for
// nothing a release build produces, so the debug surface below is reachable exactly
// where a test can reach it.
#[cfg(all(feature = "insecure-debug-endpoints", not(test)))]
compile_error!(
    "`insecure-debug-endpoints` exposes the broker's credential-adjacent \
     introspection surface and may only be enabled in a cfg(test) build. TPWI M18 \
     deliverable 5 requires no debug endpoints in production, and a feature flag a \
     release build can set is not that guarantee."
);

/// Every operation the broker's router dispatches.
///
/// Closed and exhaustive. A request naming anything else does not reach a handler —
/// it fails to parse, which is a different and stronger outcome than being refused
/// by a handler that exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BrokerOperation {
    /// Carry one normalized provider request and inject auth at egress.
    ForwardProviderRequest,
    /// Report liveness. Carries no credential-derived data — not the credential's
    /// length, not its fingerprint, not the provider account id.
    Health,
}

impl BrokerOperation {
    /// Every operation, in declaration order.
    pub const ALL: &'static [Self] = &[Self::ForwardProviderRequest, Self::Health];

    /// The wire name.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ForwardProviderRequest => "forward",
            Self::Health => "health",
        }
    }

    /// Parse a wire name. `None` for everything else — including every debug name
    /// this crate has ever had a handler for.
    pub fn from_wire(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|op| op.id() == name)
    }

    /// Whether the operation's response can contain any credential-derived value.
    ///
    /// Exhaustive, and every arm is `false`. The method exists so that adding an
    /// operation forces an answer: a wildcard arm returning `false` would let the
    /// next operation inherit a guarantee nobody checked.
    pub const fn response_may_contain_credential_derived_data(self) -> bool {
        match self {
            Self::ForwardProviderRequest => false,
            Self::Health => false,
        }
    }
}

impl fmt::Display for BrokerOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The names a build **would** expose if the debug surface were enabled.
///
/// Present in every build, as data, so a production test can assert that none of
/// them parses as a [`BrokerOperation`]. The list is the thing under test; the
/// handlers are what does not exist.
pub const DEBUG_OPERATION_NAMES: &[&str] = &[
    "dump-credential",
    "dump-memory",
    "dump-env",
    "pprof",
    "vars",
    "debug",
    "admin",
];

/// The debug surface, which exists only in a `cfg(test)` build.
///
/// It is compiled at all so the assertion "these names do not route" has something
/// to be an assertion *about* — a name nobody ever implemented a handler for is a
/// straw man, and the census's rule is that a pre-empter absent from the table is an
/// unexamined pre-empter.
#[cfg(feature = "insecure-debug-endpoints")]
pub mod debug_surface {
    /// What a debug handler would have returned. Deliberately shaped like the thing
    /// the milestone forbids, so the guard above is guarding something real.
    pub fn dump_environment() -> Vec<(String, String)> {
        std::env::vars().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operation_set_is_closed_and_round_trips() {
        assert_eq!(BrokerOperation::ALL.len(), 2);
        for op in BrokerOperation::ALL {
            assert_eq!(BrokerOperation::from_wire(op.id()), Some(*op));
            assert!(!op.response_may_contain_credential_derived_data());
        }
    }

    /// No debug name routes, and the positive control on the same axis is that a
    /// production name *does* — otherwise a parser that rejects everything would
    /// pass this.
    ///
    /// # The loop is driven from an INDEPENDENT list
    ///
    /// Census axis 3's first shape: *a constant the test loops over itself, so
    /// shrinking the constant shrinks the loop and deleting a member is invisible.*
    /// Emptying [`DEBUG_OPERATION_NAMES`] would make a sweep over it pass with zero
    /// iterations. So the expectation is transcribed here, by hand, and the shipped
    /// constant is compared **against** it as a set.
    #[test]
    fn no_debug_operation_name_routes_and_a_production_one_does() {
        let expected_debug_names: &[&str] = &[
            "dump-credential",
            "dump-memory",
            "dump-env",
            "pprof",
            "vars",
            "debug",
            "admin",
        ];
        assert_eq!(
            DEBUG_OPERATION_NAMES.len(),
            expected_debug_names.len(),
            "the shipped list and this test's independent transcription disagree"
        );
        let mut shipped = DEBUG_OPERATION_NAMES.to_vec();
        let mut expected = expected_debug_names.to_vec();
        shipped.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            shipped, expected,
            "the two transcriptions must be diffed as SETS, mechanically"
        );
        // The sweep is driven from the INDEPENDENT list, so emptying the shipped one
        // cannot empty the loop.
        for name in expected_debug_names {
            assert_eq!(
                BrokerOperation::from_wire(name),
                None,
                "{name} must not route to a handler"
            );
        }
        assert_eq!(
            BrokerOperation::from_wire("forward"),
            Some(BrokerOperation::ForwardProviderRequest)
        );
        // The mandatory shapes for an identity comparison, applied to the operation
        // name: an extension, a prefix, the empty string, and a case variant. The
        // case variant must be REFUSED here, because there is no normalization step
        // for a wire operation name.
        for near_miss in ["forwarding", "forwar", "", "Forward", "FORWARD", " forward"] {
            assert_eq!(
                BrokerOperation::from_wire(near_miss),
                None,
                "{near_miss:?} must not route"
            );
        }
    }
}
