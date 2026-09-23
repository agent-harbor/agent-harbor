// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Normalized, order-independent schema snapshots for both backends.
//!
//! A snapshot is one line per catalog object, sorted, with embedded newlines
//! escaped so the text diffs line by line. It deliberately covers everything a
//! migration can change — tables, columns (type, nullability, default,
//! collation, relative position), constraints, indexes, triggers, functions,
//! sequences, enums, domains, row-level-security policies and the seed rows the
//! migrations insert — while excluding the migration tracking tables, which are
//! the one thing the genesis and chain histories legitimately differ on.

// The catalog queries return wide tuples on purpose: one row type per catalog
// class, read once and rendered immediately, so named structs would add noise
// without adding safety.
#![allow(dead_code, clippy::type_complexity)]

use std::fmt::Write as _;

/// Migration tracking tables, excluded from every snapshot.
pub const TRACKING_TABLES: [&str; 2] = ["_sqlx_migrations", "ah_schema_migrations"];

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")
}

fn finish(mut lines: Vec<String>) -> String {
    lines.sort();
    let mut out = String::new();
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Snapshot of a SQLite database: every `sqlite_master` row (including the
/// automatically created `sqlite_autoindex_*` entries and `sqlite_sequence`, so
/// AUTOINCREMENT usage is covered) plus the `orgs` seed rows without their
/// timestamps.
pub async fn sqlite_snapshot(connection: &mut sqlx::SqliteConnection) -> String {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM sqlite_master \
         WHERE name NOT IN (?, ?) AND tbl_name NOT IN (?, ?)",
    )
    .bind(TRACKING_TABLES[0])
    .bind(TRACKING_TABLES[1])
    .bind(TRACKING_TABLES[0])
    .bind(TRACKING_TABLES[1])
    .fetch_all(&mut *connection)
    .await
    .expect("read sqlite_master");
    let mut lines: Vec<String> = rows
        .into_iter()
        .map(|(kind, name, table, sql)| {
            format!(
                "{kind}|{name}|{table}|{}",
                escape(sql.as_deref().unwrap_or("<null>"))
            )
        })
        .collect();
    let seeds: Vec<(
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT id, name, slug, status, settings, stripe_customer_id, plan, plan_seats_limit, \
             billing_email, trial_ends_at FROM orgs ORDER BY id",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read orgs seed rows");
    for seed in seeds {
        lines.push(format!(
            "seed|orgs|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            seed.0,
            seed.1,
            seed.2,
            seed.3,
            seed.4.unwrap_or_default(),
            seed.5.unwrap_or_default(),
            seed.6,
            seed.7.map(|n| n.to_string()).unwrap_or_default(),
            seed.8.unwrap_or_default(),
            seed.9.unwrap_or_default(),
        ));
    }
    finish(lines)
}

/// Snapshot of the connection's `current_schema()` in PostgreSQL.
///
/// Column position is recorded as the rank among the table's live columns, not
/// `attnum`: a chain that dropped and re-added columns leaves `attnum` gaps a
/// genesis schema cannot reproduce, while the relative order — what
/// `SELECT *` and `INSERT` without a column list observe — must match.
pub async fn postgres_snapshot(connection: &mut sqlx::PgConnection) -> String {
    let excluded = TRACKING_TABLES.map(str::to_owned).to_vec();
    let mut lines: Vec<String> = Vec::new();

    let columns: Vec<(
        String,
        i64,
        String,
        String,
        String,
        Option<i32>,
        Option<i32>,
        Option<i32>,
        String,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT c.table_name::text, \
                row_number() OVER (PARTITION BY c.table_name ORDER BY c.ordinal_position), \
                c.column_name::text, c.data_type::text, c.udt_name::text, \
                c.character_maximum_length, c.numeric_precision, c.numeric_scale, \
                c.is_nullable::text, c.column_default::text, c.collation_name::text \
         FROM information_schema.columns c \
         WHERE c.table_schema = current_schema() AND NOT (c.table_name = ANY($1::text[]))",
    )
    .bind(&excluded)
    .fetch_all(&mut *connection)
    .await
    .expect("read information_schema.columns");
    for column in columns {
        let mut line = format!(
            "column|{}|{}|{}|{}|{}",
            column.0, column.1, column.2, column.3, column.4
        );
        let _ = write!(
            line,
            "|{}|{}|{}|{}|{}|{}",
            column.5.map(|n| n.to_string()).unwrap_or_default(),
            column.6.map(|n| n.to_string()).unwrap_or_default(),
            column.7.map(|n| n.to_string()).unwrap_or_default(),
            column.8,
            escape(column.9.as_deref().unwrap_or_default()),
            column.10.unwrap_or_default(),
        );
        lines.push(line);
    }

    let tables: Vec<(String, String, bool, bool, String)> = sqlx::query_as(
        "SELECT c.relname::text, c.relkind::text, c.relrowsecurity, c.relforcerowsecurity, \
                c.relpersistence::text \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p', 'v', 'm') \
           AND NOT (c.relname = ANY($1::text[]))",
    )
    .bind(&excluded)
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_class");
    for table in tables {
        lines.push(format!(
            "table|{}|{}|{}|{}|{}",
            table.0, table.1, table.2, table.3, table.4
        ));
    }

    let constraints: Vec<(String, String, String, String, bool, bool, bool)> = sqlx::query_as(
        "SELECT r.relname::text, k.conname::text, k.contype::text, \
                pg_get_constraintdef(k.oid, true), k.condeferrable, k.condeferred, k.convalidated \
         FROM pg_constraint k JOIN pg_class r ON r.oid = k.conrelid \
         JOIN pg_namespace n ON n.oid = r.relnamespace \
         WHERE n.nspname = current_schema() AND NOT (r.relname = ANY($1::text[]))",
    )
    .bind(&excluded)
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_constraint");
    for k in constraints {
        lines.push(format!(
            "constraint|{}|{}|{}|{}|{}|{}|{}",
            k.0,
            k.1,
            k.2,
            escape(&k.3),
            k.4,
            k.5,
            k.6
        ));
    }

    let indexes: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT tablename::text, indexname::text, indexdef::text FROM pg_indexes \
         WHERE schemaname = current_schema() AND NOT (tablename = ANY($1::text[]))",
    )
    .bind(&excluded)
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_indexes");
    for index in indexes {
        lines.push(format!(
            "index|{}|{}|{}",
            index.0,
            index.1,
            escape(&index.2)
        ));
    }

    let triggers: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT r.relname::text, t.tgname::text, pg_get_triggerdef(t.oid, true), \
                t.tgenabled::text \
         FROM pg_trigger t JOIN pg_class r ON r.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = r.relnamespace \
         WHERE n.nspname = current_schema() AND NOT t.tgisinternal",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_trigger");
    for trigger in triggers {
        lines.push(format!(
            "trigger|{}|{}|{}|{}",
            trigger.0,
            trigger.1,
            escape(&trigger.2),
            trigger.3
        ));
    }

    // `pg_get_functiondef` qualifies the function name with its schema, which
    // is the current schema by construction; strip it so snapshots taken in
    // differently named schemas compare equal.
    let functions: Vec<(String, String, String, bool, String, bool, Option<String>)> =
        sqlx::query_as(
            "SELECT p.proname::text, pg_get_function_identity_arguments(p.oid), \
                replace(pg_get_functiondef(p.oid), quote_ident(n.nspname) || '.', ''), \
                p.prosecdef, p.provolatile::text, p.proleakproof, \
                array_to_string(p.proconfig, ',') \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = current_schema()",
        )
        .fetch_all(&mut *connection)
        .await
        .expect("read pg_proc");
    for function in functions {
        lines.push(format!(
            "function|{}|{}|{}|{}|{}|{}|{}",
            function.0,
            function.1,
            escape(&function.2),
            function.3,
            function.4,
            function.5,
            function.6.unwrap_or_default()
        ));
    }

    let sequences: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT s.sequence_name::text, s.data_type::text, s.start_value::text, \
                s.minimum_value::text, s.maximum_value::text, s.increment::text, \
                s.cycle_option::text, \
                (SELECT r.relname::text || '.' || a.attname::text \
                 FROM pg_depend d \
                 JOIN pg_class r ON r.oid = d.refobjid \
                 JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid \
                 WHERE d.objid = (quote_ident(s.sequence_schema) || '.' || \
                                  quote_ident(s.sequence_name))::regclass \
                   AND d.deptype = 'a') \
         FROM information_schema.sequences s WHERE s.sequence_schema = current_schema()",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read information_schema.sequences");
    for s in sequences {
        lines.push(format!(
            "sequence|{}|{}|{}|{}|{}|{}|{}|{}",
            s.0,
            s.1,
            s.2,
            s.3,
            s.4,
            s.5,
            s.6,
            s.7.unwrap_or_default()
        ));
    }

    let enums: Vec<(String, f32, String)> = sqlx::query_as(
        "SELECT t.typname::text, e.enumsortorder, e.enumlabel::text \
         FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid \
         JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname = current_schema()",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_enum");
    for e in enums {
        lines.push(format!("enum|{}|{}|{}", e.0, e.1, e.2));
    }

    let domains: Vec<(String, String, bool, Option<String>)> = sqlx::query_as(
        "SELECT t.typname::text, format_type(t.typbasetype, t.typtypmod), t.typnotnull, \
                t.typdefault::text \
         FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE n.nspname = current_schema() AND t.typtype = 'd'",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read domains");
    for d in domains {
        lines.push(format!(
            "domain|{}|{}|{}|{}",
            d.0,
            d.1,
            d.2,
            d.3.unwrap_or_default()
        ));
    }

    let policies: Vec<(
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT tablename::text, policyname::text, permissive::text, roles::text, cmd::text, \
                qual::text, with_check::text \
         FROM pg_policies WHERE schemaname = current_schema()",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read pg_policies");
    for p in policies {
        lines.push(format!(
            "policy|{}|{}|{}|{}|{}|{}|{}",
            p.0,
            p.1,
            p.2,
            p.3,
            p.4,
            escape(p.5.as_deref().unwrap_or_default()),
            escape(p.6.as_deref().unwrap_or_default())
        ));
    }

    let seeds: Vec<(
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<i32>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT id::text, name, slug, status, settings::text, stripe_customer_id, plan, \
                    plan_seats_limit, billing_email, trial_ends_at FROM orgs",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read orgs seed rows");
    for seed in seeds {
        lines.push(format!(
            "seed|orgs|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            seed.0,
            seed.1,
            seed.2,
            seed.3,
            seed.4.unwrap_or_default(),
            seed.5.unwrap_or_default(),
            seed.6,
            seed.7.map(|n| n.to_string()).unwrap_or_default(),
            seed.8.unwrap_or_default(),
            seed.9.unwrap_or_default(),
        ));
    }

    finish(lines)
}

/// Line-level difference between two snapshots, for failure messages.
pub fn snapshot_diff(expected: &str, actual: &str) -> String {
    let expected_lines: std::collections::BTreeSet<&str> = expected.lines().collect();
    let actual_lines: std::collections::BTreeSet<&str> = actual.lines().collect();
    let mut out = String::new();
    for line in expected_lines.difference(&actual_lines) {
        let _ = writeln!(out, "- {line}");
    }
    for line in actual_lines.difference(&expected_lines) {
        let _ = writeln!(out, "+ {line}");
    }
    out
}
