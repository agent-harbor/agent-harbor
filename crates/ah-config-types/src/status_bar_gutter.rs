// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `tui.status-bar.gutter`: the blank columns at the two ends of the session
//! viewer's status row in the native views
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ5, § Configuration).
//!
//! ```toml
//! [tui.status-bar]
//! gutter = "auto"     # the default: measured from the agent's own screen
//! gutter = 2          # two blank columns at both ends
//! gutter = [0, 1]     # none at the left end, one at the right
//! ```
//!
//! # Self-contained on purpose
//!
//! `config-core`'s build script renders `specs/config.schema.expected.json`
//! from a mirror of `SchemaRoot` and cannot depend on this crate; it includes
//! **this file** by path, as it does `plugin_host.rs`, so the checked-in
//! schema is generated from the same declaration as the runtime type. Keep it
//! dependent on `serde` and `schemars` only, and free of `crate::` paths.

use serde::{Deserialize, Serialize};

/// The widest gutter `tui.status-bar.gutter` may set, in columns: the bound
/// of the measured gutter too (SVSB-AREQ5).
pub const MAX_STATUS_BAR_GUTTER: u8 = 4;

/// `tui.status-bar.gutter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum StatusBarGutter {
    /// `"auto"` (the default): measured from the third-party agent's own
    /// screen.
    Auto(StatusBarGutterAuto),
    /// The same number of blank columns at both ends, 0 to 4.
    Both(GutterColumns),
    /// `[<left>, <right>]`: the blank columns at the left and at the right
    /// end, each 0 to 4.
    Sides([GutterColumns; 2]),
}

/// `"auto"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StatusBarGutterAuto {
    Auto,
}

/// A gutter's width in blank columns, 0 to [`MAX_STATUS_BAR_GUTTER`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct GutterColumns(u8);

/// An integer from 0 to [`MAX_STATUS_BAR_GUTTER`], inlined where it is used.
/// Written by hand because `schemars` 0.8 ignores a `range` on a newtype's
/// field.
impl schemars::JsonSchema for GutterColumns {
    fn schema_name() -> String {
        "GutterColumns".to_string()
    }

    fn is_referenceable() -> bool {
        false
    }

    fn json_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut schema = <u8 as schemars::JsonSchema>::json_schema(generator).into_object();
        schema.number().minimum = Some(0.0);
        schema.number().maximum = Some(f64::from(MAX_STATUS_BAR_GUTTER));
        schema.into()
    }
}

impl GutterColumns {
    /// `columns` when it is at most [`MAX_STATUS_BAR_GUTTER`].
    pub fn new(columns: u8) -> Option<Self> {
        (columns <= MAX_STATUS_BAR_GUTTER).then_some(Self(columns))
    }

    /// The width in columns.
    pub fn get(self) -> u8 {
        self.0
    }
}

impl<'de> Deserialize<'de> for GutterColumns {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let columns = u8::deserialize(deserializer)?;
        Self::new(columns).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "a status-row gutter is 0 to {MAX_STATUS_BAR_GUTTER} columns, not {columns}"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The schema's bounds are 0 and [`MAX_STATUS_BAR_GUTTER`].
    #[test]
    fn the_schema_bound_is_the_maximum() {
        let schema = serde_json::to_value(schemars::schema_for!(GutterColumns)).expect("json");
        assert_eq!(
            schema["maximum"].as_f64(),
            Some(f64::from(MAX_STATUS_BAR_GUTTER))
        );
        assert_eq!(schema["minimum"].as_f64(), Some(0.0));
    }

    /// Every accepted shape deserializes, and a width over the maximum does
    /// not.
    #[test]
    fn the_three_shapes_deserialize_and_the_bound_holds() {
        let parse = |value: serde_json::Value| serde_json::from_value::<StatusBarGutter>(value);
        assert_eq!(
            parse(serde_json::json!("auto")).unwrap(),
            StatusBarGutter::Auto(StatusBarGutterAuto::Auto)
        );
        assert_eq!(
            parse(serde_json::json!(4)).unwrap(),
            StatusBarGutter::Both(GutterColumns(4))
        );
        assert_eq!(
            parse(serde_json::json!([0, 1])).unwrap(),
            StatusBarGutter::Sides([GutterColumns(0), GutterColumns(1)])
        );
        for rejected in [
            serde_json::json!(5),
            serde_json::json!(-1),
            serde_json::json!("wide"),
            serde_json::json!([1]),
            serde_json::json!([1, 2, 3]),
            serde_json::json!([0, 5]),
        ] {
            assert!(parse(rejected.clone()).is_err(), "{rejected}");
        }
    }
}
