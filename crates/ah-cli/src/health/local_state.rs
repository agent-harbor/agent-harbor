// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Local state** section of `ah health`: the build part.
//!
//! [Local-State-Messages.md § `ah health`](../../../../specs/Local-State-Messages.md#ah-health)
//! defines the section as one entry for the build plus one per store. This
//! module reports the build: its channel and checkout id (DBISO-M1) and, per
//! migration root, the embedded head version and set digest that the root's
//! crate compiled in from its `build.rs`
//! ([Database-Promotion-Gates.md § Rules](../../../../specs/Database-Promotion-Gates.md#rules),
//! rule 4; DBISO-M7). It reads nothing at run time: every value is a
//! constant of this binary, so the section never opens, creates or migrates a
//! store. The genesis lines and the per-store entries arrive with DBISO-M3 and
//! DBISO-M6.
//!
//! `ah health --json` carries it as `local_state.build`.

use ah_domain_types::build_channel::BuildIdentity;
use ah_local_db::migrations::EmbeddedMigrationSet;
use serde::Serialize;
use std::fmt::Write as _;

/// One embedded migration root, as `ah health` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MigrationRootReport {
    /// The crate that embeds the root (`ah-local-db`).
    #[serde(rename = "crate")]
    pub crate_name: &'static str,
    /// The root, relative to that crate (`migrations/postgres`).
    pub root: &'static str,
    /// Highest version in the embedded set; `null` for an empty root.
    pub embedded_head_version: Option<i64>,
    /// SHA-384 set digest, 96 lowercase hex digits.
    pub set_digest: &'static str,
    /// Number of migration files in the set.
    pub file_count: usize,
    /// The first digits of `set_digest`, for human output.
    #[serde(skip)]
    pub short_digest: &'static str,
}

/// The build entry of the Local state section (`local_state.build`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LocalStateBuild {
    /// `release` or `dev`, and the checkout id of a `dev` build.
    #[serde(flatten)]
    pub identity: BuildIdentity,
    /// Every migration root this binary embeds.
    pub migration_roots: Vec<MigrationRootReport>,
}

/// The `local_state` JSON object.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocalStateReport {
    pub build: LocalStateBuild,
}

/// Every migration set linked into this binary, with the crate embedding it.
fn embedded_sets() -> Vec<(&'static str, EmbeddedMigrationSet)> {
    let mut sets: Vec<_> = ah_local_db::migrations::EMBEDDED_MIGRATION_SETS
        .into_iter()
        .map(|set| ("ah-local-db", set))
        .collect();
    sets.push((
        "ah-notification-routing",
        ah_notification_routing::store::NOTIFICATION_EMBEDDED_SET,
    ));
    sets
}

fn report_for(
    sets: &[(&'static str, EmbeddedMigrationSet)],
    identity: BuildIdentity,
) -> LocalStateReport {
    LocalStateReport {
        build: LocalStateBuild {
            identity,
            migration_roots: sets
                .iter()
                .map(|(crate_name, set)| MigrationRootReport {
                    crate_name,
                    root: set.root,
                    embedded_head_version: set.head_version,
                    set_digest: set.digest_hex,
                    file_count: set.file_count,
                    short_digest: set.short_digest(),
                })
                .collect(),
        },
    }
}

/// The Local state report of the running binary.
pub(crate) fn collect() -> LocalStateReport {
    report_for(&embedded_sets(), BuildIdentity::current())
}

/// The section as plain text, in the layout of
/// [CLI/db.md § ah health: local state](../../../../specs/CLI/db.md#ah-health-local-state).
pub(crate) fn format_human(report: &LocalStateReport) -> String {
    let build = &report.build;
    let mut text = String::from("\nLocal state\n");
    let channel = match &build.identity.checkout_id {
        Some(checkout) => format!("{}, checkout {checkout}", build.identity.channel.as_str()),
        None => build.identity.channel.as_str().to_owned(),
    };
    let _ = writeln!(text, "  {:<17}{channel}", "build");
    let width = build
        .migration_roots
        .iter()
        .map(|root| root.crate_name.len() + 1 + root.root.len())
        .max()
        .unwrap_or(0);
    for (index, root) in build.migration_roots.iter().enumerate() {
        let label = if index == 0 { "migrations" } else { "" };
        let name = format!("{}/{}", root.crate_name, root.root);
        let head = root
            .embedded_head_version
            .map_or_else(|| "none".to_owned(), |version| version.to_string());
        let _ = writeln!(
            text,
            "  {label:<17}{name:<width$}  head {head}  digest {}…  ({} files)",
            root.short_digest, root.file_count,
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::build_channel::BuildChannel;

    const DIGEST: &str = "85890555ae19e7c9729970843587d4c59a3142b9a4551cff36e9982340eaa7d04e943116a2675f07832dee0447213efb";

    fn sample() -> LocalStateReport {
        let sets = [
            (
                "ah-local-db",
                EmbeddedMigrationSet {
                    root: "migrations",
                    head_version: Some(20261025000200),
                    file_count: 92,
                    digest_hex: DIGEST,
                },
            ),
            (
                "ah-notification-routing",
                EmbeddedMigrationSet {
                    root: "migrations",
                    head_version: None,
                    file_count: 0,
                    digest_hex: DIGEST,
                },
            ),
        ];
        report_for(
            &sets,
            BuildIdentity {
                channel: BuildChannel::Dev,
                checkout_id: Some("0123456789ab".to_owned()),
            },
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn json_carries_head_and_digest_per_root() {
        let json = serde_json::to_value(sample()).expect("serialize");
        assert_eq!(json["build"]["channel"], "dev");
        assert_eq!(json["build"]["checkout_id"], "0123456789ab");
        let roots = json["build"]["migration_roots"].as_array().expect("roots");
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0]["crate"], "ah-local-db");
        assert_eq!(roots[0]["root"], "migrations");
        assert_eq!(roots[0]["embedded_head_version"], 20261025000200_i64);
        assert_eq!(roots[0]["set_digest"], DIGEST);
        assert_eq!(roots[0]["file_count"], 92);
        assert!(roots[1]["embedded_head_version"].is_null());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn human_output_names_each_root_with_head_and_short_digest() {
        let text = format_human(&sample());
        assert!(text.contains("Local state\n"), "{text}");
        assert!(
            text.contains("build            dev, checkout 0123456789ab"),
            "{text}"
        );
        assert!(
            text.contains("ah-local-db/migrations              head 20261025000200  digest 85890555ae19…  (92 files)"),
            "{text}"
        );
        assert!(
            text.contains("ah-notification-routing/migrations  head none"),
            "{text}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_running_binary_reports_every_embedded_root() {
        let report = collect();
        let names: Vec<_> = report
            .build
            .migration_roots
            .iter()
            .map(|root| format!("{}/{}", root.crate_name, root.root))
            .collect();
        assert_eq!(
            names,
            [
                "ah-local-db/migrations",
                "ah-local-db/migrations/postgres",
                "ah-notification-routing/migrations",
            ]
        );
        assert_eq!(
            report.build.migration_roots[0].set_digest,
            ah_local_db::migrations::SQLITE_EMBEDDED_SET.digest_hex
        );
        assert_eq!(report.build.identity, BuildIdentity::current());
    }
}
