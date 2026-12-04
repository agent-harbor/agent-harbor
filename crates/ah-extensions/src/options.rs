// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX13 — per-task `--with` option overrides.** The shared parser for the CLI
//! `--with <name>[@version][:key=value[,key=value…]]` selector, mirroring the
//! structured [`ExtensionsWithEntry`](../../ah_rest_api_contract) REST selector: a
//! per-task Extension addition that MAY carry an inline option-override map layered
//! over the resolved scope options for that one task (EX12 override layering).
//!
//! It lives in `ah_extensions` so the CLI launch path and the `ah extensions options`
//! resolve view share one definition of the selector grammar; the REST server
//! consumes the equivalent structured `ExtensionsRequest.with` selector directly.

use std::collections::BTreeMap;

/// One parsed `--with` selector: the `name[@version]` reference and its inline
/// per-task option overrides (`key → value`, empty when none were given).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithSelector {
    /// The `name[@version]` reference the resolver's `--with` list consumes.
    pub reference: String,
    /// The inline per-task option overrides, `key → value`.
    pub options: BTreeMap<String, String>,
}

impl WithSelector {
    /// The bare Extension name (reference with any `@version` suffix stripped).
    pub fn name(&self) -> &str {
        self.reference.split('@').next().unwrap_or(&self.reference)
    }
}

/// Parse a `--with` selector: `name[@version][:key=value[,key=value…]]`.
///
/// The reference (everything before the first `:`) is a bare `name` or
/// `name@version`. The optional suffix after the first `:` is a comma-separated
/// list of `key=value` per-task option overrides. A malformed override segment
/// (no `=`, or an empty key) is a reported error rather than a silent drop.
///
/// # Examples
/// - `figma-wireframing` → reference `figma-wireframing`, no options.
/// - `repo-stats@1.2.0` → reference `repo-stats@1.2.0`, no options.
/// - `repo-stats:window=30d,unit=days` → reference `repo-stats`, two overrides.
pub fn parse_with_selector(input: &str) -> Result<WithSelector, String> {
    let (reference, rest) = match input.split_once(':') {
        Some((reference, rest)) => (reference.trim(), Some(rest)),
        None => (input.trim(), None),
    };
    if reference.is_empty() {
        return Err(format!(
            "invalid --with selector '{input}': empty Extension name"
        ));
    }

    let mut options = BTreeMap::new();
    if let Some(rest) = rest {
        for segment in rest.split(',') {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let (key, value) = segment.split_once('=').ok_or_else(|| {
                format!(
                    "invalid --with option override '{segment}' in '{input}': expected key=value"
                )
            })?;
            let key = key.trim();
            if key.is_empty() {
                return Err(format!(
                    "invalid --with option override '{segment}' in '{input}': empty option key"
                ));
            }
            options.insert(key.to_string(), value.trim().to_string());
        }
    }

    Ok(WithSelector {
        reference: reference.to_string(),
        options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_name() {
        let sel = parse_with_selector("figma-wireframing").unwrap();
        assert_eq!(sel.reference, "figma-wireframing");
        assert!(sel.options.is_empty());
        assert_eq!(sel.name(), "figma-wireframing");
    }

    #[test]
    fn parses_name_at_version() {
        let sel = parse_with_selector("repo-stats@1.2.0").unwrap();
        assert_eq!(sel.reference, "repo-stats@1.2.0");
        assert_eq!(sel.name(), "repo-stats");
        assert!(sel.options.is_empty());
    }

    #[test]
    fn parses_inline_option_overrides() {
        let sel = parse_with_selector("repo-stats:window=30d,unit=days").unwrap();
        assert_eq!(sel.reference, "repo-stats");
        assert_eq!(sel.options.get("window").map(String::as_str), Some("30d"));
        assert_eq!(sel.options.get("unit").map(String::as_str), Some("days"));
    }

    #[test]
    fn parses_version_and_options() {
        let sel = parse_with_selector("repo-stats@2.0.0:window=7d").unwrap();
        assert_eq!(sel.reference, "repo-stats@2.0.0");
        assert_eq!(sel.name(), "repo-stats");
        assert_eq!(sel.options.get("window").map(String::as_str), Some("7d"));
    }

    #[test]
    fn rejects_malformed_override() {
        assert!(parse_with_selector("repo-stats:window").is_err());
        assert!(parse_with_selector(":window=30d").is_err());
        assert!(parse_with_selector("repo-stats:=30d").is_err());
    }
}
