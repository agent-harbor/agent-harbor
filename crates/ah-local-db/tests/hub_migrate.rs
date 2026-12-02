// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's copy tool, SQLite to PostgreSQL and back
//! (`ah_local_db::hub_migrate`; plan
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`, FHA-M5),
//! against a real PostgreSQL and real SQLite/SQLCipher files.
//!
//! No mocks. Every test creates its own PostgreSQL database, owned by an
//! ordinary role (the tool needs no superuser), in the cluster `DATABASE_URL`
//! names (`scripts/with-ephemeral-postgres.sh`), and refuses to pass when it is
//! unset. The SQLite side is a file migrated by the server's own
//! `Database::open_sqlite_path`.
//!
//! The fixture fills **every table** both schemas have: a generator reads the
//! PostgreSQL schema (columns, keys, foreign keys, CHECK constraints) and writes
//! three rows per table that satisfy it, into PostgreSQL, the strict side; the
//! tool's own reverse copy then makes the SQLite fixture of them, which a
//! forward copy with verification checks independently. The few constraints a
//! generic reading of CHECK definitions cannot satisfy have an override each
//! (`OVERRIDES`).
//!
//! * `migrate_round_trip_preserves_every_row`: every table populated, copied
//!   to PostgreSQL and verified; then rows inserted, updated and deleted in
//!   every table on PostgreSQL; the reverse delta brings them to SQLite, and
//!   both sides hash equal per table. A second forward run writes nothing.
//! * `migrate_refuses_a_table_without_a_delta_rule`: a SQLite table without a
//!   rule stops the tool before PostgreSQL is touched at all.
//! * `a_sqlcipher_source_copies_with_its_key_and_a_wrong_key_fails_before_any_write`.
//! * `a_run_killed_mid_table_resumes_and_verifies_equal`.
//! * `a_diverged_append_only_row_is_refused_by_its_trigger_not_rewritten`.
//! * `an_unclassified_table_with_rows_is_refused_unless_accepted`.
//! * `an_orphan_reference_is_refused_before_any_write`.
//! * `the_hub_inserts_after_a_copy_without_an_id_collision`: every serial or
//!   identity sequence is past the copied ids.
//! * `a_table_sds30_dropped_from_sqlite_is_skipped_when_empty_and_refused_with_rows`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ah_local_db::hub_migrate::{Direction, MigrateError, MigrateOptions, MigrateReport, migrate};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Executor, Row};

// ---------------------------------------------------------------------------
// PostgreSQL databases
// ---------------------------------------------------------------------------

fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

async fn admin() -> sqlx::PgConnection {
    PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser")
}

/// A database owned by a fresh ordinary role of the same name.
struct OwnedDatabase {
    name: String,
    url: String,
}

impl OwnedDatabase {
    async fn create(prefix: &str) -> Self {
        let name = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
        let mut connection = admin().await;
        connection
            .execute(format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS").as_str())
            .await
            .expect("create the owner role");
        connection
            .execute(format!("CREATE DATABASE {name} OWNER {name}").as_str())
            .await
            .expect("create the database");
        let base = PgConnectOptions::from_str(&admin_url()).expect("parse DATABASE_URL");
        let url = format!(
            "postgres://{name}@{}:{}/{name}",
            base.get_host(),
            base.get_port()
        );
        Self { name, url }
    }

    async fn connect(&self) -> sqlx::PgConnection {
        PgConnectOptions::from_str(&self.url)
            .expect("parse")
            .connect()
            .await
            .expect("connect to the test database")
    }

    /// Migrated by the server's own single-owner path.
    async fn migrated(prefix: &str) -> Self {
        let database = Self::create(prefix).await;
        let db = Database::open_single_owner_postgres(&database.url, &PoolConfig::default())
            .await
            .expect("migrate the PostgreSQL database");
        db.close().await;
        database
    }

    async fn public_tables(&self) -> i64 {
        let mut connection = self.connect().await;
        sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'",
        )
        .fetch_one(&mut connection)
        .await
        .expect("count tables")
    }

    async fn drop(self) {
        let mut connection = admin().await;
        let _ = connection
            .execute(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name).as_str())
            .await;
        let _ = connection.execute(format!("DROP ROLE IF EXISTS {}", self.name).as_str()).await;
    }
}

/// An empty SQLite database migrated by the server.
async fn sqlite_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("daemon.sqlite");
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("create the SQLite fixture");
    db.close().await;
    path
}

async fn sqlite(path: &Path) -> sqlx::SqliteConnection {
    sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .connect()
        .await
        .expect("open the SQLite fixture")
}

fn verified() -> MigrateOptions {
    MigrateOptions {
        verify: true,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// The fixture generator (see the module documentation)
// ---------------------------------------------------------------------------

/// The tables FHA-M3's import fills, which the tool does not copy.
const TARGET_ONLY: &[&str] = &[
    "conversations",
    "history_index_segments",
    "history_index_words",
    "history_sync_cursors",
];

#[derive(Debug, Clone)]
struct GenColumn {
    name: String,
    data_type: String,
    nullable: bool,
    generated: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Lit {
    Null,
    Int(i64),
    Bool(bool),
    Float(f64),
    Text(String),
    Json(String),
    Bytes(Vec<u8>),
}

impl Lit {
    fn sql(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Int(v) => v.to_string(),
            Self::Bool(v) => v.to_string(),
            Self::Float(v) => format!("{v:?}"),
            Self::Text(v) => format!("'{}'", v.replace('\'', "''")),
            Self::Json(v) => format!("'{}'::jsonb", v.replace('\'', "''")),
            Self::Bytes(v) => format!("'\\x{}'::bytea", hex::encode(v)),
        }
    }
}

#[derive(Debug, Default, Clone)]
struct Hint {
    choice: Option<Lit>,
    len: Option<usize>,
    min_len: Option<usize>,
    min: Option<i64>,
    prefix: Option<String>,
    same_as: Option<String>,
}

/// A foreign key: (columns, parent table, parent columns).
type ForeignKeyRef = (Vec<String>, String, Vec<String>);

struct Generator {
    columns: BTreeMap<String, Vec<GenColumn>>,
    keys: BTreeMap<String, Vec<String>>,
    foreign_keys: BTreeMap<String, Vec<ForeignKeyRef>>,
    checks: BTreeMap<String, Vec<String>>,
    order: Vec<String>,
    /// The rows written, by table and row number.
    rows: BTreeMap<String, BTreeMap<i64, BTreeMap<String, Lit>>>,
}

impl Generator {
    async fn read(connection: &mut sqlx::PgConnection) -> Self {
        let mut columns: BTreeMap<String, Vec<GenColumn>> = BTreeMap::new();
        for row in sqlx::query(
            "SELECT c.table_name::text, c.column_name::text, c.data_type::text, c.is_nullable::text, c.is_generated::text \
             FROM information_schema.columns c JOIN information_schema.tables t USING (table_schema, table_name) \
             WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' ORDER BY c.table_name, c.ordinal_position",
        )
        .fetch_all(&mut *connection)
        .await
        .expect("read columns")
        {
            let table: String = row.get(0);
            columns.entry(table).or_default().push(GenColumn {
                name: row.get(1),
                data_type: row.get(2),
                nullable: row.get::<String, _>(3) == "YES",
                generated: row.get::<String, _>(4) == "ALWAYS",
            });
        }
        let mut keys = BTreeMap::new();
        let mut foreign_keys: BTreeMap<String, Vec<_>> = BTreeMap::new();
        let mut checks: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in sqlx::query(
            "SELECT con.contype::text, rel.relname::text, coalesce(par.relname::text, ''), \
             ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(n, i) JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n ORDER BY k.i), \
             ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(n, i) JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.n ORDER BY k.i), \
             pg_get_constraintdef(con.oid) \
             FROM pg_constraint con JOIN pg_class rel ON rel.oid = con.conrelid LEFT JOIN pg_class par ON par.oid = con.confrelid \
             WHERE con.connamespace = 'public'::regnamespace AND con.contype IN ('p', 'f', 'c')",
        )
        .fetch_all(&mut *connection)
        .await
        .expect("read constraints")
        {
            let kind: String = row.get(0);
            let table: String = row.get(1);
            let cols: Vec<String> = row.get(3);
            match kind.as_str() {
                "p" => {
                    keys.insert(table, cols);
                }
                "f" => foreign_keys.entry(table).or_default().push((cols, row.get(2), row.get(4))),
                _ => checks.entry(table).or_default().push(row.get(5)),
            }
        }
        let mut generator = Self {
            columns,
            keys,
            foreign_keys,
            checks,
            order: Vec::new(),
            rows: BTreeMap::new(),
        };
        generator.order = generator.parents_first();
        generator
    }

    fn parents_first(&self) -> Vec<String> {
        fn visit(
            g: &Generator,
            t: &str,
            state: &mut BTreeMap<String, u8>,
            order: &mut Vec<String>,
        ) {
            if state.contains_key(t) {
                return;
            }
            state.insert(t.to_string(), 1);
            for (_, parent, _) in g.foreign_keys.get(t).into_iter().flatten() {
                if parent != t && state.get(parent.as_str()) != Some(&1) {
                    visit(g, parent, state, order);
                }
            }
            state.insert(t.to_string(), 2);
            order.push(t.to_string());
        }
        let mut state = BTreeMap::new();
        let mut order = Vec::new();
        for table in self.columns.keys() {
            // Not the tables FHA-M3 fills, and never the migrators' own
            // tracking tables: a generated "row" there is a bogus migration
            // record the server's migrator then refuses.
            if !TARGET_ONLY.contains(&table.as_str())
                && !ah_local_db::hub_migrate::schema::is_migrator_table(table)
            {
                visit(self, table, &mut state, &mut order);
            }
        }
        order
    }

    /// What the table's CHECK constraints say about single columns.
    fn hints(&self, table: &str) -> BTreeMap<String, Hint> {
        let any =
            regex::Regex::new(r"\(?\(?(\w+)\)?(?:::\w+)?\s*=\s*ANY\s*\(\(?ARRAY\[(.*?)\]").unwrap();
        let literal = regex::Regex::new(r"'((?:[^']|'')*)'|\(?(-?\d+)\)?").unwrap();
        let length_any = regex::Regex::new(r"length\((\w+)\) = ANY \(ARRAY\[(\d+)").unwrap();
        let like = regex::Regex::new(r"\((\w+) ~~ '([^%']*)%'::text\)").unwrap();
        let length = regex::Regex::new(
            r"(?:length|char_length|octet_length)\((\w+)(?:::\w+)?\)\s*(=|>=|>)\s*(\d+)",
        )
        .unwrap();
        let bound = regex::Regex::new(r"\((\w+) (>=|>) (-?\d+)\)").unwrap();
        let same = regex::Regex::new(r"NOT \((\w+) IS DISTINCT FROM (\w+)\)").unwrap();
        let mut hints: BTreeMap<String, Hint> = BTreeMap::new();
        for definition in self.checks.get(table).into_iter().flatten() {
            for m in any.captures_iter(definition) {
                // `length(x) = ANY (ARRAY[40, 64])` bounds the length, not
                // the value.
                let start = m.get(1).unwrap().start();
                if definition[..start].ends_with("length(") {
                    continue;
                }
                if let Some(l) = literal.captures(&m[2]) {
                    let value = match (l.get(1), l.get(2)) {
                        (Some(text), _) => Lit::Text(text.as_str().replace("''", "'")),
                        (_, Some(n)) => Lit::Int(n.as_str().parse().unwrap()),
                        _ => continue,
                    };
                    hints.entry(m[1].to_string()).or_default().choice = Some(value);
                }
            }
            for m in length_any.captures_iter(definition) {
                hints.entry(m[1].to_string()).or_default().len = Some(m[2].parse().unwrap());
            }
            for m in like.captures_iter(definition) {
                hints.entry(m[1].to_string()).or_default().prefix = Some(m[2].to_string());
            }
            for m in length.captures_iter(definition) {
                let n: usize = m[3].parse().unwrap();
                let hint = hints.entry(m[1].to_string()).or_default();
                match &m[2] {
                    "=" => hint.len = Some(n),
                    ">=" => hint.min_len = Some(hint.min_len.unwrap_or(0).max(n)),
                    _ => hint.min_len = Some(hint.min_len.unwrap_or(0).max(n + 1)),
                }
            }
            for m in bound.captures_iter(definition) {
                let n: i64 = m[3].parse().unwrap();
                let hint = hints.entry(m[1].to_string()).or_default();
                let at_least = if &m[2] == ">=" { n } else { n + 1 };
                hint.min = Some(hint.min.unwrap_or(i64::MIN).max(at_least));
            }
            for m in same.captures_iter(definition) {
                hints.entry(m[1].to_string()).or_default().same_as = Some(m[2].to_string());
            }
        }
        hints
    }

    fn value(column: &GenColumn, n: i64, hint: &Hint) -> Lit {
        if let Some(choice) = &hint.choice {
            return choice.clone();
        }
        let uuid = format!("00000000-0000-4000-8000-{n:012}");
        match column.data_type.as_str() {
            // Row n's integers start at the column's lowest allowed value, so
            // row 1 holds id 1: a sequence the copy did not advance hands out
            // a copied id at once.
            "bigint" | "integer" | "smallint" => Lit::Int(hint.min.unwrap_or(1).max(1) + n - 1),
            "boolean" => Lit::Bool(true),
            "double precision" | "real" => Lit::Float(1.5),
            "uuid" => Lit::Text(uuid),
            "jsonb" => Lit::Json(format!("{{\"k\": {n}, \"a\": [1, \"x\"]}}")),
            "bytea" => Lit::Bytes(vec![1, 2, n as u8]),
            "timestamp with time zone" => {
                Lit::Text(format!("2026-12-01 10:15:{:02}.123456+00", n % 60))
            }
            "text" => {
                if let Some(prefix) = &hint.prefix {
                    let total = hint.len.unwrap_or(prefix.len() + 12);
                    return Lit::Text(
                        format!("{prefix}{}", format!("{n:x}").repeat(80))[..total].to_string(),
                    );
                }
                if let Some(len) = hint.len {
                    if len == 36 {
                        return Lit::Text(uuid);
                    }
                    return Lit::Text(format!("{n:x}").repeat(64)[..len].to_string());
                }
                let base = format!("{}-{n}", column.name);
                let width = hint.min_len.unwrap_or(0).max(base.len());
                Lit::Text(format!("{base:x<width$}"))
            }
            other => panic!("the fixture generator has no value for {other}"),
        }
    }

    /// The row numbered `n` of `table`, satisfying its constraints, written
    /// with retries that leave nullable columns empty.
    async fn write_row(
        &mut self,
        connection: &mut sqlx::PgConnection,
        table: &str,
        n: i64,
    ) -> Result<(), String> {
        self.write_row_without(connection, table, n, &[]).await
    }

    /// [`Self::write_row`] leaving `omit` to their defaults (a serial id, as
    /// the hub inserts it).
    async fn write_row_without(
        &mut self,
        connection: &mut sqlx::PgConnection,
        table: &str,
        n: i64,
        omit: &[String],
    ) -> Result<(), String> {
        let hints = self.hints(table);
        let columns = self.columns[table].clone();
        let generated: BTreeSet<&str> =
            columns.iter().filter(|c| c.generated).map(|c| c.name.as_str()).collect();
        let nullable: BTreeSet<&str> =
            columns.iter().filter(|c| c.nullable).map(|c| c.name.as_str()).collect();
        let mut row: BTreeMap<String, Lit> = BTreeMap::new();
        for column in columns.iter().filter(|c| !c.generated && !omit.contains(&c.name)) {
            let hint = hints.get(&column.name).cloned().unwrap_or_default();
            row.insert(column.name.clone(), Self::value(column, n, &hint));
        }
        for (cols, parent, parent_cols) in
            self.foreign_keys.get(table).cloned().into_iter().flatten()
        {
            // Row n references the parent's row n (one-to-one tables keep
            // distinct keys), or its row 1 when the parent has no row n.
            let source = if parent == table {
                None
            } else {
                self.rows.get(&parent).and_then(|r| r.get(&n).or_else(|| r.get(&1)))
            };
            for (c, p) in cols.iter().zip(&parent_cols) {
                if generated.contains(c.as_str()) {
                    continue;
                }
                match source {
                    Some(source) => {
                        row.insert(c.clone(), source[p].clone());
                    }
                    None if nullable.contains(c.as_str()) => {
                        row.insert(c.clone(), Lit::Null);
                    }
                    None => {}
                }
            }
        }
        for column in &columns {
            if let Some(value) = hints
                .get(&column.name)
                .and_then(|h| h.same_as.clone())
                .and_then(|other| row.get(&other).cloned())
            {
                row.insert(column.name.clone(), value);
            }
        }
        // Constraints a generic reading of the CHECK definitions cannot satisfy.
        match table {
            "chat_accounts" => {
                row.insert("archived_at".into(), Lit::Null);
                let account = match &row["provider_account_id"] {
                    Lit::Text(t) => t.clone(),
                    other => panic!("{other:?}"),
                };
                row.insert("account_key".into(), Lit::Text(format!("id:{account}")));
            }
            "session_delivery_operations" => {
                let session = row["session_id"].clone();
                let org = self.rows["sessions"]
                    .values()
                    .find(|r| r["id"] == session)
                    .map(|r| r["org_id"].clone())
                    .expect("the session row");
                row.insert("org_id".into(), org);
            }
            _ => {}
        }
        for column in omit {
            row.remove(column);
        }
        let key: BTreeSet<&String> = self.keys.get(table).into_iter().flatten().collect();
        let optional: Vec<String> = row
            .keys()
            .filter(|c| nullable.contains(c.as_str()) && !key.contains(c))
            .cloned()
            .collect();
        let mut attempts = vec![row.clone()];
        for column in &optional {
            let mut attempt = row.clone();
            attempt.insert(column.clone(), Lit::Null);
            attempts.push(attempt);
        }
        let mut all_null = row.clone();
        for column in &optional {
            all_null.insert(column.clone(), Lit::Null);
        }
        attempts.push(all_null);
        let mut last = String::new();
        for attempt in attempts {
            let names: Vec<String> = attempt.keys().map(|c| format!("\"{c}\"")).collect();
            let values: Vec<String> = attempt.values().map(Lit::sql).collect();
            let statement = format!(
                "INSERT INTO \"{table}\" ({}) VALUES ({})",
                names.join(", "),
                values.join(", ")
            );
            match connection.execute(statement.as_str()).await {
                Ok(_) => {
                    self.rows.entry(table.to_string()).or_default().insert(n, attempt);
                    return Ok(());
                }
                Err(error) => last = error.to_string(),
            }
        }
        Err(last)
    }

    /// Rows 1..=count of every table.
    async fn fill(&mut self, connection: &mut sqlx::PgConnection, count: i64) {
        let mut failures = Vec::new();
        for table in self.order.clone() {
            for n in 1..=count {
                if let Err(error) = self.write_row(connection, &table, n).await {
                    failures.push(format!("{table} row {n}: {error}"));
                    break;
                }
            }
        }
        assert!(
            failures.is_empty(),
            "the fixture generator could not fill:\n{}",
            failures.join("\n")
        );
    }

    fn key_condition(&self, table: &str, n: i64) -> Option<String> {
        let key = self.keys.get(table)?;
        let row = self.rows.get(table)?.get(&n)?;
        Some(
            key.iter()
                .map(|c| format!("\"{c}\" = {}", row[c].sql()))
                .collect::<Vec<_>>()
                .join(" AND "),
        )
    }
}

fn total(report: &MigrateReport, f: impl Fn(&ah_local_db::hub_migrate::TableReport) -> u64) -> u64 {
    report.tables.iter().map(f).sum()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migrate_round_trip_preserves_every_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The fixture: every table, three rows, written to PostgreSQL (the strict
    // side), and brought to SQLite by the tool's reverse copy.
    let seed = OwnedDatabase::migrated("hm_seed").await;
    let mut generator = Generator::read(&mut seed.connect().await).await;
    generator.fill(&mut seed.connect().await, 3).await;
    let lite = sqlite_fixture(dir.path()).await;
    let seeded = migrate(&lite, &seed.url, Direction::PostgresToSqlite, &verified())
        .await
        .expect("seed the SQLite fixture from PostgreSQL");
    // Three generated rows per table, plus any the migrations seed themselves
    // (the default organization).
    let thin: Vec<&String> = seeded
        .tables
        .iter()
        .filter(|t| t.verified_rows.unwrap_or(0) < 3)
        .map(|t| &t.table)
        .collect();
    assert!(
        thin.is_empty(),
        "tables with fewer than three rows in the fixture: {thin:?}"
    );
    let seeded_rows: BTreeMap<&String, u64> =
        seeded.tables.iter().map(|t| (&t.table, t.verified_rows.unwrap_or(0))).collect();
    assert!(
        seeded.tables.len() >= 170,
        "only {} tables copied",
        seeded.tables.len()
    );

    // The cutover: SQLite to an empty PostgreSQL, verified.
    let hub = OwnedDatabase::create("hm_hub").await;
    let forward = migrate(&lite, &hub.url, Direction::SqliteToPostgres, &verified())
        .await
        .expect("copy SQLite to PostgreSQL");
    assert_eq!(
        total(&forward, |t| t.written),
        seeded_rows.values().sum::<u64>()
    );
    for table in &forward.tables {
        assert_eq!(
            table.verified_rows,
            seeded_rows.get(&table.table).copied(),
            "{}",
            table.table
        );
    }
    assert!(forward.tables.iter().all(|t| !t.elapsed.is_zero() || t.written == 0));
    let mut pg = hub.connect().await;
    let progress: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_namespace WHERE nspname = 'ah_migrate'")
            .fetch_one(&mut pg)
            .await
            .expect("look for the progress schema");
    assert_eq!(
        progress, 0,
        "a clean finish drops the tool's progress schema"
    );

    // Writes on PostgreSQL after the cutover: row 3 of every table deleted
    // (children first), row 2 changed where a free text column allows, and a
    // fourth row inserted (parents first). Append-only tables refuse the
    // delete and the update by trigger; the rest must take them.
    let mut deleted = 0;
    for table in generator.order.clone().iter().rev() {
        if let Some(condition) = generator.key_condition(table, 3) {
            if pg
                .execute(format!("DELETE FROM \"{table}\" WHERE {condition}").as_str())
                .await
                .is_ok()
            {
                deleted += 1;
            }
        }
    }
    let mut updated = 0;
    for table in generator.order.clone() {
        let hints = generator.hints(&table);
        let key: BTreeSet<String> =
            generator.keys.get(&table).cloned().unwrap_or_default().into_iter().collect();
        let referencing: BTreeSet<String> = generator
            .foreign_keys
            .get(&table)
            .into_iter()
            .flatten()
            .flat_map(|(c, _, _)| c.clone())
            .collect();
        let free = generator.columns[&table].iter().find(|c| {
            c.data_type == "text"
                && !c.generated
                && !key.contains(&c.name)
                && !referencing.contains(&c.name)
                && !hints.contains_key(&c.name)
        });
        if let (Some(column), Some(condition)) = (free, generator.key_condition(&table, 2)) {
            let statement = format!(
                "UPDATE \"{table}\" SET \"{}\" = 'changed after the cutover' WHERE {condition}",
                column.name
            );
            if pg.execute(statement.as_str()).await.is_ok() {
                updated += 1;
            }
        }
    }
    let mut inserted = 0;
    for table in generator.order.clone() {
        if generator.write_row(&mut pg, &table, 4).await.is_ok() {
            inserted += 1;
        }
    }
    assert!(deleted > 150, "only {deleted} tables took a delete");
    assert!(updated > 50, "only {updated} tables took an update");
    assert!(inserted > 150, "only {inserted} tables took an insert");

    // The rollback: the reverse delta to SQLite, verified per table.
    let reverse = migrate(&lite, &hub.url, Direction::PostgresToSqlite, &verified())
        .await
        .expect("reverse delta to SQLite");
    assert!(
        total(&reverse, |t| t.deleted) >= deleted as u64,
        "deletes reached SQLite: {reverse:?}"
    );
    assert!(total(&reverse, |t| t.written) >= (updated + inserted) as u64);

    // Nothing changed since: a forward run writes and deletes nothing.
    let again = migrate(&lite, &hub.url, Direction::SqliteToPostgres, &verified())
        .await
        .expect("a second forward run");
    assert_eq!(total(&again, |t| t.written + t.deleted), 0, "{again:?}");

    seed.drop().await;
    hub.drop().await;
}

#[tokio::test]
async fn migrate_refuses_a_table_without_a_delta_rule() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lite = sqlite_fixture(dir.path()).await;
    sqlite(&lite)
        .await
        .execute("CREATE TABLE stray_unruled (id INTEGER PRIMARY KEY, note TEXT)")
        .await
        .expect("add a table without a rule");
    let target = OwnedDatabase::create("hm_norule").await;
    let error = migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("a table without a rule must stop the tool");
    match &error {
        MigrateError::Refused(problems) => assert!(
            problems
                .iter()
                .any(|p| p.contains("stray_unruled") && p.contains("no delta rule")),
            "{problems:?}"
        ),
        other => panic!("expected a refusal, got {other}"),
    }
    assert_eq!(
        target.public_tables().await,
        0,
        "the target was touched before the refusal"
    );
    target.drop().await;
}

#[tokio::test]
async fn a_sqlcipher_source_copies_with_its_key_and_a_wrong_key_fails_before_any_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let key = [0x5a; 32];
    let db = Database::open_sqlite_path_keyed(
        &path,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(key),
    )
    .await
    .expect("create an encrypted SQLite database");
    sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES ('00000000-0000-4000-8000-0000000000aa', 'Encrypted', 'encrypted', 'active') ON CONFLICT DO NOTHING")
        .execute(db.pool())
        .await
        .expect("write a row");
    db.close().await;
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).unwrap_or(true),
        "the fixture is encrypted"
    );

    // A wrong key, through the same registry the server's keyed connect reads.
    ah_local_db::daemon_db_key::install_daemon_database_key(
        &path,
        SymmetricKey::from_bytes([0x11; 32]),
    );
    let target = OwnedDatabase::create("hm_cipher").await;
    let error = migrate(
        &path,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("a wrong key must fail");
    let text = error.to_string();
    assert!(text.contains("wrong or missing database key"), "{text}");
    assert_eq!(
        target.public_tables().await,
        0,
        "a wrong key touched the target"
    );

    // The right key copies.
    ah_local_db::daemon_db_key::install_daemon_database_key(&path, SymmetricKey::from_bytes(key));
    let report = migrate(&path, &target.url, Direction::SqliteToPostgres, &verified())
        .await
        .expect("the right key copies");
    let orgs = report.tables.iter().find(|t| t.table == "orgs").expect("orgs copied");
    assert!(orgs.verified_rows.unwrap_or(0) >= 1);
    let mut pg = target.connect().await;
    let name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE slug = 'encrypted'")
        .fetch_one(&mut pg)
        .await
        .expect("the encrypted row arrived");
    assert_eq!(name, "Encrypted");
    target.drop().await;
}

#[tokio::test]
async fn a_run_killed_mid_table_resumes_and_verifies_equal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = OwnedDatabase::migrated("hm_rseed").await;
    let mut generator = Generator::read(&mut seed.connect().await).await;
    generator.fill(&mut seed.connect().await, 3).await;
    let lite = sqlite_fixture(dir.path()).await;
    let seeded = migrate(&lite, &seed.url, Direction::PostgresToSqlite, &verified())
        .await
        .expect("seed SQLite");
    let seeded_rows: BTreeMap<String, Option<u64>> =
        seeded.tables.iter().map(|t| (t.table.clone(), t.verified_rows)).collect();

    let target = OwnedDatabase::create("hm_resume").await;
    let interrupted = MigrateOptions {
        batch_rows: 1,
        stop_after_batches: Some(40),
        ..Default::default()
    };
    match migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &interrupted,
    )
    .await
    {
        Err(MigrateError::Interrupted(40)) => {}
        other => panic!("expected the test hook to stop the run, got {other:?}"),
    }
    let mut pg = target.connect().await;
    let finished: i64 = sqlx::query_scalar("SELECT count(*) FROM ah_migrate.finished_tables")
        .fetch_one(&mut pg)
        .await
        .expect("the progress schema survives an interrupted run");
    assert!(finished > 0, "some tables finished before the stop");

    let resumed = migrate(&lite, &target.url, Direction::SqliteToPostgres, &verified())
        .await
        .expect("the run resumes and verifies");
    assert!(
        resumed.tables.iter().any(|t| t.resumed),
        "finished tables were skipped"
    );
    // Every row's content hash was compared by --verify; the counts are the
    // seed's own.
    for table in &resumed.tables {
        assert_eq!(
            table.verified_rows, seeded_rows[&table.table],
            "{}",
            table.table
        );
    }
    seed.drop().await;
    target.drop().await;
}

#[tokio::test]
async fn a_diverged_append_only_row_is_refused_by_its_trigger_not_rewritten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = OwnedDatabase::migrated("hm_aseed").await;
    let mut generator = Generator::read(&mut seed.connect().await).await;
    generator.fill(&mut seed.connect().await, 2).await;
    let lite = sqlite_fixture(dir.path()).await;
    migrate(
        &lite,
        &seed.url,
        Direction::PostgresToSqlite,
        &MigrateOptions::default(),
    )
    .await
    .expect("seed SQLite");
    let target = OwnedDatabase::create("hm_append").await;
    migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect("first copy");

    // The source's append-only log diverges (its own trigger dropped to let
    // the edit through): the copy must not rewrite the target's row, and the
    // target's trigger says why.
    let mut source = sqlite(&lite).await;
    source
        .execute("DROP TRIGGER policy_decision_log_no_update")
        .await
        .expect("drop the source trigger");
    // Any text column that is not part of the key.
    let column: String = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('policy_decision_log') WHERE pk = 0 AND upper(type) = 'TEXT' ORDER BY cid LIMIT 1",
    )
    .fetch_one(&mut source)
    .await
    .expect("a text column of policy_decision_log");
    // One row, its value kept unique (the column may carry a UNIQUE index).
    let edited = source
        .execute(
            format!(
                "UPDATE policy_decision_log SET \"{column}\" = \"{column}\" || '-rewritten-at-the-source' \
                 WHERE rowid = (SELECT min(rowid) FROM policy_decision_log)"
            )
            .as_str(),
        )
        .await
        .expect("edit the log")
        .rows_affected();
    assert!(edited > 0, "the fixture has policy_decision_log rows");
    let error = migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("the target's append-only trigger refuses the rewrite");
    assert!(error.to_string().contains("policy_decision_log"), "{error}");
    seed.drop().await;
    target.drop().await;
}

#[tokio::test]
async fn an_unclassified_table_with_rows_is_refused_unless_accepted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lite = sqlite_fixture(dir.path()).await;
    let mut connection = sqlite(&lite).await;
    // repository_catalog is not migrated (rules.rs); its rows still stop the
    // tool unless the operator names it.
    let columns: Vec<(String, i64)> = sqlx::query_as(
        "SELECT name, \"notnull\" FROM pragma_table_info('repository_catalog') WHERE dflt_value IS NULL",
    )
    .fetch_all(&mut connection)
    .await
    .expect("read columns");
    let names: Vec<String> = columns
        .iter()
        .filter(|(_, required)| *required == 1)
        .map(|(n, _)| format!("\"{n}\""))
        .collect();
    let values: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            if n == "\"vcs_type\"" {
                "'git'".to_string()
            } else {
                format!("'v{i}'")
            }
        })
        .collect();
    connection
        .execute(
            format!(
                "INSERT INTO repository_catalog ({}) VALUES ({})",
                names.join(", "),
                values.join(", ")
            )
            .as_str(),
        )
        .await
        .expect("write a repository_catalog row");
    let target = OwnedDatabase::create("hm_unclass").await;
    let error = migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("rows in a table PostgreSQL does not have stop the tool");
    assert!(error.to_string().contains("repository_catalog"), "{error}");
    assert!(error.to_string().contains("--accept-unmigrated"), "{error}");
    let accepted = MigrateOptions {
        accept_unmigrated: ["repository_catalog".to_string()].into(),
        ..Default::default()
    };
    let report = migrate(&lite, &target.url, Direction::SqliteToPostgres, &accepted)
        .await
        .expect("named, the rows are left behind knowingly");
    assert_eq!(
        report.left_behind,
        vec![("repository_catalog".to_string(), 1)]
    );
    target.drop().await;
}

#[tokio::test]
async fn an_orphan_reference_is_refused_before_any_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = OwnedDatabase::migrated("hm_oseed").await;
    let mut generator = Generator::read(&mut seed.connect().await).await;
    generator.fill(&mut seed.connect().await, 1).await;
    let lite = sqlite_fixture(dir.path()).await;
    migrate(
        &lite,
        &seed.url,
        Direction::PostgresToSqlite,
        &MigrateOptions::default(),
    )
    .await
    .expect("seed SQLite");
    // A child row whose parent is gone (SQLite does not enforce foreign keys
    // unless asked to).
    let (child, columns, parent, _) = generator
        .foreign_keys
        .iter()
        .flat_map(|(t, keys)| {
            keys.iter().map(move |(c, p, pc)| (t.clone(), c.clone(), p.clone(), pc.clone()))
        })
        .find(|(t, c, p, _)| {
            t != p && c.len() == 1 && generator.rows.get(t).is_some_and(|r| !r.is_empty())
        })
        .expect("a single-column foreign key with rows");
    let mut connection = sqlite(&lite).await;
    connection.execute("PRAGMA foreign_keys = OFF").await.expect("pragma");
    let updated = connection
        .execute(
            format!(
                "UPDATE \"{child}\" SET \"{}\" = 'no-such-parent-0000'",
                columns[0]
            )
            .as_str(),
        )
        .await;
    let updated = match updated {
        Ok(result) if result.rows_affected() > 0 => true,
        // An integer reference.
        _ => connection
            .execute(format!("UPDATE \"{child}\" SET \"{}\" = 987654321", columns[0]).as_str())
            .await
            .map(|r| r.rows_affected() > 0)
            .unwrap_or(false),
    };
    assert!(updated, "could not orphan {child}.{}", columns[0]);
    let target = OwnedDatabase::create("hm_orphan").await;
    let error = migrate(
        &lite,
        &target.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("an orphan stops the tool");
    let text = error.to_string();
    assert!(text.contains(&child) && text.contains(&parent), "{text}");
    let mut pg = target.connect().await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM orgs")
        .fetch_one(&mut pg)
        .await
        .expect("count");
    let seeded: i64 = 1;
    assert!(rows <= seeded, "rows were written before the refusal");
    seed.drop().await;
    target.drop().await;
}

#[tokio::test]
async fn the_hub_inserts_after_a_copy_without_an_id_collision() {
    // A copy fills serial and identity columns with the source's ids. The
    // hub inserts without an id, so each sequence must be past them; without
    // that, the first insert takes id 1, which the copy already wrote.
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = OwnedDatabase::migrated("hm_sseed").await;
    let mut generator = Generator::read(&mut seed.connect().await).await;
    generator.fill(&mut seed.connect().await, 3).await;
    let lite = sqlite_fixture(dir.path()).await;
    migrate(
        &lite,
        &seed.url,
        Direction::PostgresToSqlite,
        &MigrateOptions::default(),
    )
    .await
    .expect("seed SQLite");
    let hub = OwnedDatabase::create("hm_serial").await;
    migrate(
        &lite,
        &hub.url,
        Direction::SqliteToPostgres,
        &MigrateOptions::default(),
    )
    .await
    .expect("copy to PostgreSQL");

    let mut pg = hub.connect().await;
    let fed: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text FROM information_schema.columns c \
         WHERE c.table_schema = 'public' \
           AND pg_get_serial_sequence(quote_ident(c.table_name), c.column_name) IS NOT NULL",
    )
    .fetch_all(&mut pg)
    .await
    .expect("find the serial columns");
    let copied: Vec<&(String, String)> =
        fed.iter().filter(|(t, _)| generator.order.contains(t)).collect();
    assert!(
        copied.len() >= 15,
        "only {} serial columns in copied tables: {fed:?}",
        copied.len()
    );
    let mut collisions = Vec::new();
    for (table, column) in copied {
        if let Err(error) = generator
            .write_row_without(&mut pg, table, 7, std::slice::from_ref(column))
            .await
        {
            collisions.push(format!("{table}.{column}: {error}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "inserts without an id failed after the copy:\n{}",
        collisions.join("\n")
    );
    seed.drop().await;
    hub.drop().await;
}

// ---------------------------------------------------------------------------
// The schema facts the merge keys rest on, one test each, so that a migration
// that changes one fails by name (hub-ha, 2026-12-01).
// ---------------------------------------------------------------------------

/// The merge keys the tool chooses for today's two schemas: the SQLite
/// schema as the server migrates a new file, the PostgreSQL schema as the
/// single-owner mode migrates a new database.
async fn real_merge_keys(prefix: &str) -> BTreeMap<String, Vec<String>> {
    let dir = tempfile::tempdir().expect("tempdir");
    let lite = sqlite_fixture(dir.path()).await;
    let lite_schema = ah_local_db::hub_migrate::schema::read_sqlite(&mut sqlite(&lite).await)
        .await
        .expect("read the SQLite schema");
    let pg = OwnedDatabase::migrated(prefix).await;
    let pg_schema = ah_local_db::hub_migrate::schema::read_postgres(&mut pg.connect().await)
        .await
        .expect("read the PostgreSQL schema");
    pg.drop().await;
    ah_local_db::hub_migrate::merge_keys(&lite_schema, &pg_schema)
        .expect("today's schemas plan without a refusal")
}

fn columns(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

/// PostgreSQL keys these chat tables by SQLite's key plus the owner columns;
/// the larger key is the merge key.
macro_rules! owner_extended_key {
    ($test:ident, $table:literal, [$($sqlite_key:literal),+]) => {
        #[tokio::test]
        async fn $test() {
            let keys = real_merge_keys("hm_key").await;
            let mut expected = columns(&["org_id", "owner_user_id"]);
            expected.extend(columns(&[$($sqlite_key),+]));
            assert_eq!(
                keys.get($table),
                Some(&expected),
                "{}: PostgreSQL's key is no longer SQLite's ({:?}) plus org_id and owner_user_id",
                $table,
                [$($sqlite_key),+]
            );
        }
    };
}

owner_extended_key!(
    chat_accounts_merges_on_the_owner_extended_key,
    "chat_accounts",
    ["provider", "account_key"]
);
owner_extended_key!(
    chat_backfill_cursors_merges_on_the_owner_extended_key,
    "chat_backfill_cursors",
    ["provider", "profile_name"]
);
owner_extended_key!(
    chat_session_aliases_merges_on_the_owner_extended_key,
    "chat_session_aliases",
    ["old_session_id"]
);
owner_extended_key!(
    chat_sync_account_throttle_merges_on_the_owner_extended_key,
    "chat_sync_account_throttle",
    ["provider", "account_key"]
);
owner_extended_key!(
    chat_sync_accounts_merges_on_the_owner_extended_key,
    "chat_sync_accounts",
    ["provider", "account_key", "account_context"]
);
owner_extended_key!(
    chat_sync_conversations_merges_on_the_owner_extended_key,
    "chat_sync_conversations",
    ["provider", "account_key", "provider_conversation_id"]
);
owner_extended_key!(
    chat_sync_listings_merges_on_the_owner_extended_key,
    "chat_sync_listings",
    [
        "provider",
        "account_key",
        "provider_conversation_id",
        "profile_name",
        "account_context"
    ]
);

#[tokio::test]
async fn tenant_data_keys_merges_on_org_id_which_tenant_id_mirrors() {
    let keys = real_merge_keys("hm_key").await;
    assert_eq!(keys.get("tenant_data_keys"), Some(&columns(&["org_id"])));
}

#[tokio::test]
async fn chat_blind_index_merges_on_its_blob_key() {
    let keys = real_merge_keys("hm_key").await;
    let key = keys.get("chat_blind_index").expect("chat_blind_index is copied");
    assert!(key.iter().any(|c| c == "token_hmac"), "{key:?}");
}

#[tokio::test]
async fn a_table_sds30_dropped_from_sqlite_is_skipped_when_empty_and_refused_with_rows() {
    // SDS30 drops chat_blind_index (and chat_fts_snapshots, history_blind_index
    // where it has them) from a SQLite database when they are small, while
    // PostgreSQL keeps the tables.
    let dir = tempfile::tempdir().expect("tempdir");
    let lite = sqlite_fixture(dir.path()).await;
    let mut connection = sqlite(&lite).await;
    let dropped: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('chat_blind_index', 'chat_fts_snapshots', 'history_blind_index')",
    )
    .fetch_all(&mut connection)
    .await
    .expect("list the blind-index tables");
    assert!(
        dropped.contains(&"chat_blind_index".to_string()),
        "{dropped:?}"
    );
    for table in &dropped {
        connection
            .execute(format!("DROP TABLE \"{table}\"").as_str())
            .await
            .expect("drop the table as SDS30 does");
    }
    drop(connection);

    // Empty on PostgreSQL: skipped, with a note.
    let empty = OwnedDatabase::create("hm_sds30").await;
    let report = migrate(&lite, &empty.url, Direction::SqliteToPostgres, &verified())
        .await
        .expect("a dropped table that PostgreSQL holds no rows of is skipped");
    assert!(
        report.absent_from_sqlite.contains(&("chat_blind_index".to_string(), 0)),
        "{:?}",
        report.absent_from_sqlite
    );
    assert!(!report.tables.iter().any(|t| t.table == "chat_blind_index"));
    empty.drop().await;

    // Rows on PostgreSQL: refused unless named. (A rollback into the SQLite
    // database that lacks the table: the PostgreSQL rows would be left out.)
    let full = OwnedDatabase::migrated("hm_sds30r").await;
    let mut generator = Generator::read(&mut full.connect().await).await;
    generator.fill(&mut full.connect().await, 1).await;
    let error = migrate(
        &lite,
        &full.url,
        Direction::PostgresToSqlite,
        &MigrateOptions::default(),
    )
    .await
    .expect_err("rows PostgreSQL holds of a table the SQLite side dropped stop the tool");
    assert!(
        error.to_string().contains("chat_blind_index")
            && error.to_string().contains("--accept-unmigrated"),
        "{error}"
    );
    let accepted = MigrateOptions {
        accept_unmigrated: dropped.iter().cloned().collect(),
        ..Default::default()
    };
    let report = migrate(&lite, &full.url, Direction::PostgresToSqlite, &accepted)
        .await
        .expect("named, the PostgreSQL rows are left out knowingly");
    assert!(
        report
            .absent_from_sqlite
            .iter()
            .any(|(t, rows)| t == "chat_blind_index" && *rows >= 1),
        "{:?}",
        report.absent_from_sqlite
    );
    full.drop().await;
}
