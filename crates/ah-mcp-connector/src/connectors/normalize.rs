// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The finance record shapes the connectors normalise provider objects into
//! (`specs/Department-SaaS-Connectors.md` § Finance connector handlers,
//! "Normalised records").
//!
//! Every record is a JSON object with:
//!
//! - `source`: the provider (`stripe`, `quickbooks`, `xero`, `mercury`,
//!   `brex`), and `source_id`: the provider's id of the object, so every
//!   figure an agent files under `departments/finance/` traces to the object
//!   it came from (`ah-lib/skills/Accounting-Operations.md`, "Every figure
//!   traces to a source document");
//! - amounts as **decimal strings** in the currency's major unit (`"150.25"`),
//!   never floats, with the ISO 4217 `currency` beside them (upper case);
//! - dates as `YYYY-MM-DD` and instants as RFC 3339 UTC.
//!
//! A field the provider did not send is `null`, never invented.
//!
//! Financial reports (balance sheet, profit and loss, general ledger, trial
//! balance, aged payables and receivables) are flattened by
//! [`qbo_report`] and [`xero_report`] into one shape: the report's `columns`,
//! and `rows`, each with its `section` path (the titles of the sections
//! enclosing it), its `type` (`data` or `summary`) and its `cells`.

use serde_json::{Map, Value, json};

/// ISO 4217 currencies Stripe treats as zero-decimal: an amount in them is
/// already in the major unit
/// (<https://docs.stripe.com/currencies#zero-decimal>).
const ZERO_DECIMAL: &[&str] = &[
    "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "UGX", "VND", "VUV",
    "XAF", "XOF", "XPF",
];

/// Currencies with three decimal places
/// (<https://docs.stripe.com/currencies#three-decimal>).
const THREE_DECIMAL: &[&str] = &["BHD", "JOD", "KWD", "OMR", "TND"];

/// An amount in the currency's minor unit (Stripe's and Brex's integer
/// amounts) as a major-unit decimal string: `15025` USD is `"150.25"`,
/// `1500` JPY is `"1500"`.
pub fn minor_to_decimal(amount: i64, currency: &str) -> String {
    let currency = currency.to_ascii_uppercase();
    let places = if ZERO_DECIMAL.contains(&currency.as_str()) {
        0
    } else if THREE_DECIMAL.contains(&currency.as_str()) {
        3
    } else {
        2
    };
    if places == 0 {
        return amount.to_string();
    }
    let sign = if amount < 0 { "-" } else { "" };
    let magnitude = amount.unsigned_abs();
    let scale = 10u64.pow(places);
    format!(
        "{sign}{}.{:0width$}",
        magnitude / scale,
        magnitude % scale,
        width = places as usize
    )
}

/// A minor-unit amount at `pointer` with its currency, or `null`.
pub fn minor_at(value: &Value, pointer: &str, currency: &str) -> Value {
    value.pointer(pointer).and_then(Value::as_i64).map_or(Value::Null, |amount| {
        Value::String(minor_to_decimal(amount, currency))
    })
}

/// A decimal amount the provider sent as a JSON number or a numeric string
/// (QuickBooks, Xero and Mercury amounts; QuickBooks report cells), as a
/// decimal string. Anything else (an empty report cell, a label) is `null`.
pub fn decimal(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(number)) => {
            let text = number.to_string();
            Value::String(text.strip_suffix(".0").map_or(text.clone(), str::to_string))
        }
        Some(Value::String(text)) if is_decimal_text(text.trim()) => {
            Value::String(text.trim().to_string())
        }
        _ => Value::Null,
    }
}

fn is_decimal_text(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.bytes().all(|b| b.is_ascii_digit())
}

/// A decimal amount at `pointer` ([`decimal`]).
pub fn decimal_at(value: &Value, pointer: &str) -> Value {
    decimal(value.pointer(pointer))
}

/// A Unix-seconds timestamp at `pointer` as RFC 3339 UTC, or `null`.
pub fn unix_instant(value: &Value, pointer: &str) -> Value {
    value
        .pointer(pointer)
        .and_then(Value::as_i64)
        .and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
        .map_or(Value::Null, |instant| {
            Value::String(instant.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        })
}

/// A Unix-seconds timestamp at `pointer` as its UTC calendar date, or `null`.
pub fn unix_date(value: &Value, pointer: &str) -> Value {
    value
        .pointer(pointer)
        .and_then(Value::as_i64)
        .and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
        .map_or(Value::Null, |instant| {
            Value::String(instant.date_naive().to_string())
        })
}

/// The `YYYY-MM-DD` date that begins the string at `pointer` (an ISO date or
/// date-time, `2026-10-31T00:00:00`), or `null`.
pub fn date_prefix(value: &Value, pointer: &str) -> Value {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(|text| text.get(..10))
        .filter(|date| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok())
        .map_or(Value::Null, |date| Value::String(date.to_string()))
}

/// The currency code at `pointer`, upper case, or `null`.
pub fn currency_at(value: &Value, pointer: &str) -> Value {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map_or(Value::Null, |code| Value::String(code.to_ascii_uppercase()))
}

/// Flatten a QuickBooks Online report
/// (<https://developer.intuit.com/app/developer/qbo/docs/api/accounting/report-entities/balancesheet>:
/// `Header`, `Columns.Column[]` with `ColTitle`, and `Rows.Row[]` that are
/// either `Data` rows with `ColData[]` or `Section` rows with a `Header`,
/// nested `Rows` and a `Summary`).
pub fn qbo_report(body: &Value) -> Value {
    let columns: Vec<Value> = body
        .pointer("/Columns/Column")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|column| super::support::text(column, "/ColTitle"))
        .collect();
    let mut rows = Vec::new();
    qbo_rows(body.pointer("/Rows/Row"), &mut Vec::new(), &mut rows);
    json!({
        "source": "quickbooks",
        "kind": "report",
        "report": super::support::text(body, "/Header/ReportName"),
        "period": {
            "start": date_prefix(body, "/Header/StartPeriod"),
            "end": date_prefix(body, "/Header/EndPeriod"),
        },
        "basis": super::support::text(body, "/Header/ReportBasis"),
        "currency": currency_at(body, "/Header/Currency"),
        "generated_at": super::support::text(body, "/Header/Time"),
        "columns": columns,
        "rows": rows,
    })
}

fn qbo_cells(cells: Option<&Value>) -> Vec<Value> {
    cells
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|cell| {
            let mut out = Map::new();
            out.insert("value".into(), super::support::text(cell, "/value"));
            if let Some(id) = cell.get("id").and_then(Value::as_str) {
                out.insert("id".into(), Value::String(id.to_string()));
            }
            Value::Object(out)
        })
        .collect()
}

fn qbo_rows(rows: Option<&Value>, section: &mut Vec<String>, out: &mut Vec<Value>) {
    for row in rows.and_then(Value::as_array).map_or(&[][..], Vec::as_slice) {
        // A section has a header, nested rows or a summary; a summary-only
        // section (QuickBooks' `NetIncome`) is still a section.
        let is_section = row.get("type").and_then(Value::as_str) == Some("Section")
            || row.get("Rows").is_some()
            || row.get("Header").is_some()
            || row.get("Summary").is_some();
        if is_section {
            let title = row
                .pointer("/Header/ColData/0/value")
                .and_then(Value::as_str)
                .or_else(|| row.get("group").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            section.push(title);
            qbo_rows(row.pointer("/Rows/Row"), section, out);
            if let Some(summary) = row.get("Summary") {
                out.push(json!({
                    "section": section.clone(),
                    "type": "summary",
                    "cells": qbo_cells(summary.get("ColData")),
                }));
            }
            section.pop();
        } else if row.get("ColData").is_some() {
            out.push(json!({
                "section": section.clone(),
                "type": "data",
                "cells": qbo_cells(row.get("ColData")),
            }));
        }
    }
}

/// Flatten a Xero report
/// (<https://developer.xero.com/documentation/api/accounting/reports>:
/// `Reports[0]` with `ReportName`, `ReportDate`, and `Rows[]` whose
/// `RowType` is `Header` (the column titles), `Section` (a `Title` and nested
/// `Rows`), `Row` or `SummaryRow`, each with `Cells[].Value`).
pub fn xero_report(body: &Value) -> Value {
    let report = body.pointer("/Reports/0").unwrap_or(&Value::Null);
    let all_rows = report.get("Rows").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let columns: Vec<Value> = all_rows
        .iter()
        .find(|row| row.get("RowType").and_then(Value::as_str) == Some("Header"))
        .map(|header| xero_cells(header.get("Cells")))
        .unwrap_or_default()
        .into_iter()
        .map(|cell| cell.get("value").cloned().unwrap_or(Value::Null))
        .collect();
    let mut rows = Vec::new();
    xero_rows(all_rows, &mut Vec::new(), &mut rows);
    json!({
        "source": "xero",
        "kind": "report",
        "report": super::support::text(report, "/ReportName"),
        "report_id": super::support::text(report, "/ReportID"),
        "titles": report.get("ReportTitles").cloned().unwrap_or(Value::Null),
        "report_date": super::support::text(report, "/ReportDate"),
        "generated_at": super::support::text(report, "/UpdatedDateUTC"),
        "columns": columns,
        "rows": rows,
    })
}

fn xero_cells(cells: Option<&Value>) -> Vec<Value> {
    cells
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|cell| {
            let mut out = Map::new();
            out.insert("value".into(), super::support::text(cell, "/Value"));
            // An account's id rides in `Attributes[{Id: "account", Value}]`.
            if let Some(attributes) = cell.get("Attributes").and_then(Value::as_array) {
                if let Some(account) = attributes
                    .iter()
                    .find(|attribute| {
                        attribute.get("Id").and_then(Value::as_str) == Some("account")
                    })
                    .and_then(|attribute| attribute.get("Value").and_then(Value::as_str))
                {
                    out.insert("id".into(), Value::String(account.to_string()));
                }
            }
            Value::Object(out)
        })
        .collect()
}

fn xero_rows(rows: &[Value], section: &mut Vec<String>, out: &mut Vec<Value>) {
    for row in rows {
        match row.get("RowType").and_then(Value::as_str) {
            Some("Section") => {
                section
                    .push(row.get("Title").and_then(Value::as_str).unwrap_or_default().to_string());
                xero_rows(
                    row.get("Rows").and_then(Value::as_array).map_or(&[][..], Vec::as_slice),
                    section,
                    out,
                );
                section.pop();
            }
            Some(kind @ ("Row" | "SummaryRow")) => out.push(json!({
                "section": section.clone(),
                "type": if kind == "Row" { "data" } else { "summary" },
                "cells": xero_cells(row.get("Cells")),
            })),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minor_units_follow_the_currency_exponent() {
        assert_eq!(minor_to_decimal(15_025, "usd"), "150.25");
        assert_eq!(minor_to_decimal(-5, "USD"), "-0.05");
        assert_eq!(minor_to_decimal(1_500, "jpy"), "1500");
        assert_eq!(minor_to_decimal(1_500, "KWD"), "1.500");
        assert_eq!(minor_to_decimal(0, "eur"), "0.00");
    }

    #[test]
    fn decimals_dates_and_instants() {
        assert_eq!(decimal(Some(&json!(150.0))), json!("150"));
        assert_eq!(decimal(Some(&json!(-12.5))), json!("-12.5"));
        assert_eq!(decimal(Some(&json!("1,234.00"))), Value::Null);
        assert_eq!(decimal(Some(&json!("1234.00"))), json!("1234.00"));
        assert_eq!(decimal(Some(&json!(""))), Value::Null);
        let value = json!({"t": 1_761_955_200, "d": "2026-10-31T00:00:00", "bad": "31/10/2026"});
        assert_eq!(unix_instant(&value, "/t"), json!("2025-11-01T00:00:00Z"));
        assert_eq!(unix_date(&value, "/t"), json!("2025-11-01"));
        assert_eq!(date_prefix(&value, "/d"), json!("2026-10-31"));
        assert_eq!(date_prefix(&value, "/bad"), Value::Null);
    }

    #[test]
    fn nested_report_sections_are_flattened_with_their_path() {
        let qbo = json!({
            "Header": {"ReportName": "BalanceSheet", "StartPeriod": "2026-01-01", "EndPeriod": "2026-10-31", "Currency": "USD"},
            "Columns": {"Column": [{"ColTitle": ""}, {"ColTitle": "Total"}]},
            "Rows": {"Row": [{
                "type": "Section", "group": "TotalAssets",
                "Header": {"ColData": [{"value": "ASSETS"}, {"value": ""}]},
                "Rows": {"Row": [{
                    "type": "Section",
                    "Header": {"ColData": [{"value": "Bank Accounts"}, {"value": ""}]},
                    "Rows": {"Row": [{"type": "Data", "ColData": [{"value": "Checking", "id": "35"}, {"value": "1201.00"}]}]},
                    "Summary": {"ColData": [{"value": "Total Bank Accounts"}, {"value": "1201.00"}]}
                }]},
                "Summary": {"ColData": [{"value": "TOTAL ASSETS"}, {"value": "1201.00"}]}
            }]}
        });
        let flat = qbo_report(&qbo);
        assert_eq!(flat["columns"], json!(["", "Total"]));
        assert_eq!(
            flat["rows"][0]["section"],
            json!(["ASSETS", "Bank Accounts"])
        );
        assert_eq!(
            flat["rows"][0]["cells"][0],
            json!({"value": "Checking", "id": "35"})
        );
        assert_eq!(flat["rows"][1]["type"], "summary");
        assert_eq!(flat["rows"][2]["section"], json!(["ASSETS"]));
        assert_eq!(flat["rows"].as_array().unwrap().len(), 3);
    }
}
