// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared Fleet Balance fixtures (`fixtures/fleet-balance/`) checked
//! against the three things that define them: the JSON Schema
//! (`specs/Schemas/fleet-balance-snapshot.v1.schema.json`), the Rust contract
//! type ([`ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot`]) and the
//! arithmetic of `specs/Fleet-Balance/Balance-Model.md` (sections "Binding
//! resource and state", "Deficits", "Perishable surplus" and "Snapshot
//! additions").
//!
//! The fixtures are the scripted snapshots the tray popup, the WebUI and the
//! REST endpoint skeleton are tested against, so a fixture that is
//! schema-valid but arithmetically impossible (a throughput that is not the
//! minimum supply, a deficit that does not follow from the supplies) would
//! teach every consumer the wrong thing. The arithmetic checker returns its
//! findings instead of asserting, so [`arithmetic_check_rejects_a_wrong_deficit`]
//! and its neighbours can prove it bites on mutated in-memory fixtures.
//!
//! No test doubles: the fixtures, the schema and the contract type are the
//! real artefacts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

/// `fleet.balance.tolerance` default (Balance-Model.md, Binding resource and
/// state).
const TOLERANCE: f64 = 0.25;

/// `fleet.balance.unknown-limit` default (30%).
const UNKNOWN_LIMIT: f64 = 0.30;

/// Absolute slack for comparing sums and differences of decimal supplies.
const EPSILON: f64 = 1e-6;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixtures_dir() -> PathBuf {
    repo_root().join("fixtures/fleet-balance")
}

fn schema_path() -> PathBuf {
    repo_root().join("specs/Schemas/fleet-balance-snapshot.v1.schema.json")
}

/// One test log per test; its path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-fleet-balance-fixtures-{name}-{}.log",
            std::process::id()
        ));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr(), "test log: {}", self.path.display());
        }
    }
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// Every `*.json` under `snapshots/`, sorted, so a fixture added later is
/// checked without editing this file.
fn snapshot_files() -> Vec<PathBuf> {
    let dir = fixtures_dir().join("snapshots");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("list {}: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no snapshot fixtures in {}",
        dir.display()
    );
    files
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[test]
fn every_fixture_snapshot_validates_against_the_schema() {
    let mut log = TestLog::new("schema");
    let schema = read_json(&schema_path());
    // Formats are asserted too (`date-time`): the schema's Z-suffix pattern
    // alone would accept `garbageZ`.
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("compile the snapshot schema");
    let mut failures = Vec::new();
    for path in snapshot_files() {
        let instance = read_json(&path);
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|e| format!("{} at {}", e, e.instance_path))
            .collect();
        log.record(format!("{}: {} error(s)", file_name(&path), errors.len()));
        for error in &errors {
            failures.push(format!("{}: {error}", file_name(&path)));
        }
    }
    assert!(
        failures.is_empty(),
        "schema violations:\n{}",
        failures.join("\n")
    );
}

/// Every number as an `f64`, so `14` and `14.0` compare equal: the contract
/// type holds supplies as `f64` and serializes `14` back as `14.0`, which is
/// the same JSON number. Nothing else is normalized, so a dropped `null`, a
/// missing field or an added one still differs.
fn normalize_numbers(value: &Value) -> Value {
    match value {
        Value::Number(n) => {
            let f = n.as_f64().expect("finite JSON number");
            Value::from(f)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_numbers).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), normalize_numbers(v))).collect())
        }
        other => other.clone(),
    }
}

#[test]
fn every_fixture_round_trips_through_the_contract_type() {
    let mut log = TestLog::new("round-trip");
    for path in snapshot_files() {
        let original = read_json(&path);
        let snapshot: FleetBalanceSnapshot = serde_json::from_value(original.clone())
            .unwrap_or_else(|e| panic!("{}: deserialize: {e}", file_name(&path)));
        let reserialized = serde_json::to_value(&snapshot).expect("serialize the snapshot");
        log.record(format!("{}: round-tripped", file_name(&path)));
        assert_eq!(
            normalize_numbers(&reserialized),
            normalize_numbers(&original),
            "{} changed in a round trip through FleetBalanceSnapshot",
            file_name(&path)
        );
    }
}

/// The simulated fleet's balance snapshots, the other fixture set
/// (`specs/Fleet-Balance/fixtures/<scenario>/fleet-balance.tNN.json`,
/// generated by the WebUI's exporter): sorted, and at least one.
fn simulated_snapshot_files() -> Vec<PathBuf> {
    let root = repo_root().join("specs/Fleet-Balance/fixtures");
    let mut files = Vec::new();
    for scenario in fs::read_dir(&root).unwrap_or_else(|e| panic!("list {}: {e}", root.display())) {
        let dir = scenario.expect("directory entry").path();
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("list {}: {e}", dir.display())) {
            let path = entry.expect("directory entry").path();
            let name = file_name(&path);
            if name.starts_with("fleet-balance.t") && name.ends_with(".json") {
                files.push(path);
            }
        }
    }
    files.sort();
    assert!(
        !files.is_empty(),
        "no simulated balance snapshots under {}",
        root.display()
    );
    files
}

/// [`normalize_numbers`], and every RFC 3339 timestamp in its canonical
/// form, so the exporter's `11:00:00.000Z` and chrono's `11:00:00Z` compare
/// equal; any other string is kept as it is.
fn normalize_numbers_and_times(value: &Value) -> Value {
    match value {
        Value::String(text) => match DateTime::parse_from_rfc3339(text) {
            Ok(time) => Value::from(time.with_timezone(&Utc).to_rfc3339()),
            Err(_) => value.clone(),
        },
        Value::Array(items) => {
            Value::Array(items.iter().map(normalize_numbers_and_times).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter().map(|(k, v)| (k.clone(), normalize_numbers_and_times(v))).collect(),
        ),
        other => normalize_numbers(other),
    }
}

/// The WebUI and the tray read both fixture sets through one contract, so the
/// simulated snapshots must satisfy the schema and the Rust type as well. Their
/// arithmetic is the simulation's and is not checked here: the simulation
/// rounds to three decimals and samples a changing fleet.
#[test]
fn every_simulated_snapshot_validates_and_round_trips() {
    let mut log = TestLog::new("simulated");
    let schema = read_json(&schema_path());
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("compile the snapshot schema");
    let mut failures = Vec::new();
    for path in simulated_snapshot_files() {
        let shown = path
            .strip_prefix(repo_root())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| file_name(&path));
        let original = read_json(&path);
        for error in validator.iter_errors(&original) {
            failures.push(format!("{shown}: {error} at {}", error.instance_path));
        }
        match serde_json::from_value::<FleetBalanceSnapshot>(original.clone()) {
            Ok(snapshot) => {
                let back = serde_json::to_value(&snapshot).expect("serialize the snapshot");
                if normalize_numbers_and_times(&back) != normalize_numbers_and_times(&original) {
                    failures.push(format!("{shown}: changed in a round trip"));
                }
            }
            Err(e) => failures.push(format!("{shown}: deserialize: {e}")),
        }
        log.record(format!("{shown}: checked"));
    }
    assert!(
        failures.is_empty(),
        "simulated snapshots:\n{}",
        failures.join("\n")
    );
}

// =============================================================================
// The Balance-Model arithmetic
// =============================================================================

fn num(value: &Value, field: &str) -> Option<f64> {
    value.get(field).and_then(Value::as_f64)
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPSILON
}

/// The pool's supplies by resource name, the operator only when present
/// (it is optional until Operator-Capacity.md is approved) and the backlog
/// only when known: a `null` backlog (no source of ready work, decided
/// 2026-11-27) takes no part in the minimum, as an absent operator does.
fn supplies(pool: &Value) -> Result<BTreeMap<&'static str, f64>, String> {
    let mut out = BTreeMap::new();
    for resource in ["compute", "inference"] {
        let supply = num(pool, resource).ok_or_else(|| format!("no numeric {resource}"))?;
        out.insert(resource, supply);
    }
    match pool.get("backlog") {
        Some(Value::Null) => {}
        _ => {
            let backlog = num(pool, "backlog").ok_or("no numeric or null backlog")?;
            out.insert("backlog", backlog);
        }
    }
    if let Some(operator) = num(pool, "operator") {
        out.insert("operator", operator);
    }
    Ok(out)
}

/// The state the supplies imply under Balance-Model.md's table: `balanced`
/// when every supply is within the tolerance of `T`, otherwise the resources
/// within it bind, alphabetically joined by `+`. `BTreeMap` iteration is
/// already alphabetical.
fn state_from_supplies(supplies: &BTreeMap<&'static str, f64>) -> String {
    let throughput = supplies.values().copied().fold(f64::INFINITY, f64::min);
    let limit = throughput * (1.0 + TOLERANCE);
    let binding: Vec<&str> = supplies
        .iter()
        .filter(|(_, s)| **s <= limit + EPSILON)
        .map(|(r, _)| *r)
        .collect();
    if binding.len() == supplies.len() {
        "balanced".to_string()
    } else {
        binding.join("+")
    }
}

fn check_pool(pool: &Value, snapshot: &Value, errors: &mut Vec<String>) {
    let name = pool.get("pool").and_then(Value::as_str).unwrap_or("?").to_string();
    let mut fail = |msg: String| errors.push(format!("pool {name}: {msg}"));
    let supplies = match supplies(pool) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let min_supply = supplies.values().copied().fold(f64::INFINITY, f64::min);
    let Some(throughput) = num(pool, "throughput") else {
        return fail("no numeric throughput".into());
    };
    if !approx_eq(throughput, min_supply) {
        fail(format!(
            "throughput {throughput} is not the minimum supply {min_supply}"
        ));
    }
    let Some(state) = pool.get("state").and_then(Value::as_str) else {
        return fail("no state".into());
    };
    let deficit = pool.get("deficit_sessions");
    match state {
        "unknown" => {
            if deficit != Some(&Value::Null) {
                fail(format!("state unknown but deficit_sessions is {deficit:?}"));
            }
            if let Err(e) = unknown_reason_holds(pool, snapshot) {
                fail(e);
            }
        }
        _ => {
            // The fixtures are steady state: the reported state has held for
            // fleet.balance.window and the supplies have not moved since, so
            // the hysteresis allowance of "Snapshot additions" (the supplies
            // may disagree with a state not yet reported) does not apply.
            let implied = state_from_supplies(&supplies);
            if implied != state {
                fail(format!("state {state} but the supplies imply {implied}"));
            }
            if state == "balanced" {
                if deficit != Some(&Value::Null) {
                    fail(format!(
                        "state balanced but deficit_sessions is {deficit:?}"
                    ));
                }
                return;
            }
            let binding: BTreeSet<&str> = state.split('+').collect();
            let next = supplies
                .iter()
                .filter(|(r, _)| !binding.contains(*r))
                .map(|(_, s)| *s)
                .fold(f64::INFINITY, f64::min);
            let expected = (next - throughput).max(0.0);
            match deficit.and_then(Value::as_f64) {
                Some(d) if approx_eq(d, expected) => {}
                other => fail(format!(
                    "deficit_sessions {other:?}, expected {expected} (next resource {next} \
                     minus throughput {throughput})"
                )),
            }
        }
    }
}

/// Balance-Model.md: `unknown` when more than the unknown limit of the
/// executors or accounts are unknown, or the operator verdict is unknown, or
/// the backlog is unknown (decided 2026-11-27).
fn unknown_reason_holds(pool: &Value, snapshot: &Value) -> Result<(), String> {
    let unknown = &pool["unknown"];
    let ratio = |count: Option<f64>, of: f64| match count {
        Some(c) if of > 0.0 => c / of,
        _ => 0.0,
    };
    let in_rotation = snapshot["fleet"]["accounts"]["in_rotation"].as_f64().unwrap_or(0.0);
    let machines = &snapshot["fleet"]["machines"];
    let executors: f64 = ["room", "ok", "full", "unknown", "offline"]
        .iter()
        .filter_map(|k| machines[*k].as_f64())
        .sum();
    let accounts_ratio = ratio(unknown["accounts"].as_f64(), in_rotation);
    let executors_ratio = ratio(unknown["executors"].as_f64(), executors);
    let operator_unknown = snapshot["operator"]["verdict"].as_str() == Some("unknown")
        || unknown["operator"].as_u64() == Some(1);
    let backlog_unknown = unknown["backlog"].as_u64() == Some(1);
    if accounts_ratio > UNKNOWN_LIMIT
        || executors_ratio > UNKNOWN_LIMIT
        || operator_unknown
        || backlog_unknown
    {
        Ok(())
    } else {
        Err(format!(
            "state unknown without a reason: accounts {accounts_ratio:.2}, executors \
             {executors_ratio:.2}, operator verdict not unknown, backlog known"
        ))
    }
}

fn check_total(snapshot: &Value, errors: &mut Vec<String>) {
    let pools = snapshot["pools"].as_array().cloned().unwrap_or_default();
    let total = &snapshot["total"];
    for field in ["compute", "inference", "backlog", "throughput"] {
        // An unknown backlog is null in every pool and the total
        // (check_backlog_unknown), so there is no sum to compare.
        if field == "backlog" && total[field].is_null() {
            continue;
        }
        let sum: f64 = pools.iter().filter_map(|p| num(p, field)).sum();
        match num(total, field) {
            Some(t) if approx_eq(t, sum) => {}
            other => errors.push(format!(
                "total.{field} {other:?} is not the pools' sum {sum}"
            )),
        }
    }
    let operators: Vec<f64> = pools.iter().filter_map(|p| num(p, "operator")).collect();
    match (num(total, "operator"), operators.is_empty()) {
        (None, true) => {}
        (Some(t), false) if approx_eq(t, operators.iter().sum()) => {}
        (other, _) => errors.push(format!(
            "total.operator {other:?} does not match the pools' operator supplies {operators:?}"
        )),
    }
    let mut kinds_total = 0;
    for kind in ["specs", "plans", "initiatives", "inbox", "issues"] {
        let sum: u64 = pools.iter().filter_map(|p| p["waiting_on_operator"][kind].as_u64()).sum();
        let reported = total["waiting_on_operator"][kind].as_u64();
        kinds_total += reported.unwrap_or(0);
        if reported != Some(sum) {
            errors.push(format!(
                "total.waiting_on_operator.{kind} {reported:?} is not the pools' sum {sum}"
            ));
        }
    }
    // The schema: fleet.work.waiting_on_operator is the sum of the total's kinds.
    let work = snapshot["fleet"]["work"]["waiting_on_operator"].as_u64();
    if work != Some(kinds_total) {
        errors.push(format!(
            "fleet.work.waiting_on_operator {work:?} is not total.waiting_on_operator's sum \
             {kinds_total}"
        ));
    }
}

/// Quota entries first, largest `session_hours` first; then compute entries,
/// largest `idle_hours` first (Balance-Model.md, Snapshot additions). Each
/// compute entry's projection follows [`check_projected_idle_hours`].
fn check_perishable(snapshot: &Value, errors: &mut Vec<String>) {
    let entries = snapshot["perishable"].as_array().cloned().unwrap_or_default();
    let at = time_field(snapshot, "at");
    let mut seen_compute = false;
    let mut last_quota = f64::INFINITY;
    let mut last_idle = f64::INFINITY;
    for (i, entry) in entries.iter().enumerate() {
        match entry["kind"].as_str() {
            Some("quota_resetting_unused") => {
                let hours = num(entry, "session_hours").unwrap_or(f64::NAN);
                if seen_compute {
                    errors.push(format!(
                        "perishable[{i}]: a quota entry after a compute entry"
                    ));
                }
                if hours.is_nan() || hours > last_quota {
                    errors.push(format!(
                        "perishable[{i}]: session_hours {hours} after {last_quota}"
                    ));
                }
                last_quota = hours;
            }
            Some("rented_compute_idling") => {
                let hours = num(entry, "idle_hours").unwrap_or(f64::NAN);
                seen_compute = true;
                if hours.is_nan() || hours > last_idle {
                    errors.push(format!(
                        "perishable[{i}]: idle_hours {hours} after {last_idle}"
                    ));
                }
                last_idle = hours;
                check_projected_idle_hours(i, entry, hours, at, errors);
            }
            other => errors.push(format!("perishable[{i}]: unknown kind {other:?}")),
        }
    }
}

/// A field read as an RFC 3339 time, `None` when absent, `null` or not a
/// time.
fn time_field(value: &Value, field: &str) -> Option<DateTime<Utc>> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&Utc))
}

/// A rented compute entry's `projected_idle_hours` (decided by the operator
/// 2026-11-27, Balance-Model.md, Perishable surplus): `null` exactly when
/// `auto_stop_at` is, and otherwise the elapsed `idle_hours` plus the hours
/// from the snapshot's `at` to the auto-stop (none when it has passed), to
/// the two decimals the fixtures round to. It is never below `idle_hours`.
fn check_projected_idle_hours(
    i: usize,
    entry: &Value,
    idle_hours: f64,
    at: Option<DateTime<Utc>>,
    errors: &mut Vec<String>,
) {
    let projected = &entry["projected_idle_hours"];
    let stop = &entry["auto_stop_at"];
    match (projected.as_f64(), stop.is_null()) {
        (None, true) if projected.is_null() => {}
        (Some(_), true) => errors.push(format!(
            "perishable[{i}]: projected_idle_hours {projected} without an auto_stop_at"
        )),
        (None, _) => errors.push(format!(
            "perishable[{i}]: projected_idle_hours {projected} is not a number while \
             auto_stop_at is {stop}"
        )),
        (Some(projected), false) => {
            if projected < idle_hours - EPSILON {
                errors.push(format!(
                    "perishable[{i}]: projected_idle_hours {projected} is below idle_hours \
                     {idle_hours}"
                ));
            }
            let (Some(at), Some(stop)) = (at, time_field(entry, "auto_stop_at")) else {
                errors.push(format!(
                    "perishable[{i}]: no at or auto_stop_at to project to"
                ));
                return;
            };
            let ahead = ((stop - at).num_milliseconds() as f64 / 3_600_000.0).max(0.0);
            let expected = idle_hours + ahead;
            if (projected - expected).abs() > ROUNDING {
                errors.push(format!(
                    "perishable[{i}]: projected_idle_hours {projected} is not idle_hours \
                     {idle_hours} + {ahead:.2} hours to the auto-stop"
                ));
            }
        }
    }
}

const MACHINE_STATUSES: [&str; 5] = ["room", "ok", "full", "unknown", "offline"];

fn check_fleet(snapshot: &Value, errors: &mut Vec<String>) {
    let machines = &snapshot["fleet"]["machines"];
    let counts: BTreeMap<&str, u64> = MACHINE_STATUSES
        .iter()
        .map(|s| (*s, machines[*s].as_u64().unwrap_or(0)))
        .collect();
    let all: u64 = counts.values().sum();
    match (&machines["executors"], all <= 6) {
        (Value::Array(list), true) => {
            let mut listed: BTreeMap<&str, u64> =
                MACHINE_STATUSES.iter().map(|s| (*s, 0)).collect();
            for executor in list {
                match executor["status"].as_str().and_then(|s| listed.get_mut(s)) {
                    Some(n) => *n += 1,
                    None => errors.push(format!("fleet.machines.executors: bad {executor}")),
                }
            }
            if listed != counts {
                errors.push(format!(
                    "fleet.machines.executors count {listed:?}, the counts say {counts:?}"
                ));
            }
        }
        (Value::Null, false) => {}
        (other, _) => errors.push(format!(
            "fleet.machines.executors is {other} with {all} executors (a list iff six or fewer)"
        )),
    }

    let accounts = &snapshot["fleet"]["accounts"];
    let in_rotation = accounts["in_rotation"].as_u64().unwrap_or(0);
    let exhausted = accounts["exhausted"].as_u64().unwrap_or(0);
    if exhausted > in_rotation {
        errors.push(format!(
            "fleet.accounts: {exhausted} exhausted of {in_rotation} in rotation"
        ));
    }
    // Schema: soonest_reset_at is null "when none is exhausted or no exhausted
    // account reports its reset", so null with exhausted accounts is allowed
    // and only a reset time without an exhausted account is wrong.
    let reset = &accounts["soonest_reset_at"];
    if exhausted == 0 && !reset.is_null() {
        errors.push(format!(
            "fleet.accounts: soonest_reset_at {reset} with none exhausted"
        ));
    }
}

/// Slack for supplies a fixture rounds to two decimals (a pool's share of a
/// fleet-wide supply, `A_H / a`).
const ROUNDING: f64 = 0.011;

/// The identities between the supplies and the inputs the snapshot also
/// reports (Balance-Model.md, Capacity pools, The four supplies, Snapshot
/// additions), which the state rules alone do not tie together:
///
/// - `B = running_work + ready_work`, each work item in one pool, so the
///   total's backlog is `fleet.work.running + fleet.work.ready`;
/// - `C_executor = running_sessions + spare_sessions`, so compute is at least
///   the running work;
/// - `unknown.executors` counts Signal 1's `unknown` executors, offline ones
///   included, and every executor is in the pool `any`; the total counts each
///   once;
/// - `unknown.accounts` is fleet-wide: the same in every pool and the total;
///   `unknown.operator` is 1 exactly when the operator verdict is `unknown`;
/// - inference and operator supply are fleet-wide, each pool's share
///   proportional to its running and ready work (its `B`);
/// - `O = A_H / a` (Operator supply), lowered by the latency cap when the
///   verdict is `overwhelmed` and limited by `max-sessions` when `capped`;
/// - a rented executor idling in `perishable` is an executor of the fleet.
fn check_inputs(snapshot: &Value, errors: &mut Vec<String>) {
    let pools = snapshot["pools"].as_array().cloned().unwrap_or_default();
    let total = &snapshot["total"];
    let machines = &snapshot["fleet"]["machines"];
    let work = &snapshot["fleet"]["work"];

    let running = work["running"].as_f64().unwrap_or(f64::NAN);
    let ready = work["ready"].as_f64().unwrap_or(f64::NAN);
    // With the backlog unknown both sides are null (check_backlog_unknown).
    if !(total["backlog"].is_null() && work["ready"].is_null()) {
        match num(total, "backlog") {
            Some(b) if approx_eq(b, running + ready) => {}
            other => errors.push(format!(
                "total.backlog {other:?} is not fleet.work.running + ready = {}",
                running + ready
            )),
        }
    }
    if !num(total, "compute").is_some_and(|c| c + EPSILON >= running) {
        errors.push(format!(
            "total.compute {:?} is below the {running} running sessions",
            num(total, "compute")
        ));
    }

    let unreachable =
        machines["unknown"].as_u64().unwrap_or(0) + machines["offline"].as_u64().unwrap_or(0);
    for (place, unknown) in pools
        .iter()
        .filter(|p| p["pool"] == "any")
        .map(|p| ("pool any", &p["unknown"]))
        .chain([("total", &total["unknown"])])
    {
        if unknown["executors"].as_u64() != Some(unreachable) {
            errors.push(format!(
                "{place}: unknown.executors {} is not fleet.machines unknown + offline = \
                 {unreachable}",
                unknown["executors"]
            ));
        }
    }
    let accounts: BTreeSet<String> = pools
        .iter()
        .map(|p| p["unknown"]["accounts"].to_string())
        .chain([total["unknown"]["accounts"].to_string()])
        .collect();
    if accounts.len() != 1 {
        errors.push(format!(
            "unknown.accounts differs between the pools and the total: {accounts:?}"
        ));
    }

    let operator = &snapshot["operator"];
    if operator.is_object() {
        let expected = u64::from(operator["verdict"] == "unknown");
        for place in pools.iter().map(|p| &p["unknown"]).chain([&total["unknown"]]) {
            if place["operator"].as_u64() != Some(expected) {
                errors.push(format!(
                    "unknown.operator {} with operator verdict {}",
                    place["operator"], operator["verdict"]
                ));
            }
        }
        let a = num(operator, "attention_per_session_minutes").unwrap_or(f64::NAN);
        let a_h = num(operator, "attention_available_minutes_per_hour").unwrap_or(f64::NAN);
        let fit = a_h / a;
        let capped = operator["capped"] == true;
        match (num(total, "operator"), operator["verdict"].as_str()) {
            (_, Some("unknown")) => {}
            (Some(o), Some("overwhelmed")) if o <= fit + ROUNDING => {}
            (Some(o), _) if capped && o <= fit + ROUNDING => {}
            (Some(o), _) if (o - fit).abs() <= ROUNDING => {}
            (other, verdict) => errors.push(format!(
                "total.operator {other:?} is not A_H / a = {a_h} / {a} = {fit:.2} \
                 (verdict {verdict:?})"
            )),
        }
    }

    let backlog_total = num(total, "backlog").unwrap_or(f64::NAN);
    if pools.len() > 1 && backlog_total > 0.0 {
        for pool in &pools {
            let share = num(pool, "backlog").unwrap_or(f64::NAN) / backlog_total;
            for field in ["inference", "operator"] {
                let (Some(value), Some(fleet)) = (num(pool, field), num(total, field)) else {
                    continue;
                };
                if (value - fleet * share).abs() > ROUNDING {
                    errors.push(format!(
                        "pool {}: {field} {value} is not its share {:.2} of {fleet} \
                         (running and ready work {share:.3})",
                        pool["pool"],
                        fleet * share
                    ));
                }
            }
        }
    }

    let listed: Option<BTreeSet<&str>> = machines["executors"]
        .as_array()
        .map(|list| list.iter().filter_map(|e| e["name"].as_str()).collect());
    let fleet_size: u64 = MACHINE_STATUSES.iter().map(|s| machines[*s].as_u64().unwrap_or(0)).sum();
    let idling: BTreeSet<&str> = snapshot["perishable"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["executor"].as_str())
        .collect();
    if idling.len() as u64 > fleet_size {
        errors.push(format!(
            "perishable names {} executors in a fleet of {fleet_size}",
            idling.len()
        ));
    }
    if let Some(listed) = listed {
        for name in idling.difference(&listed) {
            errors.push(format!(
                "perishable executor {name} is not in fleet.machines.executors"
            ));
        }
    }
}

/// An unknown backlog (Balance-Model.md, Backlog supply `B` and Snapshot
/// additions, `unknown`, decided 2026-11-27): `unknown.backlog` is
/// fleet-wide, the same in every pool and the total (absent reads as 0, the
/// field being optional for older snapshots). When it is 1, every pool's
/// `backlog`, the total's and `fleet.work.ready` are `null` and every pool's
/// state is `unknown`; when it is 0 they are all numbers, never `null`.
fn check_backlog_unknown(snapshot: &Value, errors: &mut Vec<String>) {
    let pools = snapshot["pools"].as_array().cloned().unwrap_or_default();
    let total = &snapshot["total"];
    let flag = |unknown: &Value| match &unknown["backlog"] {
        Value::Null => Some(0),
        value => value.as_u64(),
    };
    let flags: BTreeSet<Option<u64>> = pools
        .iter()
        .map(|p| flag(&p["unknown"]))
        .chain([flag(&total["unknown"])])
        .collect();
    if flags.len() != 1 {
        errors.push(format!(
            "unknown.backlog differs between the pools and the total: {flags:?}"
        ));
        return;
    }
    let unknown = match flags.into_iter().next().flatten() {
        Some(0) => false,
        Some(1) => true,
        other => {
            errors.push(format!("unknown.backlog {other:?} is not 0 or 1"));
            return;
        }
    };
    let ready = &snapshot["fleet"]["work"]["ready"];
    let places = pools
        .iter()
        .map(|p| (format!("pool {}", p["pool"]), &p["backlog"]))
        .chain([("total".to_string(), &total["backlog"])])
        .chain([("fleet.work.ready".to_string(), ready)]);
    for (place, value) in places {
        if value.is_null() != unknown {
            errors.push(format!(
                "{place}: backlog {value} while unknown.backlog is {}",
                u8::from(unknown)
            ));
        }
    }
    if unknown {
        for pool in &pools {
            if pool["state"] != "unknown" {
                errors.push(format!(
                    "pool {}: state {} while the backlog is unknown",
                    pool["pool"], pool["state"]
                ));
            }
        }
    }
}

/// Every Balance-Model.md rule the fixtures must follow; the findings, empty
/// when the snapshot is consistent.
fn arithmetic_findings(snapshot: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let pools = snapshot["pools"].as_array().cloned().unwrap_or_default();
    if !pools.iter().any(|p| p["pool"] == "any") {
        errors.push("no pool any".to_string());
    }
    for pool in &pools {
        check_pool(pool, snapshot, &mut errors);
    }
    check_total(snapshot, &mut errors);
    check_backlog_unknown(snapshot, &mut errors);
    check_perishable(snapshot, &mut errors);
    check_fleet(snapshot, &mut errors);
    check_inputs(snapshot, &mut errors);
    errors
}

#[test]
fn fixture_arithmetic_follows_the_balance_model() {
    let mut log = TestLog::new("arithmetic");
    let mut failures = Vec::new();
    for path in snapshot_files() {
        let findings = arithmetic_findings(&read_json(&path));
        log.record(format!("{}: {findings:?}", file_name(&path)));
        failures.extend(findings.into_iter().map(|f| format!("{}: {f}", file_name(&path))));
    }
    assert!(
        failures.is_empty(),
        "Balance-Model violations:\n{}",
        failures.join("\n")
    );
}

/// A fixture with one field mutated, and the finding the mutation must raise.
fn assert_mutation_is_caught(fixture: &str, mutate: impl FnOnce(&mut Value), expect: &str) {
    let mut snapshot = read_json(&fixtures_dir().join("snapshots").join(fixture));
    assert!(
        arithmetic_findings(&snapshot).is_empty(),
        "{fixture} is consistent before mutating"
    );
    mutate(&mut snapshot);
    let findings = arithmetic_findings(&snapshot);
    assert!(
        findings.iter().any(|f| f.contains(expect)),
        "expected a finding containing {expect:?}, got {findings:?}"
    );
}

#[test]
fn arithmetic_check_rejects_a_wrong_deficit() {
    // compute+inference bind at 5; the next resource is the backlog's 12.
    assert_mutation_is_caught(
        "two-binding.json",
        |s| s["pools"][0]["deficit_sessions"] = Value::from(6),
        "deficit_sessions",
    );
}

#[test]
fn arithmetic_check_rejects_a_wrong_throughput_and_state() {
    assert_mutation_is_caught(
        "compute-binding.json",
        |s| s["pools"][0]["throughput"] = Value::from(5),
        "is not the minimum supply",
    );
    assert_mutation_is_caught(
        "two-binding.json",
        |s| s["pools"][0]["state"] = Value::from("compute"),
        "the supplies imply compute+inference",
    );
    assert_mutation_is_caught(
        "balanced.json",
        |s| s["pools"][0]["deficit_sessions"] = Value::from(0),
        "state balanced but deficit_sessions",
    );
}

#[test]
fn arithmetic_check_rejects_wrong_totals_ordering_and_fleet_counts() {
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| s["total"]["throughput"] = Value::from(6),
        "total.throughput",
    );
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| s["perishable"].as_array_mut().expect("perishable list").swap(0, 1),
        "session_hours",
    );
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| s["perishable"].as_array_mut().expect("perishable list").swap(1, 2),
        "a quota entry after a compute entry",
    );
    // projected_idle_hours (operator, 2026-11-27): idle_hours plus the hours
    // to the auto-stop, null exactly without one. managed-tee-1 is idle 0.75
    // hours at 10:15 with its auto-stop at 12:00.
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| s["perishable"][2]["projected_idle_hours"] = Value::from(0.75),
        "is not idle_hours 0.75 + 1.75 hours to the auto-stop",
    );
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| {
            s["perishable"][2]["idle_hours"] = Value::from(3.0);
            s["perishable"][2]["projected_idle_hours"] = Value::from(2.5);
        },
        "is below idle_hours",
    );
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| s["perishable"][2]["projected_idle_hours"] = Value::Null,
        "is not a number while auto_stop_at",
    );
    assert_mutation_is_caught(
        "perishable-surplus.json",
        |s| s["perishable"][3]["projected_idle_hours"] = Value::from(0.5),
        "without an auto_stop_at",
    );
    assert_mutation_is_caught(
        "two-binding.json",
        |s| s["fleet"]["machines"]["room"] = Value::from(4),
        "fleet.machines.executors",
    );
    assert_mutation_is_caught(
        "balanced.json",
        |s| s["fleet"]["accounts"]["soonest_reset_at"] = Value::from("2026-11-09T14:10:00Z"),
        "with none exhausted",
    );
    assert_mutation_is_caught(
        "unknown.json",
        |s| s["pools"][0]["unknown"]["accounts"] = Value::from(1),
        "state unknown without a reason",
    );
}

// =============================================================================
// The scenario index
// =============================================================================

#[test]
fn arithmetic_check_rejects_inputs_that_contradict_the_supplies() {
    // B is running + ready work.
    assert_mutation_is_caught(
        "balanced.json",
        |s| s["fleet"]["work"]["ready"] = Value::from(7),
        "is not fleet.work.running + ready",
    );
    // A full fleet still contributes its running sessions to compute.
    assert_mutation_is_caught(
        "compute-binding.json",
        |s| s["fleet"]["work"]["running"] = Value::from(22),
        "running sessions",
    );
    // An offline executor is an unknown executor.
    assert_mutation_is_caught(
        "two-binding.json",
        |s| s["total"]["unknown"]["executors"] = Value::from(0),
        "fleet.machines unknown + offline",
    );
    // unknown.accounts is fleet-wide.
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| s["pools"][1]["unknown"]["accounts"] = Value::from(0),
        "differs between the pools and the total",
    );
    // O = A_H / a.
    assert_mutation_is_caught(
        "three-binding.json",
        |s| s["operator"]["attention_available_minutes_per_hour"] = Value::from(28.2),
        "is not A_H / a",
    );
    // Fleet-wide supplies are shared by running and ready work.
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| {
            s["pools"][0]["operator"] = Value::from(16);
            s["pools"][1]["operator"] = Value::from(9.67);
        },
        "is not its share",
    );
    // An idling rented executor belongs to the fleet.
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| {
            s["perishable"] = serde_json::json!([{
                "kind": "rented_compute_idling", "executor": "nowhere-1",
                "ownership": "managed", "idle_hours": 2.0,
                "projected_idle_hours": null, "auto_stop_at": null
            }]);
        },
        "is not in fleet.machines.executors",
    );
}

#[test]
fn arithmetic_check_rejects_a_backlog_read_as_zero_or_mixed() {
    // A pool reporting a number while the backlog is unknown.
    assert_mutation_is_caught(
        "backlog-unknown.json",
        |s| s["pools"][0]["backlog"] = Value::from(6),
        "backlog 6 while unknown.backlog is 1",
    );
    // fleet.work.ready read as zero.
    assert_mutation_is_caught(
        "backlog-unknown.json",
        |s| s["fleet"]["work"]["ready"] = Value::from(0),
        "fleet.work.ready: backlog 0 while unknown.backlog is 1",
    );
    // A pool claiming a state while the backlog is unknown.
    assert_mutation_is_caught(
        "backlog-unknown.json",
        |s| {
            s["pools"][1]["state"] = Value::from("compute");
            s["pools"][1]["deficit_sessions"] = Value::from(17.25);
        },
        "state \"compute\" while the backlog is unknown",
    );
    // unknown.backlog is fleet-wide.
    assert_mutation_is_caught(
        "backlog-unknown.json",
        |s| s["pools"][1]["unknown"]["backlog"] = Value::from(0),
        "unknown.backlog differs between the pools and the total",
    );
    // A known backlog is never null.
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| s["fleet"]["work"]["ready"] = Value::Null,
        "fleet.work.ready: backlog null while unknown.backlog is 0",
    );
    // An unknown state needs a reason; a known backlog is none.
    assert_mutation_is_caught(
        "backlog-binding.json",
        |s| {
            s["pools"][1]["state"] = Value::from("unknown");
            s["pools"][1]["deficit_sessions"] = Value::Null;
        },
        "backlog known",
    );
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScenarioIndex {
    scenarios: Vec<Scenario>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    name: String,
    description: String,
    snapshot: Option<String>,
    remedies: String,
    now: DateTime<Utc>,
    daemon: String,
    /// Whether the snapshot is older than one sample interval at `now`, so
    /// the popup shows its age; checked against the two times below.
    stale: bool,
}

/// The offered-remedy list the popup renders. The remedies contract is not
/// in this crate yet, so this test-local shape pins only the fields the
/// fixtures promise.
#[derive(Debug, Deserialize)]
struct RemedyList {
    items: Vec<Remedy>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)] // No `price` or other field the popup must not show.
#[allow(dead_code)] // Deserializing proves the fields are present and typed.
struct Remedy {
    id: String,
    kind: String,
    action: String,
    pool: String,
    status: String,
    summary: String,
    runs_inline: bool,
    href: String,
}

/// The cases the popup's screenshot tests must render (Fleet-Popup.md,
/// Testing Strategy: Rendering and Balance square), so deleting a fixture
/// together with its scenario fails instead of quietly narrowing the gallery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Case {
    Binding(&'static str),
    TwoBinding,
    ThreeBinding,
    Balanced,
    Unknown,
    OperatorAway,
    Perishable,
    NoRemedies,
    Stale,
    SnapshotAsleep,
    NoSnapshotAsleep,
    MoreThanSixMachines,
    OtherPoolInDeficit,
}

impl Case {
    const REQUIRED: [Case; 16] = [
        Case::Binding("backlog"),
        Case::Binding("compute"),
        Case::Binding("inference"),
        Case::Binding("operator"),
        Case::TwoBinding,
        Case::ThreeBinding,
        Case::Balanced,
        Case::Unknown,
        Case::OperatorAway,
        Case::Perishable,
        Case::NoRemedies,
        Case::Stale,
        Case::SnapshotAsleep,
        Case::NoSnapshotAsleep,
        Case::MoreThanSixMachines,
        Case::OtherPoolInDeficit,
    ];
}

/// The cases one scenario with a snapshot covers, read from the snapshot's
/// pool `any` and the scenario, not from its name.
fn cases_of(snapshot: &Value, scenario: &Scenario, no_remedies: bool) -> Vec<Case> {
    let mut cases = Vec::new();
    let asleep = scenario.daemon == "asleep";
    let pools = snapshot["pools"].as_array().cloned().unwrap_or_default();
    if let Some(any) = pools.iter().find(|p| p["pool"] == "any") {
        let state = any["state"].as_str().unwrap_or("");
        match state.split('+').count() {
            _ if state == "balanced" => cases.push(Case::Balanced),
            _ if state == "unknown" => cases.push(Case::Unknown),
            1 => {
                for resource in ["backlog", "compute", "inference", "operator"] {
                    if state == resource {
                        cases.push(Case::Binding(resource));
                    }
                }
            }
            2 => cases.push(Case::TwoBinding),
            _ => cases.push(Case::ThreeBinding),
        }
        if state.split('+').any(|r| r == "operator") && snapshot["operator"]["verdict"] == "away" {
            cases.push(Case::OperatorAway);
        }
    }
    if pools.iter().any(|p| p["pool"] != "any" && !p["deficit_sessions"].is_null()) {
        cases.push(Case::OtherPoolInDeficit);
    }
    if snapshot["perishable"].as_array().is_some_and(|p| !p.is_empty()) {
        cases.push(Case::Perishable);
    }
    if snapshot["fleet"]["machines"]["executors"].is_null() {
        cases.push(Case::MoreThanSixMachines);
    }
    if no_remedies && !asleep {
        cases.push(Case::NoRemedies);
    }
    if scenario.stale && !asleep {
        cases.push(Case::Stale);
    }
    if asleep {
        cases.push(Case::SnapshotAsleep);
    }
    cases
}

/// Crockford base32, the ULID alphabet (<https://github.com/ulid/spec>):
/// no `I`, `L`, `O` or `U`.
fn is_ulid(text: &str) -> bool {
    text.len() == 26
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"ILOU".contains(&b)))
}

/// Each remedy line as the popup reads it (Fleet-Summary.md, Remedies): a
/// summary to show, `kind` the catalogue prefix of `action`, an `rem_<ulid>`
/// id unique in its list, and status `offered`.
fn check_remedies(scenario: &str, remedies: &RemedyList) {
    let mut ids = BTreeSet::new();
    for remedy in &remedies.items {
        assert!(
            !remedy.summary.is_empty(),
            "{scenario}: remedy {} has no summary",
            remedy.id
        );
        assert!(
            remedy.id.strip_prefix("rem_").is_some_and(is_ulid),
            "{scenario}: remedy id {} is not rem_<ulid>",
            remedy.id
        );
        assert!(
            ids.insert(&remedy.id),
            "{scenario}: duplicate remedy {}",
            remedy.id
        );
        assert_eq!(
            remedy.action.split_once('.').map(|(kind, _)| kind),
            Some(remedy.kind.as_str()),
            "{scenario}: remedy {} kind {} does not match action {}",
            remedy.id,
            remedy.kind,
            remedy.action
        );
        assert!(
            matches!(
                remedy.kind.as_str(),
                "inference" | "compute" | "backlog" | "operator" | "release"
            ),
            "{scenario}: remedy kind {}",
            remedy.kind
        );
        assert_eq!(
            remedy.status, "offered",
            "{scenario}: remedy {} status",
            remedy.id
        );
        assert!(
            !remedy.href.is_empty(),
            "{scenario}: remedy {} has no href",
            remedy.id
        );
    }
}

#[test]
fn every_scenario_resolves() {
    let mut log = TestLog::new("scenarios");
    let dir = fixtures_dir();
    let index: ScenarioIndex = serde_json::from_value(read_json(&dir.join("scenarios.json")))
        .expect("scenarios.json matches the index shape");
    assert!(
        !index.scenarios.is_empty(),
        "scenarios.json lists no scenario"
    );

    let mut names = BTreeSet::new();
    let mut referenced = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for scenario in &index.scenarios {
        log.record(format!("{}: {}", scenario.name, scenario.description));
        assert!(
            names.insert(scenario.name.clone()),
            "duplicate scenario {}",
            scenario.name
        );
        assert!(
            !scenario.description.is_empty(),
            "{}: empty description",
            scenario.name
        );
        assert!(
            matches!(scenario.daemon.as_str(), "awake" | "asleep"),
            "{}: daemon {:?}",
            scenario.name,
            scenario.daemon
        );

        let remedies: RemedyList = serde_json::from_value(read_json(&dir.join(&scenario.remedies)))
            .unwrap_or_else(|e| panic!("{}: remedies {}: {e}", scenario.name, scenario.remedies));
        check_remedies(&scenario.name, &remedies);

        let Some(snapshot_path) = &scenario.snapshot else {
            assert!(
                !scenario.stale,
                "{}: stale without a snapshot",
                scenario.name
            );
            assert!(
                remedies.items.is_empty(),
                "{}: remedies without a snapshot",
                scenario.name
            );
            if scenario.daemon == "asleep" {
                covered.insert(Case::NoSnapshotAsleep);
            }
            continue;
        };
        let path = dir.join(snapshot_path);
        referenced.insert(path.canonicalize().expect("snapshot path resolves"));
        let snapshot: FleetBalanceSnapshot = serde_json::from_value(read_json(&path))
            .unwrap_or_else(|e| panic!("{}: snapshot {snapshot_path}: {e}", scenario.name));
        let age = (scenario.now - snapshot.at).num_seconds();
        let interval = i64::from(snapshot.sample_interval_seconds);
        assert!(
            age >= 0,
            "{}: now is before the snapshot's at",
            scenario.name
        );
        assert_eq!(
            scenario.stale,
            age > interval,
            "{}: stale is {} but the snapshot is {age} s old at now (interval {interval} s)",
            scenario.name,
            scenario.stale
        );
        let pools: BTreeSet<&str> = snapshot.pools.iter().map(|p| p.pool.as_str()).collect();
        for remedy in &remedies.items {
            assert!(
                pools.contains(remedy.pool.as_str()),
                "{}: remedy {} serves pool {} that the snapshot does not report",
                scenario.name,
                remedy.id,
                remedy.pool
            );
        }
        let value = read_json(&path);
        covered.extend(cases_of(&value, scenario, remedies.items.is_empty()));
    }

    let missing: Vec<&Case> = Case::REQUIRED.iter().filter(|c| !covered.contains(c)).collect();
    assert!(
        missing.is_empty(),
        "Fleet-Popup.md's Testing Strategy needs these cases, which no scenario covers: \
         {missing:?}"
    );

    for path in snapshot_files() {
        let canonical = path.canonicalize().expect("snapshot path resolves");
        assert!(
            referenced.contains(&canonical),
            "{} is not referenced by any scenario",
            file_name(&path)
        );
    }
}
