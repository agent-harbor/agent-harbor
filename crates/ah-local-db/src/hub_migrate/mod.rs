// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's copy tool, SQLite (SQLCipher included) to PostgreSQL and back
//! (`ah server db migrate`; `specs/Durable-Execution-State-and-HA.md` § 10,
//! FHA-AREQ5; plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`,
//! FHA-M5 and "The copy tool").
//!
//! # What a run does
//!
//! 1. **Opens the SQLite database through the server's own keyed connect**:
//!    the file is declared the daemon database
//!    ([`crate::daemon_db_key::declare_daemon_database`]) and opened with
//!    [`crate::daemon_db_key::keyed_sqlite_connect_options`], so its key comes
//!    from where the server's comes from (the keychain entry or the key file
//!    beside the database) and no second key-handling path exists. A wrong or
//!    missing key fails at the first read, before the target is touched.
//! 2. **Reads from a consistent snapshot**: the source is read inside one read
//!    transaction (SQLite: `BEGIN`, WAL snapshot isolation; PostgreSQL:
//!    `REPEATABLE READ READ ONLY`), so the copy is of one instant even while the
//!    server writes.
//! 3. **Refuses before writing anything** when a table of either schema has
//!    no rule ([`rules::TABLE_RULES`]), a column has no counterpart and no
//!    [`rules::COLUMN_RULES`] entry, a pair of declared types has no codec
//!    ([`codec::Codec::for_pair`]), an unclassified table holds rows the
//!    operator did not accept, or a source row references a parent the source
//!    does not have (the PostgreSQL foreign keys, checked on the SQLite rows:
//!    SQLite does not enforce them by default).
//! 4. **Deletes**, children first: a merge of both sides' primary keys deletes
//!    the target rows the source does not have.
//! 5. **Copies**, parents first: per the table's rule, a merge of both sides'
//!    rows by content hash ([`rules::TableRule::Full`]), or only the rows past
//!    the watermark (`--delta-since`, for `AppendOnly` and `UpdatedAt`).
//!    Batches are bounded by each database's parameter limit.
//! 6. **Verifies** (`--verify`): every table's row count and an ordered content
//!    hash over the canonical rows, computed on both sides, and the mirrored
//!    columns PostgreSQL fills by trigger.
//!
//! A run is resumable: the merge itself skips what the target already holds,
//! and the PostgreSQL target records each finished table in a schema of the
//! tool's own, `ah_migrate`, outside the hub's schema, which a clean finish
//! drops. Triggers stay on: the tool needs no superuser, and the immutability
//! triggers of the append-only tables refuse an update or delete there with a
//! clear error, which is what a diverged append-only row deserves.

pub mod codec;
pub mod rules;
pub mod schema;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{ConnectOptions, Executor, Row};

use codec::{Canon, Codec, key_cmp, row_hash};
use rules::{COLUMN_RULES, ColumnRuleKind, TABLE_RULES, TableRule};
use schema::{Schema, Table, quote};

/// Which way a run copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// SQLite to PostgreSQL (the cutover).
    SqliteToPostgres,
    /// PostgreSQL to SQLite (`--reverse`, the rollback).
    PostgresToSqlite,
}

/// What a run does besides the copy.
#[derive(Debug, Clone)]
pub struct MigrateOptions {
    /// `--delta-since`: copy only the rows written at or after this instant in
    /// the tables whose rule allows it ([`TableRule::AppendOnly`],
    /// [`TableRule::UpdatedAt`]); every other table is compared in full.
    /// Deletes reach the target whatever the rule.
    pub delta_since: Option<DateTime<Utc>>,
    /// `--verify`: after the copy, compare every table's count and ordered
    /// content hash on both sides; a difference fails the run.
    pub verify: bool,
    /// `--accept-unmigrated`: unclassified tables whose rows the operator
    /// knowingly leaves behind.
    pub accept_unmigrated: BTreeSet<String>,
    /// The most rows one write batch carries (bounded further by the
    /// databases' parameter limits).
    pub batch_rows: usize,
    /// Test hook: stop with [`MigrateError::Interrupted`] after this many
    /// write batches, to prove a run resumes.
    #[doc(hidden)]
    pub stop_after_batches: Option<usize>,
}

impl Default for MigrateOptions {
    fn default() -> Self {
        Self {
            delta_since: None,
            verify: false,
            accept_unmigrated: BTreeSet::new(),
            batch_rows: 500,
            stop_after_batches: None,
        }
    }
}

/// What a run did to one table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableReport {
    /// The table.
    pub table: String,
    /// Its rule, as text.
    pub rule: String,
    /// Rows inserted or updated on the target.
    pub written: u64,
    /// Rows deleted from the target.
    pub deleted: u64,
    /// Time spent on the table (both passes).
    pub elapsed: Duration,
    /// Skipped: a previous run of the same source already finished it.
    pub resumed: bool,
    /// After `--verify`: the row count both sides agree on.
    pub verified_rows: Option<u64>,
}

/// What a run did.
#[derive(Debug, Clone, Default)]
pub struct MigrateReport {
    /// Every copied table, in copy order.
    pub tables: Vec<TableReport>,
    /// Target-only tables and their row counts after the run.
    pub target_only: Vec<(String, u64)>,
    /// Unclassified tables left behind, with their source row counts.
    pub left_behind: Vec<(String, u64)>,
    /// Tables with a copy rule that the SQLite database does not have (SDS30
    /// drops the blind-index tables when they are small), with the PostgreSQL
    /// side's row count: skipped, never copied or reconciled.
    pub absent_from_sqlite: Vec<(String, u64)>,
    /// The whole run.
    pub elapsed: Duration,
}

/// Why a run failed.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    /// Refused before anything was written.
    #[error("refused before copying anything:\n  {}", .0.join("\n  "))]
    Refused(Vec<String>),
    /// A value does not fit its column, or a row cannot be written.
    #[error("{table}: {reason}")]
    Table {
        /// The table.
        table: String,
        /// What went wrong.
        reason: String,
    },
    /// A database call failed.
    #[error("{context}: {source}")]
    Sql {
        /// What the tool was doing.
        context: String,
        /// The error.
        #[source]
        source: sqlx::Error,
    },
    /// Opening the SQLite database or migrating the target failed.
    #[error(transparent)]
    Database(#[from] crate::Error),
    /// `--verify` found differences.
    #[error("verification failed:\n  {}", .0.join("\n  "))]
    Mismatch(Vec<String>),
    /// The test hook stopped the run.
    #[error("stopped after {0} write batches (test hook)")]
    Interrupted(usize),
}

fn sql(context: impl Into<String>) -> impl FnOnce(sqlx::Error) -> MigrateError {
    let context = context.into();
    move |source| MigrateError::Sql { context, source }
}

fn table_error(table: &str, reason: impl Into<String>) -> MigrateError {
    MigrateError::Table {
        table: table.to_string(),
        reason: reason.into(),
    }
}

/// The SQLite parameter limit since 3.32 (<https://www.sqlite.org/limits.html#max_variable_number>).
const SQLITE_MAX_PARAMETERS: usize = 32_766;
/// PostgreSQL's wire-protocol parameter limit.
const POSTGRES_MAX_PARAMETERS: usize = 65_535;

/// The schema the tool keeps its progress in on a PostgreSQL target.
pub const PROGRESS_SCHEMA: &str = "ah_migrate";

// ---------------------------------------------------------------------------
// The plan
// ---------------------------------------------------------------------------

/// One copied column.
#[derive(Debug, Clone)]
struct PlanColumn {
    name: String,
    codec: Codec,
}

/// How one table is copied.
#[derive(Debug, Clone)]
struct TablePlan {
    name: String,
    rule: TableRule,
    columns: Vec<PlanColumn>,
    /// Indexes into `columns` of the merge key, in key order: a key unique on
    /// both sides (see [`merge_key`]).
    key: Vec<usize>,
    /// The conflict target of an upsert on PostgreSQL: its primary key.
    conflict_postgres: Vec<String>,
    /// The conflict target of an upsert on SQLite: its primary key.
    conflict_sqlite: Vec<String>,
    /// A self-referencing foreign key: for each parent key column, the index
    /// of the referencing column.
    self_reference: Option<Vec<usize>>,
    /// PostgreSQL columns a trigger mirrors from another column.
    mirrors: Vec<(String, String)>,
}

impl TablePlan {
    fn key_of(&self, values: &[Canon]) -> Vec<Canon> {
        self.key.iter().map(|&i| values[i].clone()).collect()
    }
}

#[derive(Debug, Default)]
struct Plan {
    /// Copied tables, by name.
    tables: BTreeMap<String, TablePlan>,
    /// Copied tables, parents first.
    order: Vec<String>,
    unclassified: Vec<String>,
    target_only: Vec<String>,
    /// Tables with a copy rule that only PostgreSQL has.
    absent_from_sqlite: Vec<String>,
}

fn rule_text(rule: &TableRule) -> String {
    match rule {
        TableRule::Full => "full".into(),
        TableRule::AppendOnly { key } => format!("append-only by {key}"),
        TableRule::UpdatedAt { column } => format!("updated by {column}"),
        TableRule::ReplaceWhole => "replace whole (no primary key)".into(),
        TableRule::Unclassified { .. } => "unclassified".into(),
        TableRule::NotMigrated { .. } => "not migrated".into(),
        TableRule::TargetOnly { .. } => "target only".into(),
    }
}

fn column_rule(table: &str, column: &str) -> Option<ColumnRuleKind> {
    COLUMN_RULES
        .iter()
        .find(|rule| rule.column == column && (rule.table == table || rule.table == "*"))
        .map(|rule| rule.kind)
}

/// Check every table of either schema against the rules, the columns against
/// each other, and build the plan. Every problem is collected, so one refusal
/// lists them all.
fn build_plan(
    sqlite: &Schema,
    postgres: &Schema,
    rules: &[(&str, TableRule)],
) -> Result<Plan, Vec<String>> {
    let mut problems = Vec::new();
    let by_name: BTreeMap<&str, TableRule> = rules.iter().copied().collect();
    let all: BTreeSet<&String> = sqlite.keys().chain(postgres.keys()).collect();
    for name in &all {
        if !by_name.contains_key(name.as_str()) {
            problems.push(format!(
                "table {name} has no delta rule (hub_migrate::rules::TABLE_RULES): decide how it is copied before the tool runs"
            ));
        }
    }
    for (name, _) in rules {
        if !sqlite.contains_key(*name) && !postgres.contains_key(*name) {
            problems.push(format!(
                "the rule for table {name} names a table neither schema has: remove it from TABLE_RULES"
            ));
        }
    }
    let mut plan = Plan::default();
    for name in all {
        let Some(rule) = by_name.get(name.as_str()).copied() else {
            continue;
        };
        let (lite, pg) = (sqlite.get(name), postgres.get(name));
        match rule {
            TableRule::Unclassified { .. } | TableRule::NotMigrated { .. } => {
                if pg.is_some() {
                    problems.push(format!(
                        "table {name} is {} but PostgreSQL has it: give it a copy rule",
                        rule_text(&rule)
                    ));
                } else {
                    plan.unclassified.push(name.clone());
                }
                continue;
            }
            TableRule::TargetOnly { .. } => {
                if lite.is_some() {
                    problems.push(format!(
                        "table {name} is target-only but SQLite has it: give it a copy rule"
                    ));
                } else {
                    plan.target_only.push(name.clone());
                }
                continue;
            }
            _ => {}
        }
        let (Some(lite), Some(pg)) = (lite, pg) else {
            if lite.is_none() {
                // A SQLite database can lack a table PostgreSQL has: SDS30
                // drops the blind-index tables (chat_blind_index,
                // chat_fts_snapshots, history_blind_index) when they are
                // small. Skipped, or refused when PostgreSQL holds rows (the
                // preflight decides).
                plan.absent_from_sqlite.push(name.clone());
            } else {
                problems.push(format!(
                    "table {name} has a copy rule and SQLite has it, but PostgreSQL does not: the schemas disagree"
                ));
            }
            continue;
        };
        match plan_table(name, rule, lite, pg) {
            Ok(table) => {
                plan.tables.insert(name.clone(), table);
            }
            Err(mut table_problems) => problems.append(&mut table_problems),
        }
    }
    if problems.is_empty() {
        let copied: BTreeSet<String> = plan.tables.keys().cloned().collect();
        match schema::parents_first(postgres, &copied) {
            Ok(order) => plan.order = order,
            Err(cycle) => problems.push(cycle),
        }
    }
    if problems.is_empty() {
        Ok(plan)
    } else {
        Err(problems)
    }
}

/// The key the two sides are merged on: unique on both, made of columns both
/// sides have.
///
/// The PostgreSQL schema keys some tables by more columns than SQLite does
/// (`org_id` and `owner_user_id` added to the chat sync tables), and keys
/// `tenant_data_keys` by `tenant_id`, which a trigger mirrors from `org_id`.
/// With mirrored columns read as their source, when one key contains the other
/// the larger one is unique on both sides (a superset of a unique key is
/// unique) and is the merge key; keys that do not nest are refused. Each
/// side's own primary key stays the conflict target of its upserts.
fn merge_key(
    sqlite_key: &[String],
    postgres_key: &[String],
    mirrors: &[(String, String)],
) -> Result<Vec<String>, String> {
    let resolved: Vec<String> = postgres_key
        .iter()
        .map(|column| {
            mirrors
                .iter()
                .find(|(mirror, _)| mirror == column)
                .map_or_else(|| column.clone(), |(_, from)| from.clone())
        })
        .collect();
    let lite: BTreeSet<&String> = sqlite_key.iter().collect();
    let pg: BTreeSet<&String> = resolved.iter().collect();
    if pg.is_superset(&lite) {
        Ok(resolved)
    } else if lite.is_superset(&pg) {
        Ok(sqlite_key.to_vec())
    } else {
        Err(format!(
            "the primary keys do not nest (SQLite {sqlite_key:?}, PostgreSQL {postgres_key:?}), so no key is unique on both sides"
        ))
    }
}

fn plan_table(
    name: &str,
    rule: TableRule,
    lite: &Table,
    pg: &Table,
) -> Result<TablePlan, Vec<String>> {
    let mut problems = Vec::new();
    let mut columns = Vec::new();
    for column in &lite.columns {
        match pg.column(&column.name) {
            Some(pg_column) => match Codec::for_pair(&column.declared, &pg_column.declared) {
                Some(codec) => columns.push(PlanColumn {
                    name: column.name.clone(),
                    codec,
                }),
                None => problems.push(format!(
                    "{name}.{}: no codec for SQLite {} -> PostgreSQL {} (hub_migrate::codec::Codec::for_pair)",
                    column.name, column.declared, pg_column.declared
                )),
            },
            None => match column_rule(name, &column.name) {
                Some(ColumnRuleKind::SqliteOnlyDropped { .. }) => {}
                _ => problems.push(format!(
                    "{name}.{}: SQLite has the column and PostgreSQL does not, and no COLUMN_RULES entry says why",
                    column.name
                )),
            },
        }
    }
    let mut mirrors = Vec::new();
    for column in &pg.columns {
        if lite.column(&column.name).is_some() || column.generated {
            continue;
        }
        // A column the catalog keeps equal to a copied column (a CHECK or a
        // trigger, `Table::equal_pairs`) is a mirror; any other column only
        // PostgreSQL has is unclassified and refused by name, so a future
        // independent column is never filled from a look-alike.
        let source = pg
            .equal_pairs
            .iter()
            .filter(|(a, _)| a == &column.name)
            .map(|(_, b)| b)
            .find(|b| lite.column(b).is_some());
        match source {
            Some(from) => mirrors.push((column.name.clone(), from.clone())),
            None => problems.push(format!(
                "{name}.{}: unclassified: PostgreSQL has the column and SQLite does not, it is not generated, and no CHECK or trigger keeps it equal to a copied column",
                column.name
            )),
        }
    }
    let merge = match merge_key(&lite.primary_key, &pg.primary_key, &mirrors) {
        Ok(merge) => merge,
        Err(problem) => {
            problems.push(format!("{name}: {problem}"));
            Vec::new()
        }
    };
    let mut key = Vec::new();
    for column in &merge {
        match columns.iter().position(|c| &c.name == column) {
            Some(index) if columns[index].codec.orders_as_key() => key.push(index),
            Some(index) => problems.push(format!(
                "{name}.{column}: a {:?} column cannot be a merge key",
                columns[index].codec
            )),
            None => problems.push(format!("{name}.{column}: the key column is not copied")),
        }
    }
    match rule {
        TableRule::ReplaceWhole if !pg.primary_key.is_empty() => problems.push(format!(
            "{name}: replace-whole is for tables without a primary key; this one has one"
        )),
        TableRule::Full | TableRule::AppendOnly { .. } | TableRule::UpdatedAt { .. }
            if pg.primary_key.is_empty() =>
        {
            problems.push(format!(
                "{name}: no primary key, so only replace-whole can copy it"
            ))
        }
        TableRule::AppendOnly { key: growing } => {
            let single_int = pg.primary_key.len() == 1
                && pg.primary_key[0] == growing
                && columns.iter().any(|c| c.name == growing && matches!(c.codec, Codec::Int(_)));
            if !single_int {
                problems.push(format!(
                    "{name}: append-only needs {growing} to be the whole primary key and an integer"
                ));
            }
        }
        TableRule::UpdatedAt { column } => {
            if !columns.iter().any(|c| c.name == column && c.codec == Codec::Timestamp) {
                problems.push(format!(
                    "{name}: updated-at needs {column} to be a copied timestamp column"
                ));
            }
        }
        _ => {}
    }
    let mut self_reference = None;
    for foreign_key in &pg.foreign_keys {
        if foreign_key.parent != name {
            continue;
        }
        if foreign_key.parent_columns != pg.primary_key {
            problems.push(format!(
                "{name}: a self-reference to columns other than the primary key ({:?})",
                foreign_key.parent_columns
            ));
            continue;
        }
        let indexes: Option<Vec<usize>> = foreign_key
            .columns
            .iter()
            .map(|c| columns.iter().position(|p| &p.name == c))
            .collect();
        match indexes {
            Some(indexes) => self_reference = Some(indexes),
            None => problems.push(format!("{name}: a self-referencing column is not copied")),
        }
    }
    if problems.is_empty() {
        Ok(TablePlan {
            name: name.to_string(),
            rule,
            columns,
            key,
            conflict_postgres: pg.primary_key.clone(),
            conflict_sqlite: lite.primary_key.clone(),
            self_reference,
            mirrors,
        })
    } else {
        Err(problems)
    }
}

// ---------------------------------------------------------------------------
// Both databases behind one interface
// ---------------------------------------------------------------------------

// A run holds exactly two of these (source and target), so the size gap
// between the two connection types costs nothing worth an indirection.
#[allow(clippy::large_enum_variant)]
enum Db {
    Sqlite(sqlx::SqliteConnection),
    Postgres(sqlx::PgConnection),
}

/// Which rows a read selects.
enum Filter {
    All,
    /// `UpdatedAt`: the column at or after the instant.
    Since(String, DateTime<Utc>),
}

impl Db {
    fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    fn key_expr(&self, plan: &TablePlan, index: usize) -> String {
        let column = &plan.columns[index];
        let quoted = quote(&column.name);
        match (self, column.codec) {
            (Self::Sqlite(_), Codec::Uuid) => format!("lower({quoted})"),
            (Self::Postgres(_), Codec::Text) => format!("{quoted} COLLATE \"C\""),
            _ => quoted,
        }
    }

    fn order_by(&self, plan: &TablePlan) -> String {
        plan.key
            .iter()
            .map(|&i| {
                let column = &plan.columns[i];
                match self {
                    Self::Sqlite(_) => column.codec.sqlite_order_term(&quote(&column.name)),
                    Self::Postgres(_) => column.codec.postgres_order_term(&quote(&column.name)),
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Up to `limit` rows after `after` in key order: all columns, or the key
    /// columns only.
    async fn page(
        &mut self,
        plan: &TablePlan,
        keys_only: bool,
        after: Option<&[Canon]>,
        filter: &Filter,
        limit: usize,
    ) -> Result<Vec<Vec<Canon>>, MigrateError> {
        let selected: Vec<usize> = if keys_only {
            plan.key.clone()
        } else {
            (0..plan.columns.len()).collect()
        };
        let list = selected
            .iter()
            .map(|&i| quote(&plan.columns[i].name))
            .collect::<Vec<_>>()
            .join(", ");
        let mut conditions = Vec::new();
        let mut placeholder = 0usize;
        let mut next = |this: &Self| {
            placeholder += 1;
            if this.is_postgres() {
                format!("${placeholder}")
            } else {
                "?".to_string()
            }
        };
        if after.is_some() {
            let exprs: Vec<String> = plan.key.iter().map(|&i| self.key_expr(plan, i)).collect();
            let marks: Vec<String> = plan.key.iter().map(|_| next(self)).collect();
            conditions.push(format!("({}) > ({})", exprs.join(", "), marks.join(", ")));
        }
        if let Filter::Since(column, _) = filter {
            let mark = next(self);
            conditions.push(match self {
                Self::Sqlite(_) => format!("julianday({}) >= julianday({mark})", quote(column)),
                Self::Postgres(_) => format!("{} >= {mark}", quote(column)),
            });
        }
        let statement = format!(
            "SELECT {list} FROM {} {} ORDER BY {} LIMIT {limit}",
            quote(&plan.name),
            if conditions.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", conditions.join(" AND "))
            },
            self.order_by(plan),
        );
        let codecs: Vec<Codec> = selected.iter().map(|&i| plan.columns[i].codec).collect();
        let key_codecs: Vec<Codec> = plan.key.iter().map(|&i| plan.columns[i].codec).collect();
        let rows = match self {
            Self::Sqlite(connection) => {
                let mut query = sqlx::query(&statement);
                if let Some(after) = after {
                    for (value, codec) in after.iter().zip(&key_codecs) {
                        query = bind_key_sqlite(query, value, *codec);
                    }
                }
                if let Filter::Since(_, instant) = filter {
                    query = query.bind(instant.to_rfc3339());
                }
                let rows = query
                    .fetch_all(&mut *connection)
                    .await
                    .map_err(sql(format!("read {} from SQLite", plan.name)))?;
                rows.iter()
                    .map(|row| {
                        codecs
                            .iter()
                            .enumerate()
                            .map(|(i, codec)| {
                                codec::decode_sqlite(row, i, *codec).map_err(|reason| {
                                    table_error(
                                        &plan.name,
                                        format!("{}: {reason}", plan.columns[selected[i]].name),
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            Self::Postgres(connection) => {
                let mut query = sqlx::query(&statement);
                if let Some(after) = after {
                    for (value, codec) in after.iter().zip(&key_codecs) {
                        query = bind_key_postgres(query, value, *codec);
                    }
                }
                if let Filter::Since(_, instant) = filter {
                    query = query.bind(*instant);
                }
                let rows = query
                    .fetch_all(&mut *connection)
                    .await
                    .map_err(sql(format!("read {} from PostgreSQL", plan.name)))?;
                rows.iter()
                    .map(|row| {
                        codecs
                            .iter()
                            .enumerate()
                            .map(|(i, codec)| {
                                codec::decode_postgres(row, i, *codec).map_err(|reason| {
                                    table_error(
                                        &plan.name,
                                        format!("{}: {reason}", plan.columns[selected[i]].name),
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        Ok(rows)
    }

    /// Every row, unordered (for tables without a key).
    async fn all_rows(&mut self, plan: &TablePlan) -> Result<Vec<Vec<Canon>>, MigrateError> {
        let list = plan.columns.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join(", ");
        let statement = format!("SELECT {list} FROM {}", quote(&plan.name));
        match self {
            Self::Sqlite(connection) => {
                let rows = sqlx::query(&statement)
                    .fetch_all(&mut *connection)
                    .await
                    .map_err(sql(format!("read {} from SQLite", plan.name)))?;
                rows.iter()
                    .map(|row| {
                        plan.columns
                            .iter()
                            .enumerate()
                            .map(|(i, c)| {
                                codec::decode_sqlite(row, i, c.codec).map_err(|reason| {
                                    table_error(&plan.name, format!("{}: {reason}", c.name))
                                })
                            })
                            .collect()
                    })
                    .collect()
            }
            Self::Postgres(connection) => {
                let rows = sqlx::query(&statement)
                    .fetch_all(&mut *connection)
                    .await
                    .map_err(sql(format!("read {} from PostgreSQL", plan.name)))?;
                rows.iter()
                    .map(|row| {
                        plan.columns
                            .iter()
                            .enumerate()
                            .map(|(i, c)| {
                                codec::decode_postgres(row, i, c.codec).map_err(|reason| {
                                    table_error(&plan.name, format!("{}: {reason}", c.name))
                                })
                            })
                            .collect()
                    })
                    .collect()
            }
        }
    }

    fn batch_limit(&self, plan: &TablePlan, wanted: usize) -> usize {
        let parameters = if self.is_postgres() {
            POSTGRES_MAX_PARAMETERS
        } else {
            SQLITE_MAX_PARAMETERS
        };
        wanted.min(parameters / plan.columns.len().max(1)).max(1)
    }

    /// Insert or update `rows` by primary key.
    async fn upsert(&mut self, plan: &TablePlan, rows: &[Vec<Canon>]) -> Result<(), MigrateError> {
        if rows.is_empty() {
            return Ok(());
        }
        // The columns written, each with the index of the copied value it
        // takes: every copied column, and on PostgreSQL every mirror column,
        // written with its source column's value. The tool writes mirrors
        // itself rather than relying on a trigger: not every table with
        // `tenant_id` has the mirroring trigger, and its CHECK requires the
        // two to be equal (`start_token_uses`, found 2026-12-01).
        let mut written: Vec<(String, usize)> =
            plan.columns.iter().enumerate().map(|(i, c)| (c.name.clone(), i)).collect();
        if self.is_postgres() {
            for (mirror, from) in &plan.mirrors {
                let source =
                    plan.columns.iter().position(|c| &c.name == from).ok_or_else(|| {
                        table_error(
                            &plan.name,
                            format!("{mirror} mirrors {from}, which is not copied"),
                        )
                    })?;
                written.push((mirror.clone(), source));
            }
        }
        let columns = written.iter().map(|(name, _)| quote(name)).collect::<Vec<_>>().join(", ");
        let target = if self.is_postgres() {
            &plan.conflict_postgres
        } else {
            &plan.conflict_sqlite
        };
        let keys = target.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ");
        let key_names: Vec<&String> = plan.key.iter().map(|&i| &plan.columns[i].name).collect();
        let updates = written
            .iter()
            .filter(|(name, _)| !key_names.contains(&name) && !target.contains(name))
            .map(|(name, _)| format!("{0} = excluded.{0}", quote(name)))
            .collect::<Vec<_>>()
            .join(", ");
        let conflict = if target.is_empty() {
            String::new()
        } else if updates.is_empty() {
            format!(" ON CONFLICT ({keys}) DO NOTHING")
        } else {
            format!(" ON CONFLICT ({keys}) DO UPDATE SET {updates}")
        };
        let head = format!("INSERT INTO {} ({columns}) ", quote(&plan.name));
        let mut failure: Option<String> = None;
        match self {
            Self::Postgres(connection) => {
                let mut builder = sqlx::QueryBuilder::<sqlx::Postgres>::new(head);
                builder.push_values(rows, |mut separated, row| {
                    for (name, source) in &written {
                        let codec = plan.columns[*source].codec;
                        if let Err(reason) =
                            codec::bind_postgres(&mut separated, &row[*source], codec)
                        {
                            failure.get_or_insert(format!("{name}: {reason}"));
                        }
                    }
                });
                builder.push(&conflict);
                if let Some(reason) = failure {
                    return Err(table_error(&plan.name, reason));
                }
                builder.build().execute(&mut *connection).await.map_err(sql(format!(
                    "write {} rows of {} to PostgreSQL",
                    rows.len(),
                    plan.name
                )))?;
            }
            Self::Sqlite(connection) => {
                let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(head);
                builder.push_values(rows, |mut separated, row| {
                    for (value, column) in row.iter().zip(&plan.columns) {
                        if let Err(reason) = codec::bind_sqlite(&mut separated, value, column.codec)
                        {
                            failure.get_or_insert(format!("{}: {reason}", column.name));
                        }
                    }
                });
                builder.push(&conflict);
                if let Some(reason) = failure {
                    return Err(table_error(&plan.name, reason));
                }
                builder.build().execute(&mut *connection).await.map_err(sql(format!(
                    "write {} rows of {} to SQLite",
                    rows.len(),
                    plan.name
                )))?;
            }
        }
        Ok(())
    }

    /// Delete the rows with these keys.
    async fn delete(&mut self, plan: &TablePlan, keys: &[Vec<Canon>]) -> Result<(), MigrateError> {
        if keys.is_empty() {
            return Ok(());
        }
        let exprs = plan.key.iter().map(|&i| self.key_expr(plan, i)).collect::<Vec<_>>().join(", ");
        let head = format!("DELETE FROM {} WHERE ({exprs}) IN (", quote(&plan.name));
        let key_codecs: Vec<Codec> = plan.key.iter().map(|&i| plan.columns[i].codec).collect();
        let mut failure: Option<String> = None;
        match self {
            Self::Postgres(connection) => {
                let mut builder = sqlx::QueryBuilder::<sqlx::Postgres>::new(head);
                builder.push_values(keys, |mut separated, key| {
                    for (value, codec) in key.iter().zip(&key_codecs) {
                        if let Err(reason) = codec::bind_postgres(&mut separated, value, *codec) {
                            failure.get_or_insert(reason);
                        }
                    }
                });
                builder.push(")");
                if let Some(reason) = failure {
                    return Err(table_error(&plan.name, reason));
                }
                builder.build().execute(&mut *connection).await.map_err(sql(format!(
                    "delete {} rows of {} from PostgreSQL",
                    keys.len(),
                    plan.name
                )))?;
            }
            Self::Sqlite(connection) => {
                let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(head);
                builder.push_values(keys, |mut separated, key| {
                    for (value, codec) in key.iter().zip(&key_codecs) {
                        // The key expression lowercases UUIDs; compare text.
                        let bound = match value {
                            Canon::Uuid(uuid) => Canon::Text(uuid.hyphenated().to_string()),
                            other => other.clone(),
                        };
                        let codec = if *codec == Codec::Uuid {
                            Codec::Text
                        } else {
                            *codec
                        };
                        if let Err(reason) = codec::bind_sqlite(&mut separated, &bound, codec) {
                            failure.get_or_insert(reason);
                        }
                    }
                });
                builder.push(")");
                if let Some(reason) = failure {
                    return Err(table_error(&plan.name, reason));
                }
                builder.build().execute(&mut *connection).await.map_err(sql(format!(
                    "delete {} rows of {} from SQLite",
                    keys.len(),
                    plan.name
                )))?;
            }
        }
        Ok(())
    }

    /// Delete every row (for tables without a key).
    async fn clear(&mut self, plan: &TablePlan) -> Result<(), MigrateError> {
        let statement = format!("DELETE FROM {}", quote(&plan.name));
        match self {
            Self::Postgres(connection) => connection.execute(statement.as_str()).await,
            Self::Sqlite(connection) => {
                connection.execute(statement.as_str()).await.map(|_| Default::default())
            }
        }
        .map(|_| ())
        .map_err(sql(format!("clear {}", plan.name)))
    }

    /// The largest value of an integer key column.
    async fn max_key(
        &mut self,
        plan: &TablePlan,
        column: &str,
    ) -> Result<Option<i64>, MigrateError> {
        let statement = format!("SELECT max({}) FROM {}", quote(column), quote(&plan.name));
        let value: Option<i64> = match self {
            Self::Postgres(connection) => {
                let row = sqlx::query(&statement)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(sql(format!("read the largest key of {}", plan.name)))?;
                // The column may be integer or bigint.
                row.try_get::<Option<i64>, _>(0)
                    .or_else(|_| row.try_get::<Option<i32>, _>(0).map(|v| v.map(i64::from)))
                    .map_err(sql(format!("decode the largest key of {}", plan.name)))?
            }
            Self::Sqlite(connection) => sqlx::query_scalar(&statement)
                .fetch_one(&mut *connection)
                .await
                .map_err(sql(format!("read the largest key of {}", plan.name)))?,
        };
        Ok(value)
    }

    async fn count(&mut self, table: &str) -> Result<u64, MigrateError> {
        let statement = format!("SELECT count(*) FROM {}", quote(table));
        let count: i64 = match self {
            Self::Postgres(connection) => {
                sqlx::query_scalar(&statement).fetch_one(&mut *connection).await
            }
            Self::Sqlite(connection) => {
                sqlx::query_scalar(&statement).fetch_one(&mut *connection).await
            }
        }
        .map_err(sql(format!("count {table}")))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

fn bind_key_sqlite<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    value: &Canon,
    codec: Codec,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    match (value, codec) {
        (Canon::Int(v), _) => query.bind(*v),
        (Canon::Text(v), _) => query.bind(v.clone()),
        (Canon::Uuid(v), _) => query.bind(v.hyphenated().to_string()),
        (Canon::Bytes(v), _) => query.bind(v.clone()),
        _ => query.bind(Option::<String>::None),
    }
}

fn bind_key_postgres<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    value: &Canon,
    codec: Codec,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match (value, codec) {
        (Canon::Int(v), Codec::Int(codec::IntWidth::I32)) => {
            query.bind(i32::try_from(*v).unwrap_or(i32::MAX))
        }
        (Canon::Int(v), Codec::Int(codec::IntWidth::I16)) => {
            query.bind(i16::try_from(*v).unwrap_or(i16::MAX))
        }
        (Canon::Int(v), _) => query.bind(*v),
        (Canon::Text(v), _) => query.bind(v.clone()),
        (Canon::Uuid(v), _) => query.bind(*v),
        (Canon::Bytes(v), _) => query.bind(v.clone()),
        _ => query.bind(Option::<String>::None),
    }
}

/// Reads one side of a table in key order, a page at a time, and refuses a
/// side whose order does not match the canonical one (a merge out of step
/// would copy wrongly).
struct Cursor {
    keys_only: bool,
    buffer: std::collections::VecDeque<Vec<Canon>>,
    last: Option<Vec<Canon>>,
    done: bool,
    page: usize,
}

impl Cursor {
    fn new(keys_only: bool, page: usize) -> Self {
        Self {
            keys_only,
            buffer: Default::default(),
            last: None,
            done: false,
            page,
        }
    }

    async fn peek(
        &mut self,
        db: &mut Db,
        plan: &TablePlan,
        filter: &Filter,
    ) -> Result<Option<&Vec<Canon>>, MigrateError> {
        if self.buffer.is_empty() && !self.done {
            let after = self.last.as_ref().map(|row| {
                if self.keys_only {
                    row.clone()
                } else {
                    plan.key_of(row)
                }
            });
            let rows = db.page(plan, self.keys_only, after.as_deref(), filter, self.page).await?;
            if rows.len() < self.page {
                self.done = true;
            }
            let mut previous = after;
            for row in &rows {
                let key = if self.keys_only {
                    row.clone()
                } else {
                    plan.key_of(row)
                };
                if previous
                    .as_ref()
                    .is_some_and(|previous| key_cmp(previous, &key) != std::cmp::Ordering::Less)
                {
                    let previous = previous.as_ref().expect("checked");
                    return Err(table_error(
                        &plan.name,
                        format!(
                            "the {} side does not return keys in the canonical order ({previous:?} then {key:?}); the merge would walk out of step",
                            if db.is_postgres() {
                                "PostgreSQL"
                            } else {
                                "SQLite"
                            }
                        ),
                    ));
                }
                previous = Some(key);
            }
            self.buffer.extend(rows);
        }
        Ok(self.buffer.front())
    }

    fn advance(&mut self) {
        if let Some(row) = self.buffer.pop_front() {
            self.last = Some(row);
        }
    }

    fn key(&self, plan: &TablePlan, row: &[Canon]) -> Vec<Canon> {
        if self.keys_only {
            row.to_vec()
        } else {
            plan.key_of(row)
        }
    }
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// The merge key of every copied table, as the plan of a run would choose it
/// from these two schemas (tests pin the schema facts the choice rests on).
///
/// # Errors
///
/// The plan's refusals.
#[doc(hidden)]
pub fn merge_keys(
    sqlite: &Schema,
    postgres: &Schema,
) -> Result<BTreeMap<String, Vec<String>>, Vec<String>> {
    let plan = build_plan(sqlite, postgres, TABLE_RULES)?;
    Ok(plan
        .tables
        .into_iter()
        .map(|(name, table)| {
            let key = table.key.iter().map(|&i| table.columns[i].name.clone()).collect();
            (name, key)
        })
        .collect())
}

/// Run the copy between the SQLite database at `sqlite_path` and the
/// PostgreSQL database at `postgres_url`, in `direction`.
///
/// # Errors
///
/// [`MigrateError::Refused`] before anything is written; otherwise the first
/// failure, after which a new run with the same arguments resumes.
pub async fn migrate(
    sqlite_path: &Path,
    postgres_url: &str,
    direction: Direction,
    options: &MigrateOptions,
) -> Result<MigrateReport, MigrateError> {
    migrate_with_rules(sqlite_path, postgres_url, direction, options, TABLE_RULES).await
}

/// [`migrate`] with a rule set of the caller's (tests).
#[doc(hidden)]
pub async fn migrate_with_rules(
    sqlite_path: &Path,
    postgres_url: &str,
    direction: Direction,
    options: &MigrateOptions,
    rules: &[(&str, TableRule)],
) -> Result<MigrateReport, MigrateError> {
    let started = Instant::now();
    let forward = direction == Direction::SqliteToPostgres;

    // 1. The SQLite side, through the server's keyed connect, and its schema:
    // a wrong key, or a table without a rule, stops here, before the
    // PostgreSQL side is touched.
    let mut lite = open_sqlite(sqlite_path, forward).await?;
    if forward {
        lite.execute("BEGIN").await.map_err(sql("start the SQLite read snapshot"))?;
    }
    let sqlite_schema = schema::read_sqlite(&mut lite).await.map_err(sql(format!(
        "read the schema of {} (a wrong or missing database key fails here)",
        sqlite_path.display()
    )))?;
    let known: BTreeSet<&str> = rules.iter().map(|(name, _)| *name).collect();
    let missing: Vec<String> = sqlite_schema
        .keys()
        .filter(|name| !known.contains(name.as_str()))
        .map(|name| format!("table {name} has no delta rule (hub_migrate::rules::TABLE_RULES): decide how it is copied before the tool runs"))
        .collect();
    if !missing.is_empty() {
        return Err(MigrateError::Refused(missing));
    }

    // 2. The PostgreSQL side: a cutover target is migrated by the server's
    // own migrations first; a rollback source is read as it is.
    if forward {
        let migrated = crate::Database::open_single_owner_postgres(
            postgres_url,
            &crate::PoolConfig {
                max_connections: 1,
                ..Default::default()
            },
        )
        .await?;
        migrated.close().await;
    }
    let mut pg = sqlx::postgres::PgConnectOptions::from_str(postgres_url)
        .map_err(sql("parse the PostgreSQL URL"))?
        .disable_statement_logging()
        .connect()
        .await
        .map_err(sql("connect to PostgreSQL"))?;
    if !forward {
        pg.execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(sql("start the PostgreSQL read snapshot"))?;
    }
    let postgres_schema = schema::read_postgres(&mut pg)
        .await
        .map_err(sql("read the PostgreSQL schema"))?;
    let plan =
        build_plan(&sqlite_schema, &postgres_schema, rules).map_err(MigrateError::Refused)?;

    let (mut source, mut target) = if forward {
        (Db::Sqlite(lite), Db::Postgres(pg))
    } else {
        (Db::Postgres(pg), Db::Sqlite(lite))
    };
    let mut report = MigrateReport::default();

    // 3. Preflight: unclassified tables with rows, and orphans.
    let mut refusals = Vec::new();
    let sqlite_side = if forward { &mut source } else { &mut target };
    for table in &plan.unclassified {
        let rows = sqlite_side.count(table).await?;
        if rows > 0 && !options.accept_unmigrated.contains(table) {
            let why = match rules.iter().find(|(name, _)| name == table).map(|(_, rule)| *rule) {
                Some(TableRule::NotMigrated { because }) => {
                    format!("it is not migrated, because {because}")
                }
                _ => "its copy is not decided (rules::TableRule::Unclassified)".to_string(),
            };
            refusals.push(format!(
                "table {table} holds {rows} rows and PostgreSQL has no such table; {why}. Pass --accept-unmigrated {table} to leave them behind knowingly"
            ));
        } else if rows > 0 {
            report.left_behind.push((table.clone(), rows));
        }
    }
    // A table only PostgreSQL has: refused when it holds rows (they would be
    // neither copied nor reconciled), unless the operator names it; skipped
    // with a note when it is empty.
    let pg_side = if forward { &mut target } else { &mut source };
    for table in &plan.absent_from_sqlite {
        let rows = pg_side.count(table).await?;
        if rows > 0 && !options.accept_unmigrated.contains(table) {
            refusals.push(format!(
                "table {table} is absent from the SQLite database (SDS30 drops small blind-index tables) but PostgreSQL holds {rows} rows of it, which this run would neither copy nor reconcile. Pass --accept-unmigrated {table} to leave them as they are"
            ));
        } else {
            report.absent_from_sqlite.push((table.clone(), rows));
        }
    }
    let sqlite_side = if forward { &mut source } else { &mut target };
    if forward {
        refusals.extend(orphans(sqlite_side, &plan, &postgres_schema).await?);
    }
    if !refusals.is_empty() {
        return Err(MigrateError::Refused(refusals));
    }

    // 4. Progress, on a PostgreSQL target, in a schema of the tool's own.
    let fingerprint = source_fingerprint(sqlite_path, direction, options.delta_since);
    let finished: BTreeSet<String> = match &mut target {
        Db::Postgres(connection) => {
            connection
                .execute(
                    format!(
                        "CREATE SCHEMA IF NOT EXISTS {PROGRESS_SCHEMA}; \
                         CREATE TABLE IF NOT EXISTS {PROGRESS_SCHEMA}.finished_tables (\
                           fingerprint text NOT NULL, table_name text NOT NULL, \
                           finished_at timestamptz NOT NULL DEFAULT now(), \
                           PRIMARY KEY (fingerprint, table_name))"
                    )
                    .as_str(),
                )
                .await
                .map_err(sql("create the tool's progress schema"))?;
            sqlx::query_scalar(&format!(
                "SELECT table_name FROM {PROGRESS_SCHEMA}.finished_tables WHERE fingerprint = $1"
            ))
            .bind(&fingerprint)
            .fetch_all(&mut *connection)
            .await
            .map_err(sql("read the tool's progress"))?
            .into_iter()
            .collect()
        }
        Db::Sqlite(connection) => {
            // A rollback target: SQLite's own foreign keys are off on this
            // connection, the PostgreSQL source having enforced them.
            connection
                .execute("PRAGMA foreign_keys = OFF")
                .await
                .map_err(sql("turn off foreign keys on the SQLite target"))?;
            BTreeSet::new()
        }
    };

    let mut batches = 0usize;
    let mut timings: BTreeMap<String, TableReport> = BTreeMap::new();
    for name in &plan.order {
        let table = &plan.tables[name];
        timings.insert(
            name.clone(),
            TableReport {
                table: name.clone(),
                rule: rule_text(&table.rule),
                resumed: finished.contains(name),
                ..Default::default()
            },
        );
    }

    // 5. Deletes, children first.
    for name in plan.order.iter().rev() {
        if finished.contains(name) {
            continue;
        }
        let table = &plan.tables[name];
        let started = Instant::now();
        let deleted =
            reconcile_keys(&mut source, &mut target, table, options, &mut batches).await?;
        let entry = timings.get_mut(name).expect("planned");
        entry.deleted += deleted;
        entry.elapsed += started.elapsed();
    }

    // 6. Copies, parents first.
    for name in &plan.order {
        if finished.contains(name) {
            continue;
        }
        let table = &plan.tables[name];
        let started = Instant::now();
        let (written, deleted) =
            copy_table(&mut source, &mut target, table, options, &mut batches).await?;
        let entry = timings.get_mut(name).expect("planned");
        entry.written += written;
        entry.deleted += deleted;
        entry.elapsed += started.elapsed();
        if let Db::Postgres(connection) = &mut target {
            sqlx::query(&format!(
                "INSERT INTO {PROGRESS_SCHEMA}.finished_tables (fingerprint, table_name) VALUES ($1, $2) ON CONFLICT DO NOTHING"
            ))
            .bind(&fingerprint)
            .bind(name)
            .execute(&mut *connection)
            .await
            .map_err(sql("record the tool's progress"))?;
        }
    }

    // 7. Sequences: a serial or identity column now holds the source's ids,
    // so its sequence moves past them, or the hub's next insert without an id
    // collides with a copied row. Every copied table, full copy or delta, and
    // also on a resumed run whose tables were all skipped.
    if let Db::Postgres(connection) = &mut target {
        advance_sequences(connection, &plan).await?;
    }

    // 8. Verification.
    if options.verify {
        let mut mismatches = Vec::new();
        for name in &plan.order {
            let table = &plan.tables[name];
            let (source_count, source_hash) = digest(&mut source, table).await?;
            let (target_count, target_hash) = digest(&mut target, table).await?;
            if (source_count, source_hash) != (target_count, target_hash) {
                mismatches.push(format!(
                    "{name}: source {source_count} rows, target {target_count} rows, content {}",
                    if source_hash == target_hash {
                        "equal"
                    } else {
                        "differs"
                    }
                ));
            } else if let Some(entry) = timings.get_mut(name) {
                entry.verified_rows = Some(source_count);
            }
        }
        let pg_side = if forward { &mut target } else { &mut source };
        if let Db::Postgres(connection) = pg_side {
            for table in plan.tables.values() {
                for (column, from) in &table.mirrors {
                    let wrong: i64 = sqlx::query_scalar(&format!(
                        "SELECT count(*) FROM {} WHERE {} IS NULL OR {} IS DISTINCT FROM {}",
                        quote(&table.name),
                        quote(column),
                        quote(column),
                        quote(from)
                    ))
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(sql(format!("check {}.{column}", table.name)))?;
                    if wrong > 0 {
                        mismatches.push(format!(
                            "{}.{column}: {wrong} rows where the trigger did not mirror {from}",
                            table.name
                        ));
                    }
                }
            }
        }
        if !mismatches.is_empty() {
            return Err(MigrateError::Mismatch(mismatches));
        }
    }

    let pg_side = if forward { &mut target } else { &mut source };
    for table in &plan.target_only {
        let rows = pg_side.count(table).await?;
        report.target_only.push((table.clone(), rows));
    }

    // 9. A clean finish: the progress schema goes, and the source snapshot ends.
    match &mut target {
        Db::Postgres(connection) => {
            connection
                .execute(format!("DROP SCHEMA IF EXISTS {PROGRESS_SCHEMA} CASCADE").as_str())
                .await
                .map_err(sql("drop the tool's progress schema"))?;
        }
        Db::Sqlite(_) => {}
    }
    match &mut source {
        Db::Sqlite(connection) => {
            let _ = connection.execute("COMMIT").await;
        }
        Db::Postgres(connection) => {
            let _ = connection.execute("COMMIT").await;
        }
    }
    report.tables = plan.order.iter().filter_map(|name| timings.remove(name)).collect();
    report.elapsed = started.elapsed();
    Ok(report)
}

/// Move every sequence that feeds a serial or identity column of a copied
/// table to the column's largest value (`setval(..., max, true)`; an empty
/// table's sequence restarts at 1). The sequences are found in the catalog
/// at run time (`pg_get_serial_sequence`,
/// <https://www.postgresql.org/docs/17/functions-info.html>), so a column a
/// later migration turns serial is covered without a list.
async fn advance_sequences(
    connection: &mut sqlx::PgConnection,
    plan: &Plan,
) -> Result<(), MigrateError> {
    let fed: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text, \
                pg_get_serial_sequence(quote_ident(c.table_name), c.column_name) \
         FROM information_schema.columns c \
         WHERE c.table_schema = 'public' \
           AND pg_get_serial_sequence(quote_ident(c.table_name), c.column_name) IS NOT NULL",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(sql("find the serial and identity columns"))?;
    for (table, column, sequence) in fed {
        if !plan.tables.contains_key(&table) {
            continue;
        }
        let statement = format!(
            "SELECT setval($1::regclass, coalesce(max({column}), 1), max({column}) IS NOT NULL) FROM {table}",
            column = quote(&column),
            table = quote(&table),
        );
        sqlx::query(&statement)
            .bind(&sequence)
            .execute(&mut *connection)
            .await
            .map_err(sql(format!("advance the sequence of {table}.{column}")))?;
    }
    Ok(())
}

/// Open the SQLite database the way the server does: declared as the daemon
/// database and keyed through the server's own connect options. Read-only for
/// a cutover source; read-write (an existing file only) for a rollback target.
async fn open_sqlite(path: &Path, read_only: bool) -> Result<sqlx::SqliteConnection, MigrateError> {
    if !path.is_file() {
        return Err(MigrateError::Refused(vec![format!(
            "no SQLite database at {}",
            path.display()
        )]));
    }
    crate::daemon_db_key::declare_daemon_database(path);
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(read_only)
        .busy_timeout(Duration::from_secs(30))
        .disable_statement_logging();
    let options = crate::daemon_db_key::keyed_sqlite_connect_options(path, options).await?;
    let mut connection =
        options.connect().await.map_err(sql(format!("open {}", path.display())))?;
    if read_only {
        connection
            .execute("PRAGMA query_only = ON")
            .await
            .map_err(sql(format!("open {} read-only", path.display())))?;
    }
    Ok(connection)
}

/// The identity of the source a resume may trust: the file, its size and
/// modification time, the direction and the watermark.
fn source_fingerprint(path: &Path, direction: Direction, since: Option<DateTime<Utc>>) -> String {
    let mut hasher = Sha256::new();
    let canonical: PathBuf = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    hasher.update(canonical.to_string_lossy().as_bytes());
    if let Ok(metadata) = std::fs::metadata(path) {
        hasher.update(metadata.len().to_be_bytes());
        if let Some(since_epoch) = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        {
            hasher.update(since_epoch.as_nanos().to_be_bytes());
        }
    }
    hasher.update(format!("{direction:?} {since:?}").as_bytes());
    hex::encode(hasher.finalize())
}

/// Rows of the SQLite source that reference a row it does not have, by the
/// PostgreSQL schema's foreign keys (which the copy must satisfy).
async fn orphans(
    lite: &mut Db,
    plan: &Plan,
    postgres: &Schema,
) -> Result<Vec<String>, MigrateError> {
    let mut found = Vec::new();
    for (name, table) in &plan.tables {
        let Some(pg) = postgres.get(name) else {
            continue;
        };
        for key in &pg.foreign_keys {
            let Some(parent) = plan.tables.get(&key.parent) else {
                continue;
            };
            let child_columns: Result<Vec<String>, String> =
                key.columns.iter().map(|column| sqlite_counterpart(table, pg, column)).collect();
            let child_columns = match child_columns {
                Ok(columns) => columns,
                Err(problem) => {
                    found.push(format!(
                        "{name}: cannot check its reference to {} on the SQLite rows: {problem}",
                        key.parent
                    ));
                    continue;
                }
            };
            let expr = |plan: &TablePlan, alias: &str, column: &str| {
                let quoted = format!("{alias}.{}", quote(column));
                match plan.columns.iter().find(|c| c.name == column).map(|c| c.codec) {
                    Some(Codec::Uuid) => format!("lower({quoted})"),
                    _ => quoted,
                }
            };
            let not_null = child_columns
                .iter()
                .map(|c| format!("c.{} IS NOT NULL", quote(c)))
                .collect::<Vec<_>>()
                .join(" AND ");
            let matches = child_columns
                .iter()
                .zip(&key.parent_columns)
                .map(|(c, p)| format!("{} = {}", expr(parent, "p", p), expr(table, "c", c)))
                .collect::<Vec<_>>()
                .join(" AND ");
            let statement = format!(
                "SELECT count(*) FROM {} c WHERE {not_null} AND NOT EXISTS (SELECT 1 FROM {} p WHERE {matches})",
                quote(name),
                quote(&key.parent)
            );
            let Db::Sqlite(connection) = lite else {
                continue;
            };
            let count: i64 = sqlx::query_scalar(&statement)
                .fetch_one(&mut *connection)
                .await
                .map_err(sql(format!("check {name}'s references to {}", key.parent)))?;
            if count > 0 {
                found.push(format!(
                    "table {name} has {count} rows whose {:?} reference no row of {} ({:?}); PostgreSQL would refuse them. Repair or remove them in a copy, then run again",
                    key.columns, key.parent, key.parent_columns
                ));
            }
        }
    }
    Ok(found)
}

/// The SQLite column a PostgreSQL column of `table` corresponds to: itself
/// when copied, the source of a trigger mirror, or the column a generated
/// column is computed from when its expression is that column alone or that
/// column cast (the forms [`schema::read_postgres`] understands, tested in
/// `schema::tests`). Any other expression is refused by name, never guessed.
fn sqlite_counterpart(table: &TablePlan, pg: &Table, column: &str) -> Result<String, String> {
    if table.columns.iter().any(|c| c.name == column) {
        return Ok(column.to_string());
    }
    if let Some((_, from)) = table.mirrors.iter().find(|(mirror, _)| mirror == column) {
        return Ok(from.clone());
    }
    match pg.column(column) {
        Some(c) if c.generated => c
            .generated_from
            .clone()
            .ok_or_else(|| format!("generated column {column}: expression not understood")),
        _ => Err(format!("column {column} has no SQLite counterpart")),
    }
}

fn count_batch(batches: &mut usize, options: &MigrateOptions) -> Result<(), MigrateError> {
    *batches += 1;
    match options.stop_after_batches {
        Some(limit) if *batches >= limit => Err(MigrateError::Interrupted(*batches)),
        _ => Ok(()),
    }
}

/// Delete the target rows whose keys the source does not have.
async fn reconcile_keys(
    source: &mut Db,
    target: &mut Db,
    table: &TablePlan,
    options: &MigrateOptions,
    batches: &mut usize,
) -> Result<u64, MigrateError> {
    if table.key.is_empty() {
        return Ok(0);
    }
    let page = options.batch_rows.max(1) * 4;
    let mut from = Cursor::new(true, page);
    let mut to = Cursor::new(true, page);
    let mut doomed: Vec<Vec<Canon>> = Vec::new();
    let mut deleted = 0u64;
    let limit = target.batch_limit(table, options.batch_rows);
    loop {
        let source_key = from.peek(source, table, &Filter::All).await?.cloned();
        let target_key = to.peek(target, table, &Filter::All).await?.cloned();
        match (source_key, target_key) {
            (_, None) => break,
            (None, Some(extra)) => {
                doomed.push(extra);
                to.advance();
            }
            (Some(s), Some(t)) => match key_cmp(&s, &t) {
                std::cmp::Ordering::Less => from.advance(),
                std::cmp::Ordering::Equal => {
                    from.advance();
                    to.advance();
                }
                std::cmp::Ordering::Greater => {
                    doomed.push(t);
                    to.advance();
                }
            },
        }
        if doomed.len() >= limit {
            deleted += doomed.len() as u64;
            target.delete(table, &doomed).await?;
            doomed.clear();
            count_batch(batches, options)?;
        }
    }
    deleted += doomed.len() as u64;
    target.delete(table, &doomed).await?;
    Ok(deleted)
}

/// Copy one table by its rule: the rows that differ or are missing, as
/// `(written, deleted)`.
async fn copy_table(
    source: &mut Db,
    target: &mut Db,
    table: &TablePlan,
    options: &MigrateOptions,
    batches: &mut usize,
) -> Result<(u64, u64), MigrateError> {
    let limit = target.batch_limit(table, options.batch_rows);
    if table.rule == TableRule::ReplaceWhole {
        let source_rows = source.all_rows(table).await?;
        let target_rows = target.all_rows(table).await?;
        let mut a: Vec<[u8; 32]> = source_rows.iter().map(|r| row_hash(r)).collect();
        let mut b: Vec<[u8; 32]> = target_rows.iter().map(|r| row_hash(r)).collect();
        a.sort_unstable();
        b.sort_unstable();
        if a == b {
            return Ok((0, 0));
        }
        target.clear(table).await?;
        for chunk in source_rows.chunks(limit) {
            target.upsert(table, chunk).await?;
            count_batch(batches, options)?;
        }
        return Ok((source_rows.len() as u64, target_rows.len() as u64));
    }

    // The delta rules read only the source rows past the watermark and write
    // them without comparing; deletes were reconciled already.
    let delta = match (table.rule, options.delta_since) {
        (TableRule::AppendOnly { key }, Some(_)) => {
            Some((target.max_key(table, key).await?, Filter::All))
        }
        (TableRule::UpdatedAt { column }, Some(since)) => {
            Some((None, Filter::Since(column.to_string(), since)))
        }
        _ => None,
    };
    let mut pending: Vec<Vec<Canon>> = Vec::new();
    let mut held: Vec<Vec<Canon>> = Vec::new();
    let mut written = 0u64;
    let mut deleted = 0u64;
    let self_referencing = table.self_reference.is_some();

    if let Some((max_key, filter)) = delta {
        let mut from = Cursor::new(false, options.batch_rows.max(1));
        if let Some(max_key) = max_key {
            from.last = Some({
                let mut row = vec![Canon::Null; table.columns.len()];
                row[table.key[0]] = Canon::Int(max_key);
                row
            });
        }
        while let Some(row) = from.peek(source, table, &filter).await?.cloned() {
            from.advance();
            pending.push(row);
            if pending.len() >= limit && !self_referencing {
                written += pending.len() as u64;
                target.upsert(table, &pending).await?;
                pending.clear();
                count_batch(batches, options)?;
            }
        }
    } else {
        let mut from = Cursor::new(false, options.batch_rows.max(1));
        let mut to = Cursor::new(false, options.batch_rows.max(1));
        let mut doomed: Vec<Vec<Canon>> = Vec::new();
        loop {
            let s = from.peek(source, table, &Filter::All).await?.cloned();
            let t = to.peek(target, table, &Filter::All).await?.cloned();
            match (s, t) {
                (None, None) => break,
                (Some(s), None) => {
                    pending.push(s);
                    from.advance();
                }
                (None, Some(t)) => {
                    doomed.push(to.key(table, &t));
                    to.advance();
                }
                (Some(s), Some(t)) => match key_cmp(&table.key_of(&s), &table.key_of(&t)) {
                    std::cmp::Ordering::Less => {
                        pending.push(s);
                        from.advance();
                    }
                    std::cmp::Ordering::Greater => {
                        doomed.push(table.key_of(&t));
                        to.advance();
                    }
                    std::cmp::Ordering::Equal => {
                        if row_hash(&s) != row_hash(&t) {
                            pending.push(s);
                        }
                        from.advance();
                        to.advance();
                    }
                },
            }
            if pending.len() >= limit && !self_referencing {
                written += pending.len() as u64;
                target.upsert(table, &pending).await?;
                pending.clear();
                count_batch(batches, options)?;
            }
            if doomed.len() >= limit {
                deleted += doomed.len() as u64;
                target.delete(table, &doomed).await?;
                doomed.clear();
                count_batch(batches, options)?;
            }
        }
        deleted += doomed.len() as u64;
        target.delete(table, &doomed).await?;
    }

    if self_referencing {
        // Parents before children within the table: the rows are written in
        // an order where each row's parent is already on the target.
        held.append(&mut pending);
        let ordered = parents_before_children(table, held)?;
        for chunk in ordered.chunks(limit) {
            written += chunk.len() as u64;
            target.upsert(table, chunk).await?;
            count_batch(batches, options)?;
        }
    } else {
        written += pending.len() as u64;
        target.upsert(table, &pending).await?;
    }
    Ok((written, deleted))
}

/// Order rows of a self-referencing table so that a row whose parent is among
/// them comes after that parent.
fn parents_before_children(
    table: &TablePlan,
    rows: Vec<Vec<Canon>>,
) -> Result<Vec<Vec<Canon>>, MigrateError> {
    let Some(reference) = &table.self_reference else {
        return Ok(rows);
    };
    let keys: Vec<Vec<Canon>> = rows.iter().map(|row| table.key_of(row)).collect();
    let mut index: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    let encode = |key: &[Canon]| {
        let mut hasher = Sha256::new();
        for value in key {
            value.hash_into(&mut hasher);
        }
        hasher.finalize().to_vec()
    };
    for (i, key) in keys.iter().enumerate() {
        index.insert(encode(key), i);
    }
    let mut emitted = vec![false; rows.len()];
    let mut order = Vec::with_capacity(rows.len());
    let mut progress = true;
    while order.len() < rows.len() && progress {
        progress = false;
        for i in 0..rows.len() {
            if emitted[i] {
                continue;
            }
            let parent: Vec<Canon> = reference.iter().map(|&c| rows[i][c].clone()).collect();
            let waiting = !parent.contains(&Canon::Null)
                && index.get(&encode(&parent)).is_some_and(|&p| p != i && !emitted[p]);
            if !waiting {
                emitted[i] = true;
                order.push(i);
                progress = true;
            }
        }
    }
    if order.len() < rows.len() {
        return Err(table_error(
            &table.name,
            "the rows' self-references form a cycle",
        ));
    }
    let mut rows: Vec<Option<Vec<Canon>>> = rows.into_iter().map(Some).collect();
    Ok(order.into_iter().map(|i| rows[i].take().expect("each once")).collect())
}

/// A table's row count and its ordered content hash: every row's hash, in key
/// order (sorted, for a table without a key).
async fn digest(db: &mut Db, table: &TablePlan) -> Result<(u64, [u8; 32]), MigrateError> {
    let mut hasher = Sha256::new();
    let mut count = 0u64;
    if table.key.is_empty() {
        let mut hashes: Vec<[u8; 32]> =
            db.all_rows(table).await?.iter().map(|r| row_hash(r)).collect();
        hashes.sort_unstable();
        for hash in &hashes {
            hasher.update(hash);
        }
        count = hashes.len() as u64;
    } else {
        let mut cursor = Cursor::new(false, 1000);
        while let Some(row) = cursor.peek(db, table, &Filter::All).await?.cloned() {
            hasher.update(row_hash(&row));
            count += 1;
            cursor.advance();
        }
    }
    Ok((count, hasher.finalize().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use schema::{Column, ForeignKey};

    fn table(name: &str, columns: &[(&str, &str)], key: &[&str]) -> Table {
        Table {
            name: name.into(),
            columns: columns
                .iter()
                .map(|(c, t)| Column {
                    name: (*c).into(),
                    declared: (*t).into(),
                    generated: false,
                    generated_from: None,
                })
                .collect(),
            primary_key: key.iter().map(|k| (*k).into()).collect(),
            foreign_keys: Vec::new(),
            equal_pairs: Vec::new(),
        }
    }

    #[test]
    fn a_table_without_a_rule_and_a_stale_rule_are_both_refused() {
        let mut lite = Schema::new();
        lite.insert("a".into(), table("a", &[("id", "INTEGER")], &["id"]));
        let mut pg = Schema::new();
        pg.insert("a".into(), table("a", &[("id", "bigint")], &["id"]));
        let problems = build_plan(&lite, &pg, &[("gone", TableRule::Full)]).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("table a has no delta rule")),
            "{problems:?}"
        );
        assert!(problems.iter().any(|p| p.contains("gone")), "{problems:?}");
    }

    #[test]
    fn an_unknown_type_pair_and_an_unexplained_column_are_refused() {
        let mut lite = Schema::new();
        lite.insert(
            "a".into(),
            table(
                "a",
                &[("id", "INTEGER"), ("x", "NUMERIC"), ("y", "TEXT")],
                &["id"],
            ),
        );
        let mut pg = Schema::new();
        pg.insert(
            "a".into(),
            table(
                "a",
                &[("id", "bigint"), ("x", "numeric"), ("z", "text")],
                &["id"],
            ),
        );
        let problems = build_plan(&lite, &pg, &[("a", TableRule::Full)]).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("a.x: no codec")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("a.y: SQLite has the column")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("a.z: unclassified: PostgreSQL has the column")),
            "{problems:?}"
        );
    }

    #[test]
    fn self_referencing_rows_are_written_parents_first() {
        let mut lite = Schema::new();
        lite.insert(
            "t".into(),
            table("t", &[("id", "INTEGER"), ("parent", "INTEGER")], &["id"]),
        );
        let mut pg_table = table("t", &[("id", "bigint"), ("parent", "bigint")], &["id"]);
        pg_table.foreign_keys.push(ForeignKey {
            columns: vec!["parent".into()],
            parent: "t".into(),
            parent_columns: vec!["id".into()],
        });
        let mut pg = Schema::new();
        pg.insert("t".into(), pg_table);
        let plan = build_plan(&lite, &pg, &[("t", TableRule::Full)]).unwrap();
        let t = &plan.tables["t"];
        let rows = vec![
            vec![Canon::Int(1), Canon::Int(3)],
            vec![Canon::Int(2), Canon::Null],
            vec![Canon::Int(3), Canon::Int(2)],
        ];
        let ordered = parents_before_children(t, rows).unwrap();
        let ids: Vec<&Canon> = ordered.iter().map(|r| &r[0]).collect();
        assert_eq!(ids, vec![&Canon::Int(2), &Canon::Int(3), &Canon::Int(1)]);
    }

    #[test]
    fn the_merge_key_is_the_larger_of_two_nested_keys_with_mirrors_resolved() {
        let s = |v: &[&str]| v.iter().map(|c| (*c).to_string()).collect::<Vec<_>>();
        assert_eq!(
            merge_key(
                &s(&["provider", "account_key"]),
                &s(&["org_id", "owner_user_id", "provider", "account_key"]),
                &[]
            )
            .unwrap(),
            s(&["org_id", "owner_user_id", "provider", "account_key"])
        );
        let mirror = [("tenant_id".to_string(), "org_id".to_string())];
        assert_eq!(
            merge_key(&s(&["org_id"]), &s(&["tenant_id"]), &mirror).unwrap(),
            s(&["org_id"])
        );
        assert_eq!(
            merge_key(&s(&["a", "b"]), &s(&["a"]), &[]).unwrap(),
            s(&["a", "b"])
        );
        assert!(merge_key(&s(&["a"]), &s(&["b"]), &[]).is_err());
    }

    #[test]
    fn a_generated_reference_maps_only_from_an_understood_expression() {
        let mut lite = Schema::new();
        lite.insert(
            "t".into(),
            table("t", &[("id", "INTEGER"), ("org_id", "TEXT")], &["id"]),
        );
        let mut pg = Schema::new();
        let mut pg_table = table("t", &[("id", "bigint"), ("org_id", "text")], &["id"]);
        pg_table.columns.push(Column {
            name: "org_uuid".into(),
            declared: "uuid".into(),
            generated: true,
            generated_from: Some("org_id".into()),
        });
        pg_table.columns.push(Column {
            name: "org_hash".into(),
            declared: "text".into(),
            generated: true,
            generated_from: None,
        });
        pg.insert("t".into(), pg_table.clone());
        let plan = build_plan(&lite, &pg, &[("t", TableRule::Full)]).unwrap();
        let t = &plan.tables["t"];
        assert_eq!(
            sqlite_counterpart(t, &pg_table, "org_uuid").unwrap(),
            "org_id"
        );
        assert_eq!(
            sqlite_counterpart(t, &pg_table, "org_hash").unwrap_err(),
            "generated column org_hash: expression not understood"
        );
        assert_eq!(
            sqlite_counterpart(t, &pg_table, "nowhere").unwrap_err(),
            "column nowhere has no SQLite counterpart"
        );
    }

    #[test]
    fn a_tenant_id_is_a_mirror_only_when_the_catalog_keeps_it_equal() {
        let mut lite = Schema::new();
        lite.insert(
            "t".into(),
            table("t", &[("id", "INTEGER"), ("org_id", "TEXT")], &["id"]),
        );
        // Kept equal to org_id by a CHECK (or a trigger): a mirror.
        let mut kept = table(
            "t",
            &[("id", "bigint"), ("org_id", "text"), ("tenant_id", "text")],
            &["id"],
        );
        kept.equal_pairs =
            schema::equal_pairs_of_check("CHECK ((NOT (tenant_id IS DISTINCT FROM org_id)))");
        let mut pg = Schema::new();
        pg.insert("t".into(), kept);
        let plan = build_plan(&lite, &pg, &[("t", TableRule::Full)]).unwrap();
        assert_eq!(
            plan.tables["t"].mirrors,
            vec![("tenant_id".to_string(), "org_id".to_string())]
        );
        // A tenant_id nothing keeps equal: unclassified, refused by name.
        let mut pg = Schema::new();
        pg.insert(
            "t".into(),
            table(
                "t",
                &[("id", "bigint"), ("org_id", "text"), ("tenant_id", "text")],
                &["id"],
            ),
        );
        let problems = build_plan(&lite, &pg, &[("t", TableRule::Full)]).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("t.tenant_id: unclassified")),
            "{problems:?}"
        );
    }

    #[test]
    fn the_shipped_rules_name_each_table_once() {
        let mut seen = BTreeSet::new();
        for (name, _) in TABLE_RULES {
            assert!(seen.insert(*name), "{name} has two rules");
        }
    }
}
