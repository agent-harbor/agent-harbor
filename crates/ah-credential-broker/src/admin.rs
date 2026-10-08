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
//! - The introspection handlers live in a private module gated on `#[cfg(test)]`
//!   **alone**. `cfg(test)` is set only when rustc compiles this crate's own unit
//!   test harness (`rustc --test`); it is never set on a library a dependent links,
//!   and no cargo feature, profile or downstream crate can set it on this one.
//! - The crate declares **no cargo features**, so there is no knob a release build
//!   could turn on. An earlier design gated the handlers on an
//!   `insecure-debug-endpoints` feature and made enabling it outside `cfg(test)` a
//!   `compile_error!`. That was a knob plus a tripwire, and the tripwire also fired
//!   on every `cargo clippy --all-features` run of the workspace lint gate, which
//!   cannot build a non-test library with a feature that refuses to compile. Removing
//!   the knob leaves nothing for the tripwire to guard.
//!
//! That is measured rather than asserted by two tests in this module, both reading
//! the shipped files rather than restating them: the crate manifest declares no
//! feature, and the only attribute on the debug module is `#[cfg(test)]`. A third
//! test exercises the surface, so the guard is guarding something real.

use std::fmt;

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

/// The debug surface, which exists only in this crate's unit-test build.
///
/// It is compiled at all so the assertion "these names do not route" has something
/// to be an assertion *about* — a name nobody ever implemented a handler for is a
/// straw man, and the census's rule is that a pre-empter absent from the table is an
/// unexamined pre-empter.
///
/// The gate is `#[cfg(test)]` and nothing else, and the module is private, so it is
/// unreachable from any other crate even in a test build of that crate. Do not add a
/// cargo feature, a `cfg_attr`, or an `any(test, ...)` arm here: each would put a
/// knob back on a surface whose guarantee is that it has none. The test
/// `the_debug_surface_is_gated_on_cfg_test_alone` reads this declaration.
#[cfg(test)]
mod debug_surface {
    /// What a debug handler would have returned. Deliberately shaped like the thing
    /// the milestone forbids, so the gate above is guarding something real.
    pub(super) fn dump_environment() -> Vec<(String, String)> {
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

    /// The positive control for the two gate tests below: the debug surface exists
    /// in this build and returns exactly what the milestone forbids a production
    /// endpoint from returning, and its wire name is one of the names that does not
    /// route. Without this, the gate tests could be guarding an empty module.
    #[test]
    fn the_debug_surface_exists_in_a_test_build_and_is_the_forbidden_shape() {
        let dumped = debug_surface::dump_environment();
        assert_eq!(
            dumped.len(),
            std::env::vars().count(),
            "the debug surface must return the whole process environment"
        );
        assert!(DEBUG_OPERATION_NAMES.contains(&"dump-env"));
        assert_eq!(BrokerOperation::from_wire("dump-env"), None);
    }

    /// The crate declares no cargo feature, so no build — release, `--all-features`
    /// or a dependent's — can switch anything in it on.
    ///
    /// Read from the shipped manifest, not restated. Cargo derives an implicit
    /// feature from every `optional = true` dependency
    /// (<https://doc.rust-lang.org/cargo/reference/features.html#optional-dependencies>),
    /// so those are refused too: an optional dependency is a feature by another name.
    #[test]
    fn the_crate_declares_no_cargo_feature() {
        let manifest_path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let text = std::fs::read_to_string(manifest_path)
            .unwrap_or_else(|e| panic!("reading {manifest_path}: {e}"));
        let manifest: toml::Table =
            toml::from_str(&text).unwrap_or_else(|e| panic!("parsing {manifest_path}: {e}"));

        assert!(
            !manifest.contains_key("features"),
            "{manifest_path} declares a [features] table; the debug surface's guarantee \
             is that this crate has no knob a release build can set"
        );

        // Every dependency table, including `[target.'cfg(..)'.*]` ones.
        let mut tables: Vec<(String, &toml::Table)> = Vec::new();
        for key in ["dependencies", "build-dependencies", "dev-dependencies"] {
            if let Some(t) = manifest.get(key).and_then(toml::Value::as_table) {
                tables.push((key.to_owned(), t));
            }
        }
        if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
            for (cfg, body) in targets {
                for key in ["dependencies", "build-dependencies", "dev-dependencies"] {
                    if let Some(t) = body.get(key).and_then(toml::Value::as_table) {
                        tables.push((format!("target.{cfg}.{key}"), t));
                    }
                }
            }
        }
        // Positive control: the walk found the `[dependencies]` table this crate is
        // known to have, so an empty result below is not a parser that saw nothing.
        assert!(
            tables.iter().any(|(name, t)| name == "dependencies" && t.contains_key("libc")),
            "the manifest walk did not find [dependencies].libc"
        );
        for (table, deps) in &tables {
            for (dep, spec) in *deps {
                let optional = spec.get("optional").and_then(toml::Value::as_bool).unwrap_or(false);
                assert!(
                    !optional,
                    "[{table}].{dep} is optional, which cargo turns into a feature"
                );
            }
        }
    }

    /// The debug module's only gate is `#[cfg(test)]`, and it is private.
    ///
    /// `cfg(test)` is set by `rustc --test` for this crate's own unit-test harness and
    /// for nothing else: it is not set on the library that integration tests,
    /// binaries or dependent crates link, whatever features they enable. So this
    /// test, plus the manifest test above, is the whole guarantee — read from the
    /// shipped source rather than restated.
    #[test]
    fn the_debug_surface_is_gated_on_cfg_test_alone() {
        let source = include_str!("admin.rs");
        let lines: Vec<&str> = source.lines().collect();
        // Any declaration of the module, public or not, matched on the trimmed line
        // so this test's own string literals (which sit inside quotes) never match.
        let declarations: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                let t = l.trim_start();
                let t = t.strip_prefix("pub ").unwrap_or(t);
                let t = t.strip_prefix("pub(crate) ").unwrap_or(t);
                t.starts_with("mod debug_surface")
            })
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            declarations.len(),
            1,
            "expected exactly one `mod debug_surface` declaration, found {declarations:?}"
        );
        let decl = declarations[0];
        assert_eq!(
            lines[decl], "mod debug_surface {",
            "the debug module must be private and declared at the top level of admin.rs"
        );

        // The attributes directly above the declaration, up to its doc comment.
        let attributes: Vec<&str> = lines[..decl]
            .iter()
            .rev()
            .map(|l| l.trim())
            .take_while(|l| l.starts_with("#[") || l.starts_with("#!["))
            .collect();
        assert_eq!(
            attributes,
            vec!["#[cfg(test)]"],
            "the debug module must be gated on #[cfg(test)] and nothing else"
        );
        // A `cfg_attr` anywhere in the file could re-gate it, so none is allowed.
        assert!(
            !lines.iter().any(|l| l.trim_start().starts_with("#[cfg_attr")),
            "admin.rs must not use cfg_attr"
        );
    }
}
