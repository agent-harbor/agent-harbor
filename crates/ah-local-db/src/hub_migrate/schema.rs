// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the two schemas hold, read at run time: tables, columns with their
//! declared types, primary keys and foreign keys (FHA-M5). Nothing here is a
//! hard-coded list; the rules in [`super::rules`] are checked against it.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::Row;

/// Tables each side's migrator owns (its tracking table and the retired
/// chain's). They describe that side's migration history, not hub data, and
/// are never copied.
pub fn is_migrator_table(name: &str) -> bool {
    name == crate::migrations::SCHEMA_MIGRATIONS_TABLE || name == "_sqlx_migrations"
}

/// One column of one side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// The declared type: SQLite's declared type, PostgreSQL's
    /// `information_schema.columns.data_type`.
    pub declared: String,
    /// PostgreSQL only: `GENERATED ALWAYS AS (...) STORED`.
    pub generated: bool,
    /// PostgreSQL only: the column a generated column is computed from, when
    /// its expression is that column alone, possibly cast
    /// (`session_org_id` is `(org_id)::uuid`).
    pub generated_from: Option<String>,
}

/// A foreign key: `columns` of the table reference `parent_columns` of
/// `parent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    /// The referencing columns.
    pub columns: Vec<String>,
    /// The referenced table.
    pub parent: String,
    /// The referenced columns.
    pub parent_columns: Vec<String>,
}

/// One table of one side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// Its name.
    pub name: String,
    /// Its columns, in declaration order.
    pub columns: Vec<Column>,
    /// The primary key's columns, in key order (empty: none).
    pub primary_key: Vec<String>,
    /// Its foreign keys.
    pub foreign_keys: Vec<ForeignKey>,
    /// PostgreSQL only: pairs of columns the catalog keeps equal, `(a, b)`
    /// for "a always equals b", from a CHECK that is exactly that equality
    /// or a trigger function that fills one from the other (see
    /// [`equal_pairs_of_check`], [`equal_pairs_of_trigger`]).
    pub equal_pairs: Vec<(String, String)>,
}

impl Table {
    /// The column named `name`.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }
}

/// A whole schema, by table name.
pub type Schema = BTreeMap<String, Table>;

/// Quote an identifier for either dialect (both use the SQL standard's double
/// quotes).
pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Read the SQLite schema (every table but SQLite's own and the migrators').
pub async fn read_sqlite(connection: &mut sqlx::SqliteConnection) -> Result<Schema, sqlx::Error> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut schema = Schema::new();
    for name in names.into_iter().filter(|name| !is_migrator_table(name)) {
        let info = sqlx::query("SELECT name, type, pk FROM pragma_table_info(?) ORDER BY cid")
            .bind(&name)
            .fetch_all(&mut *connection)
            .await?;
        let mut columns = Vec::new();
        let mut keyed: Vec<(i64, String)> = Vec::new();
        for row in &info {
            let column: String = row.try_get("name")?;
            let declared: String = row.try_get("type")?;
            let pk: i64 = row.try_get("pk")?;
            if pk > 0 {
                keyed.push((pk, column.clone()));
            }
            columns.push(Column {
                name: column,
                declared,
                generated: false,
                generated_from: None,
            });
        }
        keyed.sort();
        let fk_rows = sqlx::query(
            "SELECT id, seq, \"table\" AS parent, \"from\" AS child, \"to\" AS target \
             FROM pragma_foreign_key_list(?) ORDER BY id, seq",
        )
        .bind(&name)
        .fetch_all(&mut *connection)
        .await?;
        let mut foreign_keys: BTreeMap<i64, ForeignKey> = BTreeMap::new();
        for row in &fk_rows {
            let id: i64 = row.try_get("id")?;
            let parent: String = row.try_get("parent")?;
            let child: String = row.try_get("child")?;
            // `to` is NULL when the key references the parent's primary key.
            let target: Option<String> = row.try_get("target")?;
            let entry = foreign_keys.entry(id).or_insert_with(|| ForeignKey {
                columns: Vec::new(),
                parent,
                parent_columns: Vec::new(),
            });
            entry.columns.push(child);
            entry.parent_columns.push(target.unwrap_or_default());
        }
        schema.insert(
            name.clone(),
            Table {
                name,
                columns,
                primary_key: keyed.into_iter().map(|(_, column)| column).collect(),
                foreign_keys: foreign_keys.into_values().collect(),
                equal_pairs: Vec::new(),
            },
        );
    }
    Ok(schema)
}

/// Read the PostgreSQL schema of `public` (every base table but the
/// migrators').
pub async fn read_postgres(connection: &mut sqlx::PgConnection) -> Result<Schema, sqlx::Error> {
    let columns = sqlx::query(
        "SELECT c.table_name::text AS table_name, c.column_name::text AS column_name, \
                c.data_type::text AS data_type, c.is_generated::text AS is_generated, \
                c.generation_expression::text AS generation_expression \
         FROM information_schema.columns c \
         JOIN information_schema.tables t \
           ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
         WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' \
         ORDER BY c.table_name, c.ordinal_position",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut schema = Schema::new();
    for row in &columns {
        let table: String = row.try_get("table_name")?;
        if is_migrator_table(&table) {
            continue;
        }
        let entry = schema.entry(table.clone()).or_insert_with(|| Table {
            name: table,
            columns: Vec::new(),
            primary_key: Vec::new(),
            foreign_keys: Vec::new(),
            equal_pairs: Vec::new(),
        });
        let expression: Option<String> = row.try_get("generation_expression")?;
        entry.columns.push(Column {
            name: row.try_get("column_name")?,
            declared: row.try_get("data_type")?,
            generated: row.try_get::<String, _>("is_generated")? == "ALWAYS",
            generated_from: expression.as_deref().and_then(single_column),
        });
    }
    // Constraints from the catalog, with the key columns in key order.
    let constraints = sqlx::query(
        "SELECT con.contype::text AS kind, rel.relname::text AS table_name, \
                parent.relname::text AS parent, \
                ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(n, i) \
                      JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n ORDER BY k.i) AS cols, \
                ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(n, i) \
                      JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.n ORDER BY k.i) AS parent_cols \
         FROM pg_constraint con \
         JOIN pg_class rel ON rel.oid = con.conrelid \
         LEFT JOIN pg_class parent ON parent.oid = con.confrelid \
         WHERE con.connamespace = 'public'::regnamespace AND con.contype IN ('p', 'f') \
         ORDER BY rel.relname, con.conname",
    )
    .fetch_all(&mut *connection)
    .await?;
    for row in &constraints {
        let table: String = row.try_get("table_name")?;
        let Some(entry) = schema.get_mut(&table) else {
            continue;
        };
        let kind: String = row.try_get("kind")?;
        let cols: Vec<String> = row.try_get("cols")?;
        if kind == "p" {
            entry.primary_key = cols;
        } else {
            entry.foreign_keys.push(ForeignKey {
                columns: cols,
                parent: row.try_get::<Option<String>, _>("parent")?.unwrap_or_default(),
                parent_columns: row.try_get("parent_cols")?,
            });
        }
    }
    // Columns the catalog keeps equal: single-equality CHECKs, and the
    // assignments of the row triggers' functions.
    let checks = sqlx::query(
        "SELECT rel.relname::text AS table_name, pg_get_constraintdef(con.oid) AS definition \
         FROM pg_constraint con JOIN pg_class rel ON rel.oid = con.conrelid \
         WHERE con.connamespace = 'public'::regnamespace AND con.contype = 'c'",
    )
    .fetch_all(&mut *connection)
    .await?;
    for row in &checks {
        let table: String = row.try_get("table_name")?;
        let definition: String = row.try_get("definition")?;
        if let Some(entry) = schema.get_mut(&table) {
            entry.equal_pairs.extend(equal_pairs_of_check(&definition));
        }
    }
    let triggers = sqlx::query(
        "SELECT rel.relname::text AS table_name, p.prosrc AS source \
         FROM pg_trigger t JOIN pg_class rel ON rel.oid = t.tgrelid JOIN pg_proc p ON p.oid = t.tgfoid \
         WHERE NOT t.tgisinternal AND rel.relnamespace = 'public'::regnamespace",
    )
    .fetch_all(&mut *connection)
    .await?;
    for row in &triggers {
        let table: String = row.try_get("table_name")?;
        let source: String = row.try_get("source")?;
        if let Some(entry) = schema.get_mut(&table) {
            entry.equal_pairs.extend(equal_pairs_of_trigger(&source));
        }
    }
    for table in schema.values_mut() {
        table.equal_pairs.sort();
        table.equal_pairs.dedup();
    }
    Ok(schema)
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The pair a CHECK keeps equal, when the whole constraint is one equality of
/// two columns: `CHECK ((NOT (a IS DISTINCT FROM b)))` or `CHECK ((a = b))`.
/// Both directions are returned. Anything else (a conjunction, a literal) is
/// not an equality of columns and gives nothing.
pub fn equal_pairs_of_check(definition: &str) -> Vec<(String, String)> {
    let Some(body) = definition.trim().strip_prefix("CHECK") else {
        return Vec::new();
    };
    let body: String = body.chars().filter(|c| *c != '(' && *c != ')').collect();
    let body = body.trim().replace('"', "");
    let pair = if let Some(rest) = body.strip_prefix("NOT ") {
        rest.split_once(" IS DISTINCT FROM ")
    } else {
        body.split_once(" = ")
    };
    match pair {
        Some((a, b)) if is_identifier(a.trim()) && is_identifier(b.trim()) => {
            let (a, b) = (a.trim().to_string(), b.trim().to_string());
            vec![(a.clone(), b.clone()), (b, a)]
        }
        _ => Vec::new(),
    }
}

/// The pairs a PL/pgSQL row trigger fills from each other:
/// `NEW.a := COALESCE(NEW.a, NEW.b)` says "a takes b when it is not given"
/// (`ah_hosted_parity_dual_key_fn` fills `tenant_id` and `org_id` so).
pub fn equal_pairs_of_trigger(source: &str) -> Vec<(String, String)> {
    let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    let mut pairs = Vec::new();
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("new.") {
        rest = &rest[at + 4..];
        let Some((target, after)) = rest.split_once(":=coalesce(new.") else {
            continue;
        };
        if !is_identifier(target) {
            continue;
        }
        let Some((first, after)) = after.split_once(",new.") else {
            continue;
        };
        let Some((second, _)) = after.split_once(')') else {
            continue;
        };
        if first == target && is_identifier(second) {
            pairs.push((target.to_string(), second.to_string()));
        }
    }
    pairs
}

/// The column a generation expression is, when it is one column, perhaps
/// parenthesized and cast: `(org_id)::uuid` is `org_id`.
fn single_column(expression: &str) -> Option<String> {
    let mut text = expression.trim();
    if let Some((before, _cast)) = text.rsplit_once("::") {
        text = before.trim();
    }
    let text = text.trim_start_matches('(').trim_end_matches(')').trim();
    let name = text.trim_matches('"');
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| name.to_string())
}

/// The tables in an order where every table comes after the tables its
/// foreign keys reference (self-references aside): the order rows are
/// inserted in. Deletes go in the reverse order. Fails on a cycle, which the
/// schema does not have today (checked 2026-12-01: 73 foreign keys, no cycle).
pub fn parents_first(schema: &Schema, tables: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut order = Vec::new();
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    fn visit<'a>(
        name: &'a str,
        schema: &'a Schema,
        tables: &BTreeSet<String>,
        state: &mut BTreeMap<&'a str, u8>,
        order: &mut Vec<String>,
        path: &mut Vec<&'a str>,
    ) -> Result<(), String> {
        match state.get(name) {
            Some(2) => return Ok(()),
            Some(1) => {
                path.push(name);
                return Err(format!("foreign keys form a cycle: {}", path.join(" -> ")));
            }
            _ => {}
        }
        state.insert(name, 1);
        path.push(name);
        if let Some(table) = schema.get(name) {
            for key in &table.foreign_keys {
                if key.parent != name && tables.contains(&key.parent) {
                    visit(&key.parent, schema, tables, state, order, path)?;
                }
            }
        }
        path.pop();
        state.insert(name, 2);
        order.push(name.to_string());
        Ok(())
    }
    for name in tables {
        visit(
            name,
            schema,
            tables,
            &mut state,
            &mut order,
            &mut Vec::new(),
        )?;
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::single_column;

    #[test]
    fn an_equality_check_of_two_columns_pairs_them_and_nothing_else_does() {
        assert_eq!(
            super::equal_pairs_of_check("CHECK ((NOT (tenant_id IS DISTINCT FROM org_id)))"),
            vec![
                ("tenant_id".to_string(), "org_id".to_string()),
                ("org_id".to_string(), "tenant_id".to_string())
            ]
        );
        assert_eq!(super::equal_pairs_of_check("CHECK ((a = b))").len(), 2);
        assert!(super::equal_pairs_of_check("CHECK (((a = b) AND (c > 0)))").is_empty());
        assert!(super::equal_pairs_of_check("CHECK ((status = 'x'::text))").is_empty());
        assert!(super::equal_pairs_of_check("CHECK ((length(a) > 0))").is_empty());
    }

    #[test]
    fn a_coalescing_trigger_pairs_the_column_with_its_fallback() {
        let source = "BEGIN\n  IF TG_OP = 'INSERT' THEN\n    NEW.tenant_id := COALESCE(NEW.tenant_id, NEW.org_id);\n    NEW.org_id := COALESCE(NEW.org_id, NEW.tenant_id);\n  END IF;\n  RETURN NEW;\nEND";
        let pairs = super::equal_pairs_of_trigger(source);
        assert!(
            pairs.contains(&("tenant_id".to_string(), "org_id".to_string())),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("org_id".to_string(), "tenant_id".to_string())),
            "{pairs:?}"
        );
        assert!(
            super::equal_pairs_of_trigger("BEGIN NEW.updated_at := now(); RETURN NEW; END")
                .is_empty()
        );
    }

    #[test]
    fn a_generation_expression_of_one_column_names_it() {
        assert_eq!(single_column("(org_id)::uuid").as_deref(), Some("org_id"));
        assert_eq!(single_column("org_id").as_deref(), Some("org_id"));
        assert_eq!(
            single_column("(\"org_id\")::uuid").as_deref(),
            Some("org_id")
        );
        assert_eq!(single_column("(a || b)"), None);
        assert_eq!(single_column("lower(name)"), None);
    }
}
