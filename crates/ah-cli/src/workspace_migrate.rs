// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace migrate [--dry-run]`: reconcile the stored workspace
//! references of this machine's database with workspace identities
//! (`specs/Workspace-Repositories.md` §"Identity" → Migration; campaign
//! milestone WA1).
//!
//! The migration steps the spec fixes, in order:
//!
//! 1. Every catalog row has a `ws_<ULID>` identity — done by migration
//!    `20261011000001_workspace_catalog`; the integer id stays the internal key.
//! 2. **Paths** (`tasks.workspace_path`, `sessions.workspace_path`,
//!    `channels.workspace_path`, a scheduled task payload's `workspace_path`)
//!    map to the identity of the workspace detected at the path, when the path
//!    still exists and the workspace there is enrolled: the identity its
//!    `.ah-workspace` declares must be in this machine's catalog, in the
//!    reference's organization, with its enrollment in force (provisional or
//!    enrolled), because a checkout can declare any identity. Anything else
//!    keeps its path and is reported, never guessed.
//! 3. **Free-form strings** (chat project/room bindings, chat RBAC mappings,
//!    delegated agents) map by an exact `ws_` identity of the catalog, or by an
//!    exact name match within the owning team. A row that records no team may
//!    belong to any team of its organization, so its name is matched across
//!    all of them; more than one match is reported as ambiguous. No workspace
//!    is ever created for an unmatched name.
//!
//! The **integer** references (`sessions.workspace_id`) map exactly through the
//! catalog, and the **legacy keys of the DB workspace configuration scope** —
//! the integer id as a string — move to the identity, which is how the scope is
//! keyed now.
//!
//! A row whose references map to different identities, or to another identity
//! than the one it already records, is a conflict: reported, not written.
//! `--dry-run` prints the full mapping and conflict report and writes nothing;
//! the real run writes every non-conflicting mapping in one transaction and
//! only ever fills the new `workspace_uid` columns (and the configuration
//! keys), so every task and session keeps its original row.

#![allow(clippy::disallowed_methods)] // CLI command: prints its report to stdout

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use ah_core::workspace::{WorkspaceIdKind, WorkspaceUid, detect_workspace};
use ah_local_db::{
    CatalogEntryRef, ConfigKeyReference, Database, StoredReference, WorkspaceReferences,
};
use anyhow::{Context as _, Result};
use clap::Args;
use serde::Serialize;

use crate::workspace_cmd::OutputFormat;

/// `ah workspace migrate`.
#[derive(Args)]
pub struct MigrateArgs {
    /// Report every mapping and conflict without writing anything
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, value_enum, default_value = "text")]
    pub format: OutputFormat,
}

/// What a single stored reference resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    /// Mapped to this identity (written by the real run).
    Mapped { workspace_id: String },
    /// The row already records this identity.
    AlreadyMapped { workspace_id: String },
    /// Not mapped; the reference keeps its value.
    Unresolved { reason: String },
    /// More than one workspace matches; nothing is written.
    Ambiguous { candidates: Vec<String> },
    /// The row's references disagree with each other or with the identity it
    /// records; nothing is written.
    Conflict {
        reason: String,
        candidates: Vec<String>,
    },
}

/// One stored reference and what it resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReferenceEntry {
    /// `table.column` of the reference.
    pub site: String,
    /// `path`, `integer` or `name`.
    pub family: String,
    /// The referencing row's key.
    pub row: String,
    /// The reference as stored.
    pub value: String,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// What a key of the DB workspace configuration scope resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum KeyOutcome {
    /// The key is a legacy integer id; it moves to this identity.
    Rekeyed { workspace_id: String },
    /// The key already is an identity.
    AlreadyKeyed,
    /// Not moved; the entry keeps its key.
    Unresolved { reason: String },
    /// The identity already has an entry of this name; nothing is written.
    Conflict {
        workspace_id: String,
        reason: String,
    },
}

/// One key of the DB workspace configuration scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigKeyEntry {
    /// `config_fragments` or `config_files`.
    pub table: String,
    /// The fragment or file name.
    pub name: String,
    /// The stored scope key.
    pub key: String,
    #[serde(flatten)]
    pub outcome: KeyOutcome,
}

/// Counts of the report's outcomes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub mapped: usize,
    pub already_mapped: usize,
    pub unresolved: usize,
    pub ambiguous: usize,
    pub conflicts: usize,
    pub keys_rekeyed: usize,
    pub keys_unresolved: usize,
    pub key_conflicts: usize,
    /// Rows (and configuration keys) actually written; `0` for a dry run.
    pub written: usize,
}

/// The full mapping and conflict report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub database: String,
    pub references: Vec<ReferenceEntry>,
    pub config_keys: Vec<ConfigKeyEntry>,
    pub summary: Summary,
}

/// The decided writes of a plan.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Writes {
    /// `(table, row, identity)`.
    pub rows: Vec<(&'static str, String, String)>,
    /// A configuration key and the identity it moves to.
    pub keys: Vec<(ConfigKeyReference, String)>,
}

/// How a path reference resolves: the identity of the enrolled workspace
/// detected there, or why there is none.
pub type PathResolver<'a> = dyn Fn(&str) -> std::result::Result<String, String> + 'a;

/// Detect the workspace at a recorded path, as step 2 prescribes.
pub fn detect_path_identity(value: &str) -> std::result::Result<String, String> {
    let path = Path::new(value);
    if !path.exists() {
        return Err("the path no longer exists".to_string());
    }
    let Some(workspace) = detect_workspace(path) else {
        return Err("no workspace is detected at the path".to_string());
    };
    if let Some(error) = &workspace.config_error {
        return Err(format!("the workspace's .ah-workspace is invalid: {error}"));
    }
    match workspace.id_kind {
        WorkspaceIdKind::Enrolled => Ok(workspace.id),
        WorkspaceIdKind::PathDerived => Err(format!(
            "the workspace at {} has no enrolled identity (enroll it with `ah workspace \
             enroll`, then migrate again)",
            workspace.root.display()
        )),
    }
}

/// Plan the reconciliation: resolve every reference and key, and decide the
/// writes. Pure, so the rules are testable without a filesystem or a database.
pub fn plan(
    references: &[StoredReference],
    catalog: &[CatalogEntryRef],
    config_keys: &[ConfigKeyReference],
    resolve_path: &PathResolver<'_>,
) -> (Vec<ReferenceEntry>, Vec<ConfigKeyEntry>, Writes) {
    // Each reference on its own.
    let resolved: Vec<Outcome> = references
        .iter()
        .map(|reference| resolve(reference, catalog, resolve_path))
        .collect();

    // Then per referencing row: the identities its references map to must
    // agree with each other and with what the row records.
    let mut rows: BTreeMap<(&'static str, &str), Vec<usize>> = BTreeMap::new();
    for (index, reference) in references.iter().enumerate() {
        rows.entry((reference.site.table(), reference.row.as_str()))
            .or_default()
            .push(index);
    }
    let mut outcomes = resolved.clone();
    let mut writes = Writes::default();
    for ((table, row), indexes) in rows {
        let mapped: BTreeSet<&str> = indexes
            .iter()
            .filter_map(|index| match &resolved[*index] {
                Outcome::Mapped { workspace_id } => Some(workspace_id.as_str()),
                _ => None,
            })
            .collect();
        let recorded = references[indexes[0]].recorded_uid.as_deref();
        let conflict = |reason: String| Outcome::Conflict {
            reason,
            candidates: mapped.iter().map(|uid| uid.to_string()).collect(),
        };
        let row_outcome: Option<Outcome> = match (recorded, mapped.len()) {
            (_, 0) => None,
            (Some(recorded), _) if mapped.iter().all(|uid| *uid == recorded) => {
                Some(Outcome::AlreadyMapped {
                    workspace_id: recorded.to_string(),
                })
            }
            (Some(recorded), _) => Some(conflict(format!(
                "the row already records {recorded}, but its references map elsewhere"
            ))),
            (None, 1) => {
                let uid = mapped.iter().next().copied().unwrap_or_default().to_string();
                writes.rows.push((table, row.to_string(), uid));
                None
            }
            (None, _) => Some(conflict(
                "the row's references map to different workspaces".to_string(),
            )),
        };
        if let Some(row_outcome) = row_outcome {
            for index in &indexes {
                if matches!(resolved[*index], Outcome::Mapped { .. }) {
                    outcomes[*index] = row_outcome.clone();
                }
            }
        }
    }
    let entries = references
        .iter()
        .zip(outcomes)
        .map(|(reference, outcome)| ReferenceEntry {
            site: reference.site.label().to_string(),
            family: reference.site.family().as_str().to_string(),
            row: reference.row.clone(),
            value: reference.value.clone(),
            outcome,
        })
        .collect();

    let mut key_entries = Vec::new();
    for key in config_keys {
        let outcome = resolve_key(key, catalog, config_keys);
        if let KeyOutcome::Rekeyed { workspace_id } = &outcome {
            writes.keys.push((key.clone(), workspace_id.clone()));
        }
        key_entries.push(ConfigKeyEntry {
            table: key.table.to_string(),
            name: key.name.clone(),
            key: key.scope_key.clone(),
            outcome,
        });
    }
    (entries, key_entries, writes)
}

/// Resolve one reference by its family's rule.
fn resolve(
    reference: &StoredReference,
    catalog: &[CatalogEntryRef],
    resolve_path: &PathResolver<'_>,
) -> Outcome {
    let in_org = || catalog.iter().filter(|entry| entry.org_id == reference.org_id);
    match reference.site.family() {
        // The identity comes from `.ah-workspace` inside the checkout, which
        // anyone who can write the checkout can set to any `ws_` value. It
        // counts only when this machine's catalog holds that identity, in the
        // reference's organization, with its enrollment in force (provisional
        // or enrolled): otherwise the path is reported, never mapped to an
        // identity nothing here vouches for.
        ah_local_db::ReferenceFamily::Path => match resolve_path(&reference.value) {
            Err(reason) => Outcome::Unresolved { reason },
            Ok(workspace_id) => match in_org().find(|entry| entry.uid == workspace_id) {
                Some(entry) if entry.enrollment.is_active() => Outcome::Mapped { workspace_id },
                Some(entry) => Outcome::Unresolved {
                    reason: format!(
                        "the workspace at the path declares {workspace_id}, whose enrollment \
                         on this machine is {:?}, not in force",
                        entry.enrollment.as_str()
                    ),
                },
                None => Outcome::Unresolved {
                    reason: format!(
                        "the workspace at the path declares {workspace_id}, which this \
                         machine's catalog does not hold"
                    ),
                },
            },
        },
        ah_local_db::ReferenceFamily::Integer => {
            let id = reference.value.parse::<i64>().ok();
            match in_org().find(|entry| Some(entry.id) == id) {
                Some(entry) => Outcome::Mapped {
                    workspace_id: entry.uid.clone(),
                },
                None => Outcome::Unresolved {
                    reason: format!("no workspace of the catalog has id {}", reference.value),
                },
            }
        }
        ah_local_db::ReferenceFamily::Name => {
            if let Some(entry) = in_org().find(|entry| entry.uid == reference.value) {
                return Outcome::Mapped {
                    workspace_id: entry.uid.clone(),
                };
            }
            let matches: Vec<&CatalogEntryRef> = in_org()
                .filter(|entry| entry.name == reference.value)
                .filter(|entry| !reference.site.has_team() || entry.team_id == reference.team_id)
                .collect();
            match matches.as_slice() {
                [] => Outcome::Unresolved {
                    reason: if reference.site.has_team() {
                        format!(
                            "no workspace of the owning team ({}) is named {:?}",
                            reference.team_id.as_deref().unwrap_or("organization level"),
                            reference.value
                        )
                    } else {
                        format!("no workspace is named {:?}", reference.value)
                    },
                },
                [entry] => Outcome::Mapped {
                    workspace_id: entry.uid.clone(),
                },
                many => Outcome::Ambiguous {
                    candidates: many
                        .iter()
                        .map(|entry| {
                            format!(
                                "{} (team {})",
                                entry.uid,
                                entry.team_id.as_deref().unwrap_or("-")
                            )
                        })
                        .collect(),
                },
            }
        }
    }
}

/// Resolve one key of the DB workspace configuration scope.
fn resolve_key(
    key: &ConfigKeyReference,
    catalog: &[CatalogEntryRef],
    all_keys: &[ConfigKeyReference],
) -> KeyOutcome {
    let in_org = || catalog.iter().filter(|entry| entry.org_id == key.org_id);
    if WorkspaceUid::parse(&key.scope_key).is_ok() {
        return KeyOutcome::AlreadyKeyed;
    }
    let is_integer = !key.scope_key.is_empty() && key.scope_key.bytes().all(|b| b.is_ascii_digit());
    if !is_integer {
        return KeyOutcome::Unresolved {
            reason: format!(
                "{:?} is neither a workspace identity nor a catalog id",
                key.scope_key
            ),
        };
    }
    let id = key.scope_key.parse::<i64>().ok();
    let Some(entry) = in_org().find(|entry| Some(entry.id) == id) else {
        return KeyOutcome::Unresolved {
            reason: format!("no workspace of the catalog has id {}", key.scope_key),
        };
    };
    let taken = all_keys.iter().any(|other| {
        other.table == key.table
            && other.org_id == key.org_id
            && other.name == key.name
            && other.scope_key == entry.uid
    });
    if taken {
        return KeyOutcome::Conflict {
            workspace_id: entry.uid.clone(),
            reason: format!(
                "{} already has an entry named {:?} keyed by its identity",
                entry.uid, key.name
            ),
        };
    }
    KeyOutcome::Rekeyed {
        workspace_id: entry.uid.clone(),
    }
}

/// Count a report's outcomes.
fn summarize(references: &[ReferenceEntry], keys: &[ConfigKeyEntry], written: usize) -> Summary {
    let mut summary = Summary {
        written,
        ..Summary::default()
    };
    for entry in references {
        match entry.outcome {
            Outcome::Mapped { .. } => summary.mapped += 1,
            Outcome::AlreadyMapped { .. } => summary.already_mapped += 1,
            Outcome::Unresolved { .. } => summary.unresolved += 1,
            Outcome::Ambiguous { .. } => summary.ambiguous += 1,
            Outcome::Conflict { .. } => summary.conflicts += 1,
        }
    }
    for key in keys {
        match key.outcome {
            KeyOutcome::Rekeyed { .. } => summary.keys_rekeyed += 1,
            KeyOutcome::AlreadyKeyed => {}
            KeyOutcome::Unresolved { .. } => summary.keys_unresolved += 1,
            KeyOutcome::Conflict { .. } => summary.key_conflicts += 1,
        }
    }
    summary
}

/// Read, plan and (unless `dry_run`) apply the reconciliation on `db`.
pub async fn migrate(
    db: &Database,
    database: &str,
    dry_run: bool,
    resolve_path: &PathResolver<'_>,
) -> Result<MigrationReport> {
    let mut conn = db.pool().acquire().await.context("connect to the local database")?;
    let references = WorkspaceReferences::collect(&mut conn).await?;
    let catalog = WorkspaceReferences::catalog(&mut conn).await?;
    let config_keys = WorkspaceReferences::collect_config_keys(&mut conn).await?;
    drop(conn);
    let (references, config_keys, writes) = plan(&references, &catalog, &config_keys, resolve_path);
    let mut written = 0;
    if !dry_run && (!writes.rows.is_empty() || !writes.keys.is_empty()) {
        let mut tx = db.pool().begin().await.context("begin the migration transaction")?;
        for (table, row, uid) in &writes.rows {
            if WorkspaceReferences::record(&mut tx, table, row, uid).await? {
                written += 1;
            }
        }
        for (key, uid) in &writes.keys {
            if WorkspaceReferences::rekey_config(&mut tx, key, uid).await? {
                written += 1;
            }
        }
        tx.commit().await.context("commit the migration")?;
    }
    let summary = summarize(&references, &config_keys, written);
    Ok(MigrationReport {
        dry_run,
        database: database.to_string(),
        references,
        config_keys,
        summary,
    })
}

/// Render the report for a terminal.
pub fn render_text(report: &MigrationReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Workspace reference migration of {}{}",
        report.database,
        if report.dry_run {
            " — dry run: nothing was written"
        } else {
            ""
        }
    );
    let mut site = "";
    for entry in &report.references {
        if entry.site != site {
            site = &entry.site;
            let _ = writeln!(out, "{site} ({} references):", entry.family);
        }
        let outcome = match &entry.outcome {
            Outcome::Mapped { workspace_id } => format!(
                "{} {workspace_id}",
                if report.dry_run {
                    "would map to"
                } else {
                    "mapped to"
                }
            ),
            Outcome::AlreadyMapped { workspace_id } => format!("already {workspace_id}"),
            Outcome::Unresolved { reason } => format!("UNRESOLVED — {reason}"),
            Outcome::Ambiguous { candidates } => {
                format!("AMBIGUOUS — matches {}", candidates.join(", "))
            }
            Outcome::Conflict { reason, candidates } => {
                format!("CONFLICT — {reason} ({})", candidates.join(", "))
            }
        };
        let _ = writeln!(out, "  {} {:?}: {outcome}", entry.row, entry.value);
    }
    if !report.config_keys.is_empty() {
        let _ = writeln!(out, "DB workspace configuration keys:");
        for key in &report.config_keys {
            let outcome = match &key.outcome {
                KeyOutcome::Rekeyed { workspace_id } => format!(
                    "{} {workspace_id}",
                    if report.dry_run {
                        "would move to"
                    } else {
                        "moved to"
                    }
                ),
                KeyOutcome::AlreadyKeyed => "keyed by identity".to_string(),
                KeyOutcome::Unresolved { reason } => format!("UNRESOLVED — {reason}"),
                KeyOutcome::Conflict { reason, .. } => format!("CONFLICT — {reason}"),
            };
            let _ = writeln!(
                out,
                "  {} {:?} key {:?}: {outcome}",
                key.table, key.name, key.key
            );
        }
    }
    let s = &report.summary;
    let _ = writeln!(
        out,
        "Summary: {} mapped, {} already mapped, {} unresolved, {} ambiguous, {} conflicts; \
         configuration keys: {} to move, {} unresolved, {} conflicts; {} written",
        s.mapped,
        s.already_mapped,
        s.unresolved,
        s.ambiguous,
        s.conflicts,
        s.keys_rekeyed,
        s.keys_unresolved,
        s.key_conflicts,
        s.written
    );
    out
}

/// `ah workspace migrate`.
pub async fn run(args: &MigrateArgs) -> Result<()> {
    let path = Database::default_daemon_path().context("locate the local database")?;
    if !path.is_file() {
        anyhow::bail!(
            "there is no local database at {}; nothing references a workspace",
            path.display()
        );
    }
    let db = Database::open_sqlite_path(&path, &Default::default())
        .await
        .with_context(|| format!("open the local database {}", path.display()))?;
    let report = migrate(
        &db,
        &path.display().to_string(),
        args.dry_run,
        &detect_path_identity,
    )
    .await?;
    match args.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Text => print!("{}", render_text(&report)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::ReferenceSite;

    const ORG: &str = "org";

    fn reference(site: ReferenceSite, row: &str, value: &str) -> StoredReference {
        StoredReference {
            site,
            row: row.to_string(),
            org_id: ORG.to_string(),
            team_id: None,
            value: value.to_string(),
            recorded_uid: None,
        }
    }

    fn workspace(id: i64, uid: &str, team: Option<&str>, name: &str) -> CatalogEntryRef {
        CatalogEntryRef {
            id,
            uid: uid.to_string(),
            org_id: ORG.to_string(),
            team_id: team.map(str::to_string),
            name: name.to_string(),
            enrollment: ah_local_db::EnrollmentState::Enrolled,
        }
    }

    fn paths(value: &str) -> std::result::Result<String, String> {
        match value {
            "/ws/a" => Ok("ws_A".to_string()),
            "/ws/b" => Ok("ws_B".to_string()),
            _ => Err("the path no longer exists".to_string()),
        }
    }

    fn outcome_of<'a>(entries: &'a [ReferenceEntry], site: &str, row: &str) -> &'a Outcome {
        &entries
            .iter()
            .find(|entry| entry.site == site && entry.row == row)
            .unwrap_or_else(|| panic!("no entry {site} {row}"))
            .outcome
    }

    /// Each family maps by its own rule, and nothing is guessed: an
    /// unresolvable path, an unknown name and an ambiguous name are reported,
    /// a row whose references disagree is a conflict, and only agreeing rows
    /// are written.
    #[test]
    #[serial_test::parallel(env)]
    fn every_family_maps_exactly_and_reports_the_rest() {
        let catalog = [
            workspace(1, "ws_A", None, "alpha"),
            workspace(2, "ws_B", Some("t1"), "shared"),
            workspace(3, "ws_C", Some("t2"), "shared"),
        ];
        let mut agent = reference(ReferenceSite::DelegatedAgent, "da", "shared");
        agent.team_id = Some("t2".to_string());
        let mut recorded = reference(ReferenceSite::TaskPath, "t-rec", "/ws/a");
        recorded.recorded_uid = Some("ws_B".to_string());
        let references = [
            reference(ReferenceSite::TaskPath, "t1", "/ws/a"),
            reference(ReferenceSite::TaskPath, "t2", "/gone"),
            recorded,
            reference(ReferenceSite::SessionPath, "s1", "/ws/a"),
            reference(ReferenceSite::SessionInteger, "s1", "1"),
            reference(ReferenceSite::SessionPath, "s2", "/ws/b"),
            reference(ReferenceSite::SessionInteger, "s2", "1"),
            reference(ReferenceSite::SessionPath, "s3", "/gone"),
            reference(ReferenceSite::SessionInteger, "s3", "2"),
            reference(ReferenceSite::ChatRoomBinding, "1", "alpha"),
            reference(ReferenceSite::ChatRoomBinding, "2", "shared"),
            reference(ReferenceSite::ChatRoomBinding, "3", "nobody"),
            reference(ReferenceSite::ChatProjectBinding, "1", "ws_C"),
            agent,
        ];
        let (entries, _, writes) = plan(&references, &catalog, &[], &paths);

        let mapped = |uid: &str| Outcome::Mapped {
            workspace_id: uid.to_string(),
        };
        assert_eq!(
            outcome_of(&entries, "tasks.workspace_path", "t1"),
            &mapped("ws_A")
        );
        assert!(matches!(
            outcome_of(&entries, "tasks.workspace_path", "t2"),
            Outcome::Unresolved { .. }
        ));
        assert!(matches!(
            outcome_of(&entries, "tasks.workspace_path", "t-rec"),
            Outcome::Conflict { .. }
        ));
        assert_eq!(
            outcome_of(&entries, "sessions.workspace_path", "s1"),
            &mapped("ws_A")
        );
        assert_eq!(
            outcome_of(&entries, "sessions.workspace_id", "s1"),
            &mapped("ws_A")
        );
        assert!(matches!(
            outcome_of(&entries, "sessions.workspace_id", "s2"),
            Outcome::Conflict { .. }
        ));
        assert_eq!(
            outcome_of(&entries, "sessions.workspace_id", "s3"),
            &mapped("ws_B")
        );
        assert_eq!(
            outcome_of(&entries, "chat_room_bindings.workspace_id", "1"),
            &mapped("ws_A")
        );
        assert!(matches!(
            outcome_of(&entries, "chat_room_bindings.workspace_id", "2"),
            Outcome::Ambiguous { candidates } if candidates.len() == 2
        ));
        assert!(matches!(
            outcome_of(&entries, "chat_room_bindings.workspace_id", "3"),
            Outcome::Unresolved { .. }
        ));
        assert_eq!(
            outcome_of(&entries, "chat_project_bindings.workspace_id", "1"),
            &mapped("ws_C")
        );
        assert_eq!(
            outcome_of(&entries, "delegated_agents.workspace_id", "da"),
            &mapped("ws_C"),
            "a row with a team matches names within that team only"
        );

        let mut rows = writes.rows.clone();
        rows.sort();
        assert_eq!(
            rows,
            vec![
                ("chat_project_bindings", "1".to_string(), "ws_C".to_string()),
                ("chat_room_bindings", "1".to_string(), "ws_A".to_string()),
                ("delegated_agents", "da".to_string(), "ws_C".to_string()),
                ("sessions", "s1".to_string(), "ws_A".to_string()),
                ("sessions", "s3".to_string(), "ws_B".to_string()),
                ("tasks", "t1".to_string(), "ws_A".to_string()),
            ],
            "only rows whose references agree are written"
        );
    }

    /// Legacy integer keys of the DB workspace scope move to the identity,
    /// unless the identity already has that entry; other keys are reported.
    #[test]
    #[serial_test::parallel(env)]
    fn configuration_keys_move_to_the_identity() {
        let catalog = [workspace(4, "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6", None, "alpha")];
        let key = |name: &str, scope_key: &str| ConfigKeyReference {
            table: "config_fragments",
            org_id: ORG.to_string(),
            name: name.to_string(),
            scope_key: scope_key.to_string(),
        };
        let keys = [
            key("extensions", "4"),
            key("other", "4"),
            key("other", "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6"),
            key("stray", "9"),
            key("blank", ""),
        ];
        let (_, entries, writes) = plan(&[], &catalog, &keys, &paths);
        let outcomes: Vec<&KeyOutcome> = entries.iter().map(|entry| &entry.outcome).collect();
        assert!(matches!(outcomes[0], KeyOutcome::Rekeyed { .. }));
        assert!(matches!(outcomes[1], KeyOutcome::Conflict { .. }));
        assert_eq!(outcomes[2], &KeyOutcome::AlreadyKeyed);
        assert!(matches!(outcomes[3], KeyOutcome::Unresolved { .. }));
        assert!(matches!(outcomes[4], KeyOutcome::Unresolved { .. }));
        assert_eq!(writes.keys.len(), 1);
        assert_eq!(writes.keys[0].0.name, "extensions");
    }

    /// A path maps only to an identity this machine's catalog holds with its
    /// enrollment in force: the checkout's `.ah-workspace` can declare any
    /// identity. Negative control: the same resolver's identity that the
    /// catalog holds, enrolled or provisional, maps.
    #[test]
    #[serial_test::parallel(env)]
    fn a_path_maps_only_to_an_identity_the_catalog_holds_in_force() {
        let mut provisional = workspace(2, "ws_P", None, "provisional");
        provisional.enrollment = ah_local_db::EnrollmentState::Provisional;
        let mut unenrolled = workspace(3, "ws_U", None, "unenrolled");
        unenrolled.enrollment = ah_local_db::EnrollmentState::Unenrolled;
        let mut elsewhere = workspace(4, "ws_O", None, "other-org");
        elsewhere.org_id = "another-org".to_string();
        let catalog = [
            workspace(1, "ws_A", None, "alpha"),
            provisional,
            unenrolled,
            elsewhere,
        ];
        let declared = |value: &str| -> std::result::Result<String, String> {
            Ok(value.trim_start_matches("/ws/").to_string())
        };
        let references = [
            reference(ReferenceSite::TaskPath, "enrolled", "/ws/ws_A"),
            reference(ReferenceSite::TaskPath, "provisional", "/ws/ws_P"),
            reference(ReferenceSite::TaskPath, "unknown", "/ws/ws_Z"),
            reference(ReferenceSite::TaskPath, "unenrolled", "/ws/ws_U"),
            reference(ReferenceSite::TaskPath, "other-org", "/ws/ws_O"),
        ];
        let (entries, _, writes) = plan(&references, &catalog, &[], &declared);
        let outcome = |row: &str| outcome_of(&entries, "tasks.workspace_path", row).clone();
        assert_eq!(
            outcome("enrolled"),
            Outcome::Mapped {
                workspace_id: "ws_A".to_string()
            }
        );
        assert_eq!(
            outcome("provisional"),
            Outcome::Mapped {
                workspace_id: "ws_P".to_string()
            }
        );
        for row in ["unknown", "unenrolled", "other-org"] {
            assert!(
                matches!(outcome(row), Outcome::Unresolved { .. }),
                "{row}: {:?}",
                outcome(row)
            );
        }
        match outcome("unknown") {
            Outcome::Unresolved { reason } => {
                assert!(reason.contains("does not hold"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        let mut rows: Vec<String> = writes.rows.iter().map(|(_, row, _)| row.clone()).collect();
        rows.sort();
        assert_eq!(
            rows,
            vec!["enrolled".to_string(), "provisional".to_string()]
        );
    }
}
