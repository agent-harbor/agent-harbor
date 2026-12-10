// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The tenant isolation registry checked against this crate's convergence.
//!
//! `specs/Hosted-Tenant-Isolation.md` § "Registry" is the tenant isolation
//! registry: for every relation that carries a tenant column it states the
//! column, the class and the privileges of each serving principal, and a
//! reviewer checks a new relation's class and grants against it. It is kept by
//! hand, and it drifted from what this crate converges: 51 converged tenant
//! relations had no row, and the rows of `workspaces` and `fs_snapshots`
//! understated the request role's privileges (issues
//! `2026-12-10-the-tenant-isolation-registry-omits-51-tenant-relations-that-ah-migrate-converges.org`
//! and
//! `2026-12-10-the-tenant-isolation-registry-understates-the-request-roles-privileges-on-workspaces-and-fs-snapshots.org`).
//!
//! The tests here read the spec at run time, parse every table under
//! § "Registry" (its subsections included) whose first column is `Table` or
//! `Relation`, and compare each row with the constants the convergence in
//! `lib.rs` issues its grants from:
//!
//! * `registry_lists_every_relation_ah_migrate_converges`: every relation this
//!   crate converges has exactly one row, with the class, the tenant (or
//!   user) column and the forced row-level security its convergence gives it,
//!   and every row of a class this crate converges (L, R, S, G, B, U) names a
//!   relation it converges;
//! * `registry_privileges_match_ah_migrate_grants`: on each of those rows,
//!   every principal's table and column privileges are exactly the ones the
//!   convergence grants, and "—" where it grants nothing.
//!
//! The expectations come from the constants the `GRANT`s are issued from.
//! The few grants `lib.rs` writes inline instead (the maintenance read, and
//! the column grants of `INLINE_COLUMN_GRANTS`) are read from its source, so
//! a changed inline grant fails too.
//!
//! Out of their reach: the notes column (additional policies, sequence
//! grants) and the remarks other than `gated` (notes on the policies), the
//! grants of the platform-converged class P rows, which this crate does not
//! issue, and which relation each convergence statement reaches (a constant
//! moved to another statement). The catalog itself is checked against the
//! same posture by the real-hosted boot checks
//! (`crates/ah-rest-server/src/dependencies.rs`).

use std::collections::{BTreeMap, BTreeSet};

use super::TestLog;
use crate::{
    AUDIT_EVENTS_DELIVERY_PRIVILEGES, AUDIT_EVENTS_REQUEST_PRIVILEGES, COMMANDS_GATEWAY_PRIVILEGES,
    CREDENTIAL_GRANTS_DELIVERY_PRIVILEGES, CREDENTIAL_GRANTS_GATEWAY_PRIVILEGES,
    EXECUTOR_FEATURES_GATEWAY_PRIVILEGES, EXECUTOR_FEATURES_REQUEST_PRIVILEGES,
    EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES, ISSUED_SVIDS_GATEWAY_PRIVILEGES,
    ISSUED_SVIDS_REQUEST_COLUMN_PRIVILEGES, ISSUED_SVIDS_REQUEST_PRIVILEGES,
    REPOSITORY_FETCHER_PRIVILEGES, REQUEST_SIGNED_TENANT_TABLES,
    RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES, RESOURCE_BRANCHES_REQUEST_PRIVILEGES,
    RESOURCE_BRANCHES_TENANT_COLUMN, RESOURCE_INTENTS_REQUEST_PRIVILEGES,
    RESOURCE_INTENTS_TENANT_COLUMN, SERVER_NODES_GATEWAY_PRIVILEGES,
    SESSION_DELIVERY_OPERATIONS_DELIVERY_PRIVILEGES,
    SESSION_DELIVERY_OPERATIONS_REQUEST_PRIVILEGES, SESSION_DELIVERY_SOURCE_DELIVERY_PRIVILEGES,
    SESSION_DELIVERY_SOURCE_REQUEST_PRIVILEGES, SESSION_DELIVERY_SOURCE_TABLES,
    SESSION_SUPERVISION_LEDGER_REQUEST_PRIVILEGES, SESSION_SUPERVISION_LEDGER_TABLES,
    SHARE_GRANTS_REQUEST_PRIVILEGES, TASK_OPERATIONS_REQUEST_PRIVILEGES,
    TASK_WAIT_EVENTS_REQUEST_PRIVILEGES, UNSERVED_TENANT_TABLES, UNSERVED_TENANTLESS_TABLES,
    WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES, WORKFLOW_RUNS_REQUEST_PRIVILEGES,
    WORKSPACE_FEED_EVENTS_DELIVERY_PRIVILEGES, WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES,
    WORKSPACE_FEED_SWEEP_PRIVILEGES, WORKSPACES_DELIVERY_PRIVILEGES,
    WORKSPACES_REQUEST_COLUMN_PRIVILEGES, WORKSPACES_REQUEST_PRIVILEGES,
};

/// The spec that holds the registry, from this crate's manifest directory.
const SPEC_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../specs/Hosted-Tenant-Isolation.md"
);

/// The registry's heading. The section runs to the next level-2 heading, so
/// its `###` subsections (the relations without a tenant column, the
/// user-scoped and badge relations, the history) belong to it.
const REGISTRY_HEADING: &str = "## Registry";

/// The first-column headers of the registry's tables.
const RELATION_HEADERS: [&str; 2] = ["Table", "Relation"];

/// Every class letter § "Classes" defines.
const KNOWN_CLASSES: [char; 10] = ['P', 'L', 'R', 'S', 'G', 'B', 'U', 'N', 'K', '?'];

/// The classes whose relations this crate converges (§ "Classes", "Converged
/// by"). A row of one of them must name a relation this crate converges; the
/// other classes are the platform's.
const CONVERGED_CLASSES: [char; 6] = ['L', 'R', 'S', 'G', 'B', 'U'];

/// The remark of the maintenance read (`S (gated)`): SELECT only through the
/// gated `ah_maintenance_read` policy. No other grant may carry it.
const GATED_REMARK: &str = "gated";

/// This crate's source. Most grants are issued from constants the tests
/// import; the ones `lib.rs` writes inline in its SQL (the maintenance read
/// and the column grants of [`INLINE_COLUMN_GRANTS`]) are read from here, so
/// a changed inline grant fails the privileges test instead of passing
/// unseen.
const CONVERGENCE_SOURCE: &str = include_str!("../lib.rs");

/// The column grants `lib.rs` writes inline, privilege keyword included,
/// rather than from a constant: (keyword, columns placeholder, table
/// placeholder, grantee placeholder) of each
/// `GRANT <keyword> ({columns}) ON TABLE {table} TO {grantee}`.
/// [`converged_relations`] takes each keyword from here
/// ([`inline_column_privilege`]), and [`inline_grant_problems`] holds the
/// source to exactly this list.
const INLINE_COLUMN_GRANTS: [(&str, &str, &str, &str); 6] = [
    // `task_operations`: the background login's column-only read.
    (
        "SELECT",
        "background_columns",
        "task_operations",
        "delivery_worker",
    ),
    // `workflow_runs`: the background login's column-only read.
    ("SELECT", "run_columns", "workflow_runs", "delivery_worker"),
    // The vault relations: the request role's column-only UPDATE.
    ("UPDATE", "columns", "table", "request"),
    // `commands`: the gateway's column-only UPDATE.
    ("UPDATE", "update_columns", "commands", "gateway"),
    // `executor_credential_grants`: the gateway's burn of a grant.
    ("UPDATE", "burn_columns", "credential_grants", "gateway"),
    // `executor_features`: the gateway's column-only UPDATE.
    (
        "UPDATE",
        "gateway_columns",
        "executor_features_table",
        "gateway",
    ),
];

/// A database principal the registry gives a privilege column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Principal {
    Request,
    Worker,
    DeliveryWorker,
    Gateway,
    Maintenance,
    BadgeService,
}

impl Principal {
    const ALL: [Self; 6] = [
        Self::Request,
        Self::Worker,
        Self::DeliveryWorker,
        Self::Gateway,
        Self::Maintenance,
        Self::BadgeService,
    ];

    /// The role name as the registry's column headers write it.
    const fn role(self) -> &'static str {
        match self {
            Self::Request => "ah_request",
            Self::Worker => "ah_worker",
            Self::DeliveryWorker => "ah_session_delivery_worker",
            Self::Gateway => "ah_executor_gateway",
            Self::Maintenance => "ah_maintenance",
            Self::BadgeService => "ah_badge_service",
        }
    }

    /// The principals a column header covers: one role, or both worker logins
    /// for the badge table's `workers` column.
    fn of_header(header: &str) -> &'static [Self] {
        match header {
            "ah_request" => &[Self::Request],
            "ah_worker" => &[Self::Worker],
            "ah_session_delivery_worker" => &[Self::DeliveryWorker],
            "ah_executor_gateway" => &[Self::Gateway],
            "ah_maintenance" => &[Self::Maintenance],
            "ah_badge_service" => &[Self::BadgeService],
            "workers" => &[Self::Worker, Self::DeliveryWorker],
            _ => &[],
        }
    }
}

/// A privilege the registry has a letter for (§ "Registry": S, I, U, D).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Privilege {
    Select,
    Insert,
    Update,
    Delete,
}

impl Privilege {
    /// A privilege keyword of a convergence `GRANT`. Any other privilege
    /// (TRUNCATE, REFERENCES, TRIGGER) has no registry letter, so a grant of
    /// one is reported rather than dropped.
    fn from_keyword(keyword: &str) -> Result<Self, String> {
        match keyword {
            "SELECT" => Ok(Self::Select),
            "INSERT" => Ok(Self::Insert),
            "UPDATE" => Ok(Self::Update),
            "DELETE" => Ok(Self::Delete),
            other => Err(format!("privilege `{other}` has no registry letter")),
        }
    }

    fn from_letter(letter: &str) -> Result<Self, String> {
        match letter {
            "S" => Ok(Self::Select),
            "I" => Ok(Self::Insert),
            "U" => Ok(Self::Update),
            "D" => Ok(Self::Delete),
            other => Err(format!("`{other}` is not a privilege letter (S, I, U, D)")),
        }
    }

    const fn letter(self) -> char {
        match self {
            Self::Select => 'S',
            Self::Insert => 'I',
            Self::Update => 'U',
            Self::Delete => 'D',
        }
    }
}

/// The columns of a column-level grant, as the registry writes them: by name
/// (`` U(`team_id`) ``) or by count (`U(3 columns)`). A converged grant always
/// names them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Columns {
    Named(BTreeSet<String>),
    Count(usize),
}

/// One principal's privileges on one relation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Grant {
    /// Table-level privileges.
    table: BTreeSet<Privilege>,
    /// Column-level privileges.
    columns: BTreeMap<Privilege, Columns>,
    /// The remark in parentheses after a registry cell (`S (gated)`). On a
    /// converged grant it is a remark the row must carry: `gated` for the
    /// maintenance read of the forced floor.
    remark: Option<String>,
}

impl Grant {
    /// Table-level privileges from a convergence grant list
    /// (`"SELECT, INSERT, DELETE"`).
    fn of_table(privileges: &str) -> Result<Self, String> {
        let mut grant = Self::default();
        for keyword in privileges.split(',') {
            let privilege = Privilege::from_keyword(keyword.trim())
                .map_err(|error| format!("in `{privileges}`: {error}"))?;
            if !grant.table.insert(privilege) {
                return Err(format!("`{privileges}` repeats {}", keyword.trim()));
            }
        }
        Ok(grant)
    }

    /// Add a column-level grant from a convergence grant
    /// (`"UPDATE (team_id, enrollment_state)"`).
    fn with_column_grant(self, grant: &str) -> Result<Self, String> {
        let (keyword, columns) = grant
            .split_once('(')
            .and_then(|(keyword, rest)| Some((keyword, rest.trim_end().strip_suffix(')')?)))
            .ok_or_else(|| format!("`{grant}` is not a `PRIVILEGE (columns)` grant"))?;
        let privilege = Privilege::from_keyword(keyword.trim())?;
        let columns: Vec<&str> = columns.split(',').map(str::trim).collect();
        if columns.iter().any(|column| column.is_empty()) {
            return Err(format!("`{grant}` has an empty column name"));
        }
        Ok(self.with_columns(privilege, &columns))
    }

    /// Add column-level `privilege` on `columns`; no columns adds nothing.
    fn with_columns(mut self, privilege: Privilege, columns: &[&str]) -> Self {
        if !columns.is_empty() {
            self.columns.insert(
                privilege,
                Columns::Named(columns.iter().map(|column| (*column).to_string()).collect()),
            );
        }
        self
    }

    /// The maintenance read every forced floor carries: SELECT, only through
    /// the gated `ah_maintenance_read` policy (§ "The forced tenant floor").
    /// [`maintenance_grant_problems`] holds every inline maintenance `GRANT`
    /// of `lib.rs` to this SELECT.
    fn gated_select() -> Self {
        Self {
            table: BTreeSet::from([Privilege::Select]),
            columns: BTreeMap::new(),
            remark: Some(GATED_REMARK.to_string()),
        }
    }

    fn is_empty(&self) -> bool {
        self.table.is_empty() && self.columns.is_empty()
    }

    /// Whether this registry cell states the converged grant `converged`:
    /// the same table privileges, the same column grants (a column list the
    /// cell gives by count must have that many columns), and the remark the
    /// converged grant requires, if any. A cell may carry another remark (a
    /// note on the policies, as `(two policies)`), but never the maintenance
    /// gate's on a grant that has no gate.
    fn states(&self, converged: &Self) -> bool {
        let columns_agree = self.columns.len() == converged.columns.len()
            && converged.columns.iter().all(|(privilege, columns)| {
                match (self.columns.get(privilege), columns) {
                    (Some(Columns::Named(stated)), Columns::Named(granted)) => stated == granted,
                    (Some(Columns::Count(count)), Columns::Named(granted)) => {
                        *count == granted.len()
                    }
                    _ => false,
                }
            });
        let remark_agrees = match &converged.remark {
            Some(remark) => self.remark.as_ref() == Some(remark),
            None => self.remark.as_deref() != Some(GATED_REMARK),
        };
        self.table == converged.table && columns_agree && remark_agrees
    }

    /// The registry notation of a converged grant, its columns named:
    /// `S/I/D + U(2 columns: a, b)`, or `—` for none.
    fn render(&self) -> String {
        let mut parts = Vec::new();
        if !self.table.is_empty() {
            parts.push(
                self.table
                    .iter()
                    .map(|privilege| privilege.letter().to_string())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
        for (privilege, columns) in &self.columns {
            parts.push(match columns {
                Columns::Named(names) => format!(
                    "{}({} column{}: {})",
                    privilege.letter(),
                    names.len(),
                    if names.len() == 1 { "" } else { "s" },
                    names.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
                Columns::Count(count) => format!("{}({count} columns)", privilege.letter()),
            });
        }
        let rendered = if parts.is_empty() {
            "—".to_string()
        } else {
            parts.join(" + ")
        };
        match &self.remark {
            Some(remark) => format!("{rendered} ({remark})"),
            None => rendered,
        }
    }
}

/// Split the trailing remark off a registry cell: a last parenthesised group
/// that a space precedes (`S (gated)`, `S(6 columns) (two policies)`). A
/// column grant's parentheses follow its letter directly (`U(3 columns)`), so
/// they are never a remark.
fn split_remark(cell: &str) -> (&str, Option<String>) {
    let Some(inner) = cell.strip_suffix(')') else {
        return (cell, None);
    };
    let mut depth = 0usize;
    for (index, character) in inner.char_indices().rev() {
        match character {
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' => {
                let before = &inner[..index];
                return if before.ends_with(' ') {
                    (before.trim_end(), Some(inner[index + 1..].to_string()))
                } else {
                    (cell, None)
                };
            }
            _ => {}
        }
    }
    (cell, None)
}

/// Parse the columns of a registry column grant: `N columns` (or `1 column`),
/// or a comma-separated list of backticked column names.
fn parse_columns(text: &str) -> Result<Columns, String> {
    let text = text.trim();
    if let Some((count, noun)) = text.split_once(' ') {
        if noun == "columns" || noun == "column" {
            let count: usize =
                count.parse().map_err(|_| format!("`{text}` is not a column count"))?;
            return if (count == 1) == (noun == "column") && count > 0 {
                Ok(Columns::Count(count))
            } else {
                Err(format!("`{text}` miscounts its columns"))
            };
        }
    }
    let mut names = BTreeSet::new();
    for name in text.split(',') {
        let name = name.trim();
        let bare = name
            .strip_prefix('`')
            .and_then(|name| name.strip_suffix('`'))
            .filter(|bare| {
                !bare.is_empty()
                    && bare
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
            .ok_or_else(|| format!("`{name}` is not a backticked column name"))?;
        if !names.insert(bare.to_string()) {
            return Err(format!("`{text}` names `{bare}` twice"));
        }
    }
    Ok(Columns::Named(names))
}

/// Parse one privilege cell of the registry, in the notation of its legend:
/// table privileges as letters joined by `/` (`S/I/U/D`), column grants
/// joined by ` + ` (`` U(`team_id`) ``, `U(3 columns)`), `—` for none, and at
/// most one trailing remark (`S (gated)`). `inh.` (the delivery worker holds
/// exactly the platform worker's privileges) is resolved by the caller.
fn parse_cell(cell: &str) -> Result<Grant, String> {
    let cell = cell.trim();
    if cell == "—" {
        return Ok(Grant::default());
    }
    let (body, remark) = split_remark(cell);
    let mut grant = Grant {
        remark,
        ..Grant::default()
    };
    for (index, part) in body.split(" + ").enumerate() {
        let part = part.trim();
        if let Some((letter, columns)) = part.split_once('(') {
            let columns = columns
                .strip_suffix(')')
                .ok_or_else(|| format!("`{part}` in `{cell}` does not close its column list"))?;
            let privilege =
                Privilege::from_letter(letter).map_err(|error| format!("in `{cell}`: {error}"))?;
            let columns =
                parse_columns(columns).map_err(|error| format!("in `{cell}`: {error}"))?;
            if grant.columns.insert(privilege, columns).is_some() {
                return Err(format!(
                    "`{cell}` repeats a {} column grant",
                    privilege.letter()
                ));
            }
        } else if index == 0 {
            for letter in part.split('/') {
                let privilege = Privilege::from_letter(letter)
                    .map_err(|error| format!("in `{cell}`: {error}"))?;
                if !grant.table.insert(privilege) {
                    return Err(format!("`{cell}` repeats {letter}"));
                }
            }
        } else {
            return Err(format!(
                "`{part}` in `{cell}` is neither the leading table privileges nor a column grant"
            ));
        }
    }
    Ok(grant)
}

/// Parse a class cell: one class letter, or several joined by ` + `.
fn parse_classes(cell: &str) -> Result<BTreeSet<char>, String> {
    cell.split('+')
        .map(|part| {
            let mut characters = part.trim().chars();
            match (characters.next(), characters.next()) {
                (Some(class), None) if KNOWN_CLASSES.contains(&class) => Ok(class),
                _ => Err(format!("`{cell}` is not a class of § \"Classes\"")),
            }
        })
        .collect()
}

/// The first backticked identifier of a cell (`` `owner_org_id` (nullable) ``).
fn first_identifier(cell: &str) -> Option<&str> {
    let (_, rest) = cell.split_once('`')?;
    let (identifier, _) = rest.split_once('`')?;
    Some(identifier)
}

/// One row of a registry table.
struct Row {
    relation: String,
    /// The spec line it is on (1-based), for messages.
    line: usize,
    /// Its cells by header, the headers without backticks.
    cells: BTreeMap<String, String>,
}

impl Row {
    fn cell(&self, header: &str) -> Option<&str> {
        self.cells.get(header).map(String::as_str)
    }

    /// The principal columns this row's table has, with each cell.
    fn principal_cells(&self) -> BTreeMap<Principal, &str> {
        let mut cells = BTreeMap::new();
        for (header, cell) in &self.cells {
            for principal in Principal::of_header(header) {
                cells.insert(*principal, cell.as_str());
            }
        }
        cells
    }

    /// The privileges this row states for `principal`, or `None` when its
    /// table has no column for it. `inh.` in the delivery worker's column
    /// stands for the platform worker's cell.
    fn stated(&self, principal: Principal) -> Option<Result<Grant, String>> {
        let cells = self.principal_cells();
        let cell = *cells.get(&principal)?;
        if principal == Principal::DeliveryWorker && cell == "inh." {
            return Some(match cells.get(&Principal::Worker) {
                Some(worker) => parse_cell(worker),
                None => Err("`inh.` with no ah_worker column to inherit from".to_string()),
            });
        }
        Some(parse_cell(cell))
    }
}

/// Split a table line into its cells. `\|` is a literal pipe.
fn table_cells(line: &str) -> Option<Vec<String>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.peek() == Some(&'|') => {
                cell.push('|');
                characters.next();
            }
            '|' => cells.push(std::mem::take(&mut cell).trim().to_string()),
            other => cell.push(other),
        }
    }
    cells.push(cell.trim().to_string());
    Some(cells)
}

fn is_separator(cells: &[String]) -> bool {
    cells.iter().all(|cell| {
        let dashes = cell.trim_start_matches(':').trim_end_matches(':');
        !dashes.is_empty() && dashes.chars().all(|character| character == '-')
    })
}

/// Every row of every registry table in `spec`: the tables under
/// [`REGISTRY_HEADING`], up to the next level-2 heading, whose first column
/// is one of [`RELATION_HEADERS`]. A malformed table or row is an error, not
/// a skip: a table line that does not start a table with a separator under
/// its header, as the rows after a blank line inside a table do, would
/// otherwise drop those rows unseen.
fn registry_rows(spec: &str) -> Result<Vec<Row>, String> {
    let lines: Vec<&str> = spec.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim_end() == REGISTRY_HEADING)
        .ok_or_else(|| format!("the spec has no `{REGISTRY_HEADING}` heading"))?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let mut rows = Vec::new();
    let mut index = start + 1;
    while index < end {
        if !lines[index].trim_start().starts_with('|') {
            index += 1;
            continue;
        }
        // A table line here starts a table: the rows of the tables before it
        // were consumed below. It is a header, and the separator under it
        // has one cell per header.
        let header_line = index + 1;
        let header = table_cells(lines[index])
            .ok_or_else(|| format!("spec line {header_line}: a table line must end with `|`"))?;
        let separated = lines
            .get(index + 1)
            .and_then(|line| table_cells(line))
            .is_some_and(|separator| is_separator(&separator) && separator.len() == header.len());
        if !separated {
            return Err(format!(
                "spec line {header_line}: a table line with no `| --- |` separator of {} cells \
                 under it, so it heads no table (a blank line inside a table splits it)",
                header.len()
            ));
        }
        let header: Vec<String> = header.iter().map(|cell| cell.replace('`', "")).collect();
        let is_registry_table = RELATION_HEADERS.contains(&header[0].as_str());
        index += 2;
        while index < end && lines[index].trim_start().starts_with('|') {
            if is_registry_table {
                let line = index + 1;
                let cells = table_cells(lines[index])
                    .ok_or_else(|| format!("spec line {line}: a table row must end with `|`"))?;
                if cells.len() != header.len() {
                    return Err(format!(
                        "spec line {line}: {} cells under {} headers",
                        cells.len(),
                        header.len()
                    ));
                }
                let relation = first_identifier(&cells[0])
                    .filter(|relation| cells[0] == format!("`{relation}`"))
                    .ok_or_else(|| {
                        format!(
                            "spec line {line}: `{}` is not one backticked relation",
                            cells[0]
                        )
                    })?
                    .to_string();
                rows.push(Row {
                    relation,
                    line,
                    cells: header.iter().cloned().zip(cells).collect(),
                });
            }
            index += 1;
        }
    }
    Ok(rows)
}

/// How much of a relation's posture this crate converges.
#[derive(Clone, Copy, Debug)]
enum Posture {
    /// The forced floor keyed on this column, and the complete ACL: every
    /// principal holds exactly its grant, maintenance the gated read.
    Forced(&'static str),
    /// The complete ACL of a relation without row-level security.
    Unforced,
    /// Only these principals' grants, on a relation the platform registers
    /// and converges.
    Slice(&'static [Principal]),
}

/// One relation this crate converges, as its constants say.
struct Converged {
    relation: &'static str,
    /// The § "Classes" letters its convergence gives it, of
    /// [`CONVERGED_CLASSES`]; empty where the registry states another class
    /// or none.
    classes: BTreeSet<char>,
    posture: Posture,
    /// The converged privileges. A principal [`Converged::checked`] names
    /// but this map does not holds nothing.
    grants: BTreeMap<Principal, Grant>,
    /// Where the expectation comes from, for messages.
    source: &'static str,
}

impl Converged {
    fn new(
        relation: &'static str,
        classes: &str,
        posture: Posture,
        source: &'static str,
        grants: Vec<(Principal, Grant)>,
    ) -> Self {
        let mut grants: BTreeMap<Principal, Grant> = grants.into_iter().collect();
        if matches!(posture, Posture::Forced(_)) {
            grants.insert(Principal::Maintenance, Grant::gated_select());
        }
        Self {
            relation,
            classes: classes.chars().collect(),
            posture,
            grants,
            source,
        }
    }

    /// The principals whose privileges this crate converges on the relation.
    fn checked(&self) -> &'static [Principal] {
        match self.posture {
            Posture::Forced(_) | Posture::Unforced => &Principal::ALL,
            Posture::Slice(principals) => principals,
        }
    }

    fn grant(&self, principal: Principal) -> Grant {
        self.grants.get(&principal).cloned().unwrap_or_default()
    }
}

/// Every relation this crate converges, with the class, floor and grants its
/// convergence (`converge_session_delivery_policy` and the functions it
/// calls) gives it, read from the same constants the `GRANT`s are issued
/// from.
fn converged_relations() -> Result<Vec<Converged>, String> {
    use Principal::{BadgeService, DeliveryWorker, Gateway, Request};
    let table = Grant::of_table;
    let org = Posture::Forced("org_id");
    let mut relations = Vec::new();

    // Class L: the supervision ledgers, the delivery journal and its
    // sources, the operations and runs the background login scans, the
    // workspace feed and the repository state fetcher, and `audit_events`
    // (also in the platform's optional list, so `P + L` in the registry).
    for relation in SESSION_SUPERVISION_LEDGER_TABLES {
        relations.push(Converged::new(
            relation,
            "L",
            org,
            "SESSION_SUPERVISION_LEDGER_TABLES",
            vec![(
                Request,
                table(SESSION_SUPERVISION_LEDGER_REQUEST_PRIVILEGES)?,
            )],
        ));
    }
    relations.push(Converged::new(
        "session_delivery_operations",
        "L",
        org,
        "SESSION_DELIVERY_OPERATIONS_*_PRIVILEGES",
        vec![
            (
                Request,
                table(SESSION_DELIVERY_OPERATIONS_REQUEST_PRIVILEGES)?,
            ),
            (
                DeliveryWorker,
                table(SESSION_DELIVERY_OPERATIONS_DELIVERY_PRIVILEGES)?,
            ),
        ],
    ));
    for relation in SESSION_DELIVERY_SOURCE_TABLES {
        relations.push(Converged::new(
            relation,
            "L",
            org,
            "SESSION_DELIVERY_SOURCE_TABLES",
            vec![
                (Request, table(SESSION_DELIVERY_SOURCE_REQUEST_PRIVILEGES)?),
                (
                    DeliveryWorker,
                    table(SESSION_DELIVERY_SOURCE_DELIVERY_PRIVILEGES)?,
                ),
            ],
        ));
    }
    relations.push(Converged::new(
        "task_operations",
        "L",
        org,
        "TASK_OPERATIONS_REQUEST_PRIVILEGES, HOSTED_BACKGROUND_OPERATION_COLUMNS",
        vec![
            (Request, table(TASK_OPERATIONS_REQUEST_PRIVILEGES)?),
            (
                DeliveryWorker,
                Grant::default().with_columns(
                    inline_column_privilege("background_columns")?,
                    &ah_local_db::HOSTED_BACKGROUND_OPERATION_COLUMNS,
                ),
            ),
        ],
    ));
    relations.push(Converged::new(
        "workflow_runs",
        "L",
        org,
        "WORKFLOW_RUNS_REQUEST_PRIVILEGES, HOSTED_BACKGROUND_RUN_COLUMNS",
        vec![
            (Request, table(WORKFLOW_RUNS_REQUEST_PRIVILEGES)?),
            (
                DeliveryWorker,
                Grant::default().with_columns(
                    inline_column_privilege("run_columns")?,
                    &ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS,
                ),
            ),
        ],
    ));
    relations.push(Converged::new(
        "workspace_feed_events",
        "L",
        org,
        "WORKSPACE_FEED_EVENTS_*_PRIVILEGES",
        vec![
            (Request, table(WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES)?),
            (
                DeliveryWorker,
                table(WORKSPACE_FEED_EVENTS_DELIVERY_PRIVILEGES)?,
            ),
        ],
    ));
    for (relation, privileges) in
        WORKSPACE_FEED_SWEEP_PRIVILEGES.into_iter().chain(REPOSITORY_FETCHER_PRIVILEGES)
    {
        relations.push(Converged::new(
            relation,
            "L",
            org,
            "WORKSPACE_FEED_SWEEP_PRIVILEGES, REPOSITORY_FETCHER_PRIVILEGES",
            vec![(DeliveryWorker, table(privileges)?)],
        ));
    }
    relations.push(Converged::new(
        "audit_events",
        "L",
        org,
        "AUDIT_EVENTS_*_PRIVILEGES",
        vec![
            (Request, table(AUDIT_EVENTS_REQUEST_PRIVILEGES)?),
            (DeliveryWorker, table(AUDIT_EVENTS_DELIVERY_PRIVILEGES)?),
        ],
    ));

    // Class R: the request-signed relations, the organization vault, and
    // `workspaces` (also class L: the commit sweep reads it).
    for (relation, privileges) in REQUEST_SIGNED_TENANT_TABLES {
        relations.push(Converged::new(
            relation,
            "R",
            org,
            "REQUEST_SIGNED_TENANT_TABLES",
            vec![(Request, table(privileges)?)],
        ));
    }
    relations.push(Converged::new(
        "share_grants",
        "R",
        org,
        "SHARE_GRANTS_REQUEST_PRIVILEGES",
        vec![(Request, table(SHARE_GRANTS_REQUEST_PRIVILEGES)?)],
    ));
    relations.push(Converged::new(
        "resource_intents",
        "R",
        Posture::Forced(RESOURCE_INTENTS_TENANT_COLUMN),
        "RESOURCE_INTENTS_REQUEST_PRIVILEGES",
        vec![(Request, table(RESOURCE_INTENTS_REQUEST_PRIVILEGES)?)],
    ));
    relations.push(Converged::new(
        "resource_branches",
        "R",
        Posture::Forced(RESOURCE_BRANCHES_TENANT_COLUMN),
        "RESOURCE_BRANCHES_REQUEST_*",
        vec![(
            Request,
            table(RESOURCE_BRANCHES_REQUEST_PRIVILEGES)?
                .with_column_grant(RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES)?,
        )],
    ));
    relations.push(Converged::new(
        "task_wait_events",
        "R",
        org,
        "TASK_WAIT_EVENTS_REQUEST_PRIVILEGES",
        vec![(Request, table(TASK_WAIT_EVENTS_REQUEST_PRIVILEGES)?)],
    ));
    relations.push(Converged::new(
        "workflow_node_instances",
        "R",
        org,
        "WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES",
        vec![(Request, table(WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES)?)],
    ));
    relations.push(Converged::new(
        "workspaces",
        "RL",
        org,
        "WORKSPACES_*_PRIVILEGES",
        vec![
            (
                Request,
                table(WORKSPACES_REQUEST_PRIVILEGES)?
                    .with_column_grant(WORKSPACES_REQUEST_COLUMN_PRIVILEGES)?,
            ),
            (DeliveryWorker, table(WORKSPACES_DELIVERY_PRIVILEGES)?),
        ],
    ));

    // Classes R and S: the vault, split by owner kind.
    for relation in ah_local_db::HOSTED_VAULT_RELATIONS {
        let (classes, posture) = match relation.scope {
            ah_local_db::HostedVaultScope::Org => ("R", org),
            ah_local_db::HostedVaultScope::User => ("S", Posture::Forced("user_id")),
        };
        relations.push(Converged::new(
            relation.table,
            classes,
            posture,
            "HOSTED_VAULT_RELATIONS",
            vec![(
                Request,
                table(relation.request_privileges)?.with_columns(
                    inline_column_privilege("columns")?,
                    relation.request_update_columns,
                ),
            )],
        ));
    }

    // Class G: the executor gateway's control plane.
    relations.push(Converged::new(
        "executor_features",
        "G",
        org,
        "EXECUTOR_FEATURES_*_PRIVILEGES",
        vec![
            (Request, table(EXECUTOR_FEATURES_REQUEST_PRIVILEGES)?),
            (
                Gateway,
                table(EXECUTOR_FEATURES_GATEWAY_PRIVILEGES)?.with_columns(
                    inline_column_privilege("gateway_columns")?,
                    &ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS,
                ),
            ),
        ],
    ));
    relations.push(Converged::new(
        "executor_gateways",
        "G",
        org,
        "EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES",
        vec![(Gateway, table(EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES)?)],
    ));
    relations.push(Converged::new(
        "issued_svids",
        "G",
        Posture::Forced("tenant"),
        "ISSUED_SVIDS_*_PRIVILEGES",
        vec![
            (
                Request,
                table(ISSUED_SVIDS_REQUEST_PRIVILEGES)?
                    .with_column_grant(ISSUED_SVIDS_REQUEST_COLUMN_PRIVILEGES)?,
            ),
            (Gateway, table(ISSUED_SVIDS_GATEWAY_PRIVILEGES)?),
        ],
    ));
    relations.push(Converged::new(
        "executor_credential_grants",
        "G",
        org,
        "CREDENTIAL_GRANTS_*_PRIVILEGES",
        vec![
            (
                Gateway,
                table(CREDENTIAL_GRANTS_GATEWAY_PRIVILEGES)?.with_columns(
                    inline_column_privilege("burn_columns")?,
                    &ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS,
                ),
            ),
            (
                DeliveryWorker,
                table(CREDENTIAL_GRANTS_DELIVERY_PRIVILEGES)?,
            ),
        ],
    ));
    // The gateway's slice of the platform-registered `commands` (`P + G`).
    relations.push(Converged::new(
        "commands",
        "G",
        Posture::Slice(&[Gateway]),
        "COMMANDS_GATEWAY_PRIVILEGES, HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS",
        vec![(
            Gateway,
            table(COMMANDS_GATEWAY_PRIVILEGES)?.with_columns(
                inline_column_privilege("update_columns")?,
                &ah_local_db::HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS,
            ),
        )],
    ));

    // Class B: the badge service's relations.
    for relation in ah_local_db::HOSTED_BADGE_RELATIONS {
        let posture = match relation.scope {
            ah_local_db::HostedBadgeScope::Org => org,
            ah_local_db::HostedBadgeScope::User => Posture::Forced("user_id"),
        };
        relations.push(Converged::new(
            relation.table,
            "B",
            posture,
            "HOSTED_BADGE_RELATIONS",
            vec![(BadgeService, table(relation.service_privileges)?)],
        ));
    }

    // Class U: the floor and no serving authority at all.
    for relation in UNSERVED_TENANT_TABLES {
        relations.push(Converged::new(
            relation,
            "U",
            org,
            "UNSERVED_TENANT_TABLES",
            Vec::new(),
        ));
    }

    // Without a tenant column: the gateway's replica registry, and the
    // unserved relations no grantee but the owner keeps anything on.
    relations.push(Converged::new(
        "server_nodes",
        "",
        Posture::Unforced,
        "SERVER_NODES_GATEWAY_PRIVILEGES",
        vec![(Gateway, table(SERVER_NODES_GATEWAY_PRIVILEGES)?)],
    ));
    for relation in UNSERVED_TENANTLESS_TABLES {
        relations.push(Converged::new(
            relation,
            "",
            Posture::Unforced,
            "UNSERVED_TENANTLESS_TABLES",
            Vec::new(),
        ));
    }

    // The platform's worker-direct anti-replay set (class N): this crate
    // revokes every request privilege the platform's schema-wide grant gives.
    relations.push(Converged::new(
        "start_token_uses",
        "",
        Posture::Slice(&[Request]),
        "converge_session_delivery_policy (start_token_uses revoke)",
        Vec::new(),
    ));

    let mut seen = BTreeSet::new();
    for relation in &relations {
        if !seen.insert(relation.relation) {
            return Err(format!(
                "{} is converged twice ({}); the constants overlap",
                relation.relation, relation.source
            ));
        }
    }
    Ok(relations)
}

/// An inline column grant of `lib.rs`: (keyword, columns placeholder, table
/// placeholder, grantee placeholder).
type InlineColumnGrant = (String, String, String, String);

/// The privilege `lib.rs` grants inline on the columns its `{columns}`
/// placeholder names, as [`INLINE_COLUMN_GRANTS`] records it.
fn inline_column_privilege(columns: &str) -> Result<Privilege, String> {
    let mut keywords = INLINE_COLUMN_GRANTS
        .iter()
        .filter(|(_, placeholder, _, _)| *placeholder == columns)
        .map(|(keyword, ..)| *keyword);
    match (keywords.next(), keywords.next()) {
        (Some(keyword), None) => Privilege::from_keyword(keyword),
        _ => Err(format!(
            "INLINE_COLUMN_GRANTS has no single grant on `{{{columns}}}`"
        )),
    }
}

/// `source` with every Rust string continuation removed, as the compiler
/// removes it: a `\` that ends a line, the line break and the next line's
/// leading whitespace. A `GRANT` written over several lines then reads as one.
fn join_string_continuations(source: &str) -> String {
    let mut joined = String::with_capacity(source.len());
    let mut characters = source.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' && characters.peek() == Some(&'\n') {
            characters.next();
            while characters.next_if(|next| next.is_whitespace()).is_some() {}
            continue;
        }
        joined.push(character);
    }
    joined
}

/// The fragments of `joined` (a [`join_string_continuations`] text) that
/// contain `needle`, cut at every `;` and `"` and with their whitespace
/// collapsed: one SQL statement of a format string each, or the part of one
/// before an escaped quote.
fn sql_fragments(joined: &str, needle: &str) -> Vec<String> {
    joined
        .split([';', '"'])
        .filter(|fragment| fragment.contains(needle))
        .map(|fragment| fragment.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// Whether `name` is a format placeholder's name (`table`, `audit_table`).
fn is_placeholder_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Every inline grant of `source` to `{maintenance}` is the gated read
/// [`Grant::gated_select`] models, `GRANT SELECT ON TABLE {table} TO
/// {maintenance}`; the placeholder's one other use is the
/// `ah_maintenance_read` policy that gates it. Any other statement naming
/// the placeholder is reported, and so is a source with no such grant.
fn maintenance_grant_problems(source: &str) -> Vec<String> {
    let joined = join_string_continuations(source);
    let mut problems = Vec::new();
    let mut grants = 0usize;
    for fragment in sql_fragments(&joined, "{maintenance}") {
        if fragment.starts_with("CREATE POLICY ah_maintenance_read ON {") {
            continue;
        }
        let table = fragment
            .strip_prefix("GRANT SELECT ON TABLE {")
            .and_then(|rest| rest.strip_suffix("} TO {maintenance}"));
        if table.is_some_and(is_placeholder_name) {
            grants += 1;
        } else {
            problems.push(format!(
                "lib.rs: `{fragment}` names the maintenance role, but the registry's \
                 maintenance read is only `GRANT SELECT ON TABLE {{table}} TO {{maintenance}}`"
            ));
        }
    }
    if grants == 0 {
        problems.push(
            "lib.rs: no `GRANT SELECT ON TABLE {table} TO {maintenance}` found, so the \
             maintenance read the registry states was not read from it"
                .to_string(),
        );
    }
    problems
}

/// The inline column grants of `source`: each
/// `GRANT <keyword> ({columns}) ON TABLE {table} TO {grantee}`. A statement
/// that opens like one (`GRANT ` and then ` ({`) but does not parse is an
/// error.
fn inline_column_grants(source: &str) -> Result<BTreeSet<InlineColumnGrant>, String> {
    let joined = join_string_continuations(source);
    let mut grants = BTreeSet::new();
    for fragment in sql_fragments(&joined, " ({") {
        let Some(rest) = fragment.strip_prefix("GRANT ") else {
            continue;
        };
        let parsed = rest.split_once(" ({").and_then(|(keyword, rest)| {
            let (columns, rest) = rest.split_once("}) ON TABLE {")?;
            let (table, grantee) = rest.split_once("} TO {")?;
            Some((keyword, columns, table, grantee.strip_suffix('}')?))
        });
        let Some((keyword, columns, table, grantee)) = parsed else {
            return Err(format!(
                "lib.rs: `{fragment}` is not a `GRANT <privilege> ({{columns}}) ON TABLE \
                 {{table}} TO {{grantee}}`"
            ));
        };
        grants.insert((
            keyword.to_string(),
            columns.to_string(),
            table.to_string(),
            grantee.to_string(),
        ));
    }
    Ok(grants)
}

/// The grants `source` writes inline, held to the model the registry is
/// compared with: every maintenance grant the gated read, and the column
/// grants exactly [`INLINE_COLUMN_GRANTS`].
fn inline_grant_problems(source: &str) -> Vec<String> {
    let mut problems = maintenance_grant_problems(source);
    let expected: BTreeSet<InlineColumnGrant> = INLINE_COLUMN_GRANTS
        .iter()
        .map(|(keyword, columns, table, grantee)| {
            (
                (*keyword).to_string(),
                (*columns).to_string(),
                (*table).to_string(),
                (*grantee).to_string(),
            )
        })
        .collect();
    match inline_column_grants(source) {
        Ok(found) => {
            for (keyword, columns, table, grantee) in found.difference(&expected) {
                problems.push(format!(
                    "lib.rs grants {keyword} on `{{{columns}}}` of `{{{table}}}` to \
                     `{{{grantee}}}`, which INLINE_COLUMN_GRANTS does not list"
                ));
            }
            for (keyword, columns, table, grantee) in expected.difference(&found) {
                problems.push(format!(
                    "INLINE_COLUMN_GRANTS lists {keyword} on `{{{columns}}}` of `{{{table}}}` \
                     to `{{{grantee}}}`, which lib.rs does not grant"
                ));
            }
        }
        Err(error) => problems.push(error),
    }
    problems
}

/// The registry's rows and this crate's relations, both parsed, with the
/// spec's location in the log.
fn registry_and_convergence(log: &mut TestLog) -> (Vec<Row>, Vec<Converged>) {
    let spec = std::fs::read_to_string(SPEC_PATH)
        .unwrap_or_else(|error| panic!("read the registry spec {SPEC_PATH}: {error}"));
    let rows = registry_rows(&spec).unwrap_or_else(|error| panic!("parse {SPEC_PATH}: {error}"));
    let converged = converged_relations()
        .unwrap_or_else(|error| panic!("read this crate's convergence constants: {error}"));
    log.record(&format!(
        "{SPEC_PATH}: {} registry rows; {} relations converged",
        rows.len(),
        converged.len()
    ));
    (rows, converged)
}

/// Index rows by relation, reporting every relation listed more than once.
fn rows_by_relation<'a>(rows: &'a [Row], problems: &mut Vec<String>) -> BTreeMap<&'a str, &'a Row> {
    let mut by_relation: BTreeMap<&str, &Row> = BTreeMap::new();
    for row in rows {
        if let Some(first) = by_relation.insert(row.relation.as_str(), row) {
            problems.push(format!(
                "{} is listed twice, on spec lines {} and {}",
                row.relation, first.line, row.line
            ));
        }
    }
    by_relation
}

/// Every converged relation has exactly one row, with its class, tenant
/// column and forced row-level security, and every row of a converged class
/// names a converged relation (issue
/// `2026-12-10-the-tenant-isolation-registry-omits-51-tenant-relations-that-ah-migrate-converges.org`).
#[test]
fn registry_lists_every_relation_ah_migrate_converges() {
    let mut log = TestLog::new("registry_lists_every_relation_ah_migrate_converges");
    let (rows, converged) = registry_and_convergence(&mut log);
    let mut problems = Vec::new();
    let by_relation = rows_by_relation(&rows, &mut problems);
    let converged_classes: BTreeSet<char> = CONVERGED_CLASSES.into_iter().collect();

    let mut missing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for relation in &converged {
        let Some(row) = by_relation.get(relation.relation) else {
            missing.entry(relation.source).or_default().push(relation.relation);
            continue;
        };
        let line = row.line;
        let name = relation.relation;
        match (row.cell("Class"), relation.classes.is_empty()) {
            (Some(cell), _) => {
                match parse_classes(cell) {
                    Ok(classes) => {
                        let stated: BTreeSet<char> =
                            classes.intersection(&converged_classes).copied().collect();
                        if stated != relation.classes {
                            problems.push(format!(
                            "{name} (spec line {line}): class `{cell}`, but ah-migrate converges \
                             it as class {} ({})",
                            relation.classes.iter().map(char::to_string).collect::<Vec<_>>().join(" + "),
                            relation.source
                        ));
                        }
                    }
                    Err(error) => problems.push(format!("{name} (spec line {line}): {error}")),
                }
            }
            (None, true) => {}
            (None, false) => problems.push(format!(
                "{name} (spec line {line}): its table has no Class column"
            )),
        }
        let forced = row.cell("Forced RLS").map(|cell| cell.replace('*', ""));
        match relation.posture {
            Posture::Forced(column) => {
                if forced.as_deref() != Some("yes") {
                    problems.push(format!(
                        "{name} (spec line {line}): forced RLS `{}`, but ah-migrate forces it",
                        forced.unwrap_or_default()
                    ));
                }
                // Exactly the floor's column, backticked; a remark such as
                // `(nullable)` may follow it, a second column may not.
                let scope = row.cell("Tenant column").or_else(|| row.cell("Scope column"));
                let keyed = format!("`{column}`");
                if scope.map(|cell| split_remark(cell).0) != Some(keyed.as_str()) {
                    problems.push(format!(
                        "{name} (spec line {line}): tenant column `{}`, but its floor keys on \
                         `{column}`",
                        scope.unwrap_or_default()
                    ));
                }
            }
            Posture::Unforced => {
                if forced.as_deref() != Some("no") {
                    problems.push(format!(
                        "{name} (spec line {line}): forced RLS `{}`, but it has no row-level \
                         security",
                        forced.unwrap_or_default()
                    ));
                }
            }
            Posture::Slice(_) => {}
        }
    }
    let converged_names: BTreeSet<&str> =
        converged.iter().map(|relation| relation.relation).collect();
    for row in &rows {
        let is_converged = converged_names.contains(row.relation.as_str());
        let classes = match row.cell("Class").map(parse_classes) {
            Some(Ok(classes)) => classes,
            // A converged relation's class is checked above.
            Some(Err(error)) if !is_converged => {
                problems.push(format!(
                    "{} (spec line {}): {error}",
                    row.relation, row.line
                ));
                continue;
            }
            Some(Err(_)) => continue,
            // A table without a Class column lists relations this crate
            // converges without a class (the ones without a tenant column).
            None => {
                if !is_converged {
                    problems.push(format!(
                        "{} (spec line {}): its table has no Class column, as only the                          relations ah-migrate converges without a class have, but no                          ah-migrate constant names it",
                        row.relation, row.line
                    ));
                }
                continue;
            }
        };
        let claimed: Vec<char> =
            classes.into_iter().filter(|class| CONVERGED_CLASSES.contains(class)).collect();
        if !claimed.is_empty() && !is_converged {
            problems.push(format!(
                "{} (spec line {}): listed as class {}, which ah-migrate converges, but no \
                 ah-migrate constant names it",
                row.relation,
                row.line,
                claimed.iter().map(char::to_string).collect::<Vec<_>>().join(" + ")
            ));
        }
    }
    let missing_count: usize = missing.values().map(Vec::len).sum();
    for (source, relations) in &missing {
        problems.push(format!(
            "no registry row for {} relation(s) of {source}: {}",
            relations.len(),
            relations.join(", ")
        ));
    }
    for problem in &problems {
        log.record(problem);
    }
    assert!(
        problems.is_empty(),
        "the tenant isolation registry ({SPEC_PATH} § Registry) disagrees with what ah-migrate \
         converges ({missing_count} converged relation(s) without a row):\n{}",
        problems.join("\n")
    );
    log.pass();
}

/// On every row of a converged relation, each principal's privileges are
/// exactly what the convergence grants (issue
/// `2026-12-10-the-tenant-isolation-registry-understates-the-request-roles-privileges-on-workspaces-and-fs-snapshots.org`).
#[test]
fn registry_privileges_match_ah_migrate_grants() {
    let mut log = TestLog::new("registry_privileges_match_ah_migrate_grants");
    let (rows, converged) = registry_and_convergence(&mut log);
    let mut problems = Vec::new();
    let by_relation = rows_by_relation(&rows, &mut problems);
    let mut compared = 0usize;
    for relation in &converged {
        // A relation without a row is the listing test's finding.
        let Some(row) = by_relation.get(relation.relation) else {
            continue;
        };
        let cells = row.principal_cells();
        for principal in relation.checked() {
            let granted = relation.grant(*principal);
            let role = principal.role();
            let name = relation.relation;
            let line = row.line;
            match row.stated(*principal) {
                Some(Ok(stated)) => {
                    compared += 1;
                    if !stated.states(&granted) {
                        problems.push(format!(
                            "{name} (spec line {line}): {role} is `{}`, but ah-migrate grants {} \
                             ({})",
                            cells.get(principal).copied().unwrap_or_default(),
                            granted.render(),
                            relation.source
                        ));
                    }
                }
                Some(Err(error)) => {
                    problems.push(format!("{name} (spec line {line}): {role}: {error}"));
                }
                None if granted.is_empty() => {}
                None => problems.push(format!(
                    "{name} (spec line {line}): its table has no {role} column, but ah-migrate \
                     grants {} ({})",
                    granted.render(),
                    relation.source
                )),
            }
        }
    }
    // The grants lib.rs writes inline rather than from a constant, held to
    // the model the cells were compared with.
    problems.extend(inline_grant_problems(CONVERGENCE_SOURCE));
    log.record(&format!("{compared} principal cells compared"));
    for problem in &problems {
        log.record(problem);
    }
    assert!(
        problems.is_empty(),
        "the tenant isolation registry ({SPEC_PATH} § Registry) states privileges ah-migrate \
         does not grant:\n{}",
        problems.join("\n")
    );
    log.pass();
}

/// The registry cell notation is read exactly: every form the legend and
/// the rows use, and a refusal of anything else, so a typo cannot pass as a
/// privilege the convergence does not grant.
#[test]
fn registry_cell_notation_parses_every_form_and_refuses_others() {
    use Privilege::{Delete, Insert, Select, Update};
    let mut log = TestLog::new("registry_cell_notation_parses_every_form_and_refuses_others");
    let named =
        |names: &[&str]| Columns::Named(names.iter().map(|name| (*name).to_string()).collect());
    let letters = |privileges: &[Privilege]| privileges.iter().copied().collect::<BTreeSet<_>>();

    assert_eq!(parse_cell("—"), Ok(Grant::default()));
    assert_eq!(
        parse_cell("S/I/U/D").map(|grant| grant.table),
        Ok(letters(&[Select, Insert, Update, Delete]))
    );
    let branches = parse_cell("S/I + U(`last_seen`)").expect("a named column grant");
    assert_eq!(branches.table, letters(&[Select, Insert]));
    assert_eq!(branches.columns.get(&Update), Some(&named(&["last_seen"])));
    assert_eq!(branches.remark, None);
    let commands = parse_cell("S/D + U(8 columns)").expect("a counted column grant");
    assert_eq!(commands.columns.get(&Update), Some(&Columns::Count(8)));
    let gated = parse_cell("S (gated)").expect("a remark");
    assert_eq!(gated.table, letters(&[Select]));
    assert_eq!(gated.remark.as_deref(), Some("gated"));
    assert!(gated.states(&Grant::gated_select()));
    assert!(!parse_cell("S").expect("plain").states(&Grant::gated_select()));
    let scan = parse_cell("S(6 columns) (two policies)").expect("a column SELECT and a remark");
    assert!(scan.table.is_empty());
    assert_eq!(scan.columns.get(&Select), Some(&Columns::Count(6)));
    assert_eq!(scan.remark.as_deref(), Some("two policies"));
    assert_eq!(
        parse_cell("S (enrolled, with a revision)").map(|grant| grant.remark),
        Ok(Some("enrolled, with a revision".to_string()))
    );
    let vault = parse_cell("S/I + U(`version`, `ciphertext`, `updated_at`)").expect("a list");
    assert_eq!(
        vault.columns.get(&Update),
        Some(&named(&["ciphertext", "updated_at", "version"]))
    );

    // A cell states a converged grant only exactly: the table privileges,
    // each column grant by name or by its exact count.
    let converged = Grant::of_table("SELECT, INSERT, DELETE")
        .and_then(|grant| grant.with_column_grant("UPDATE (team_id, enrollment_state)"))
        .expect("a converged grant");
    assert!(parse_cell("S/I/D + U(2 columns)").expect("count").states(&converged));
    assert!(
        parse_cell("S/I/D + U(`team_id`, `enrollment_state`)")
            .expect("names")
            .states(&converged)
    );
    assert!(!parse_cell("S/I/D + U(3 columns)").expect("count").states(&converged));
    assert!(!parse_cell("S/I/D + U(`team_id`)").expect("names").states(&converged));
    assert!(!parse_cell("S/I + U(2 columns)").expect("count").states(&converged));
    assert!(!parse_cell("S/I/D").expect("letters").states(&converged));
    assert_eq!(
        converged.render(),
        "S/I/D + U(2 columns: enrollment_state, team_id)"
    );

    for refused in [
        "S/X",
        "S/S",
        "SELECT",
        "U(team_id)",
        "U(0 columns)",
        "U(1 columns)",
        "U(2 column)",
        "S/I + U(`a`) + U(`b`)",
        "S/I + I",
        "S + U(`a`",
        "",
    ] {
        assert!(parse_cell(refused).is_err(), "`{refused}` must be refused");
    }
    assert!(
        Grant::of_table("SELECT, TRUNCATE").is_err(),
        "TRUNCATE has no letter"
    );
    assert!(
        Grant::of_table("SELECT, SELECT").is_err(),
        "a repeat is refused"
    );
    assert!(Grant::default().with_column_grant("UPDATE team_id").is_err());
    assert_eq!(parse_classes("P + L"), Ok(BTreeSet::from(['P', 'L'])));
    assert!(parse_classes("R + X").is_err());
    assert_eq!(
        first_identifier("`owner_org_id` (nullable)"),
        Some("owner_org_id")
    );

    // The section walk: only the tables under the registry heading, every
    // row of a table whose first column names a relation, and an error for
    // a row that does not.
    let spec = "## Before\n\n| Table | Class |\n| - | - |\n| `before` | R |\n\n\
                ## Registry\n\n| Table | Class |\n| - | - |\n| `a` | R |\n\n\
                ### Sub\n\n| Relation | `ah_request` |\n| --- | :-: |\n| `b` | S/I |\n\n\
                | Resolver | Returns |\n| - | - |\n| `not_a_relation()` | x |\n\n\
                ## After\n\n| Table | Class |\n| - | - |\n| `after` | U |\n";
    let rows = registry_rows(spec).expect("a well-formed registry");
    assert_eq!(
        rows.iter().map(|row| row.relation.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(rows[1].cell("ah_request"), Some("S/I"));
    assert!(registry_rows("## Registry\n\n| Table | Class |\n| - | - |\n| a | R |\n").is_err());
    assert!(registry_rows("## Registry\n\n| Table | Class |\n| - | - |\n| `a` |\n").is_err());
    assert!(registry_rows("## Elsewhere\n").is_err());
    // A blank line inside a table, a separator of another width, a table
    // line without its closing pipe: each is an error, never rows dropped.
    for malformed in [
        "## Registry\n\n| Table | Class |\n| - | - |\n| `a` | R |\n\n| `b` | R |\n",
        "## Registry\n\n| Table | Class |\n| - | - | - |\n| `a` | R |\n",
        "## Registry\n\n| Table | Class\n| - | - |\n| `a` | R |\n",
        "## Registry\n\n| Table | Class |\n| `a` | R |\n",
    ] {
        assert!(
            registry_rows(malformed).is_err(),
            "{malformed:?} must be refused"
        );
    }

    // The maintenance gate's remark belongs to the maintenance read alone.
    assert!(
        !parse_cell("S/I (gated)")
            .expect("a remark")
            .states(&Grant::of_table("SELECT, INSERT").expect("a grant"))
    );
    assert!(
        parse_cell("S/I (one policy)")
            .expect("a remark")
            .states(&Grant::of_table("SELECT, INSERT").expect("a grant"))
    );
    assert!(!parse_cell("S (ungated)").expect("a remark").states(&Grant::gated_select()));

    // The inline grants of the source: read across string continuations,
    // the maintenance read only in its exact form, the column grants parsed
    // with their keywords.
    assert_eq!(join_string_continuations("\"a \\\n      b\""), "\"a b\"");
    let source = r#"
        sqlx::raw_sql(&format!(
            "GRANT {privileges} ON TABLE {table} TO {request}; \
             GRANT SELECT ON TABLE {table} \
               TO {maintenance}"
        ));
        sqlx::query(&format!(
            "CREATE POLICY ah_maintenance_read ON {table} FOR SELECT TO {maintenance} \
             USING (true)"
        ));
        sqlx::query(&format!(
            "GRANT SELECT ({run_columns}) ON TABLE {workflow_runs} \
               TO {delivery_worker}"
        ));
    "#;
    assert_eq!(maintenance_grant_problems(source), Vec::<String>::new());
    assert_eq!(
        inline_column_grants(source),
        Ok(BTreeSet::from([(
            "SELECT".to_string(),
            "run_columns".to_string(),
            "workflow_runs".to_string(),
            "delivery_worker".to_string(),
        )]))
    );
    for widened in [
        r#""GRANT SELECT, UPDATE ON TABLE {table} TO {maintenance}""#,
        r#""GRANT ALL ON TABLE {table} TO {maintenance}""#,
        r#""GRANT SELECT ON TABLE {table} TO {worker}, {maintenance}""#,
        r#""GRANT SELECT ON TABLE \"t\" TO {maintenance}""#,
        r#""GRANT SELECT ({columns}) ON TABLE {table} TO {maintenance}""#,
    ] {
        assert!(
            !maintenance_grant_problems(widened).is_empty(),
            "`{widened}` must be reported"
        );
    }
    assert!(
        !maintenance_grant_problems(r#""GRANT SELECT ON TABLE {table} TO {request}""#).is_empty(),
        "a source without the maintenance read is reported"
    );
    assert!(inline_column_grants(r#""GRANT UPDATE ({columns}) ON {table} TO {gateway}""#).is_err());
    assert!(
        !inline_grant_problems(source).is_empty(),
        "five listed column grants are missing"
    );
    assert_eq!(inline_column_privilege("run_columns"), Ok(Select));
    assert_eq!(inline_column_privilege("burn_columns"), Ok(Update));
    assert!(inline_column_privilege("no_such_columns").is_err());
    log.record("every notation form parsed and every malformed one refused");
    log.pass();
}
