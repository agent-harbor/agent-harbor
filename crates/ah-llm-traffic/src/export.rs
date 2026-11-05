// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exports (`specs/LLM-Traffic-Visualizer.md` § "Export").
//!
//! - HAR 1.2 (<http://www.softwareishard.com/blog/har-12-spec/>), which
//!   browser developer tools, HAR viewers and mitmproxy's mitmweb open.
//! - JSONL in the request/response pair shape of claude-trace's raw log
//!   (<https://github.com/badlogic/lemmy/tree/main/apps/claude-trace>), so
//!   `claude-trace --generate-html <file>` renders an Anthropic session's
//!   export unchanged.
//!
//! Both are built from [`ExchangeDetail`]s, whose bodies the view has
//! already redacted.

use chrono::{TimeZone, Utc};
use serde_json::{Map, Value, json};

use crate::model::{ExchangeDetail, PartView};

/// The format names the export route takes.
pub const EXPORT_FORMATS: &[&str] = &["har", "jsonl"];

fn iso_ms(ms: u64) -> String {
    Utc.timestamp_millis_opt(ms as i64)
        .single()
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

fn header_value<'a>(part: &'a PartView, name: &str) -> Option<&'a str> {
    part.headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn url_of(detail: &ExchangeDetail) -> String {
    let summary = &detail.summary;
    let scheme = if summary.transport == "websocket" {
        "wss"
    } else {
        "https"
    };
    if summary.host.is_empty() {
        format!("{scheme}://unknown{}", summary.path)
    } else {
        format!("{scheme}://{}{}", summary.host, summary.path)
    }
}

fn har_headers(part: Option<&PartView>) -> Vec<Value> {
    part.map(|part| {
        part.headers
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect()
    })
    .unwrap_or_default()
}

fn query_string(path: &str) -> Vec<Value> {
    path.split_once('?')
        .map(|(_, query)| {
            query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    json!({ "name": name, "value": value })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One HAR entry.
fn har_entry(detail: &ExchangeDetail) -> Value {
    let summary = &detail.summary;
    let started = summary.started_at_ms.unwrap_or(0);
    let total = summary.duration_ms.unwrap_or(0);
    let wait = summary
        .responded_at_ms
        .map(|responded| responded.saturating_sub(started))
        .unwrap_or(total)
        .min(total);
    let request = detail.request.as_ref();
    let response = detail.response.as_ref();
    let mut request_json = json!({
        "method": if summary.method.is_empty() { "POST" } else { summary.method.as_str() },
        "url": url_of(detail),
        "httpVersion": "HTTP/1.1",
        "cookies": [],
        "headers": har_headers(request),
        "queryString": query_string(&summary.path),
        "headersSize": -1,
        "bodySize": summary.request_bytes,
    });
    if let Some(part) = request.filter(|part| !part.body.is_empty()) {
        request_json["postData"] = json!({
            "mimeType": header_value(part, "content-type").unwrap_or("application/json"),
            "text": part.body,
        });
    }
    let response_json = json!({
        "status": summary.status.unwrap_or(0),
        "statusText": "",
        "httpVersion": "HTTP/1.1",
        "cookies": [],
        "headers": har_headers(response),
        "content": {
            "size": summary.response_bytes,
            "mimeType": response
                .and_then(|part| header_value(part, "content-type"))
                .unwrap_or(if summary.stream { "text/event-stream" } else { "application/json" }),
            "text": response.map(|part| part.body.as_str()).unwrap_or_default(),
        },
        "redirectURL": "",
        "headersSize": -1,
        "bodySize": summary.response_bytes,
    });
    json!({
        "startedDateTime": iso_ms(started),
        "time": total,
        "request": request_json,
        "response": response_json,
        "cache": {},
        "timings": { "send": 0, "wait": wait, "receive": total.saturating_sub(wait) },
        "_exchangeId": summary.id,
        "_threadId": summary.thread_id,
        "_model": summary.model,
        "_usage": summary.usage,
        "_state": summary.state,
        "_timingPrecision": summary.timing_precision,
    })
}

/// The HAR 1.2 document of `details`.
pub fn har(session_id: &str, details: &[ExchangeDetail]) -> Value {
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "Agent Harbor", "version": env!("CARGO_PKG_VERSION") },
            "pages": [],
            "comment": format!("LLM traffic of session {session_id}; bodies redacted"),
            "entries": details.iter().map(har_entry).collect::<Vec<_>>(),
        }
    })
}

fn headers_object(part: Option<&PartView>) -> Value {
    let mut object = Map::new();
    for (name, value) in part.map(|part| part.headers.as_slice()).unwrap_or_default() {
        object.insert(name.clone(), Value::String(value.clone()));
    }
    Value::Object(object)
}

/// One JSONL line (without its newline).
fn jsonl_line(detail: &ExchangeDetail) -> Value {
    let summary = &detail.summary;
    let started = summary.started_at_ms.unwrap_or(0);
    let ended = summary.ended_at_ms.unwrap_or(started);
    let request_body = detail
        .request
        .as_ref()
        .map(|part| {
            serde_json::from_str::<Value>(&part.body).unwrap_or(Value::String(part.body.clone()))
        })
        .unwrap_or(Value::Null);
    let response = detail.response.as_ref().map(|part| {
        let mut response = json!({
            "timestamp": ended as f64 / 1000.0,
            "status_code": summary.status.unwrap_or(0),
            "headers": headers_object(Some(part)),
        });
        match serde_json::from_str::<Value>(&part.body) {
            Ok(body) => response["body"] = body,
            Err(_) => response["body_raw"] = Value::String(part.body.clone()),
        }
        response
    });
    json!({
        "request": {
            "timestamp": started as f64 / 1000.0,
            "method": if summary.method.is_empty() { "POST" } else { summary.method.as_str() },
            "url": url_of(detail),
            "headers": headers_object(detail.request.as_ref()),
            "body": request_body,
        },
        "response": response,
        "logged_at": iso_ms(ended),
        "ah": summary,
    })
}

/// The JSONL export of `details`: one line per exchange.
pub fn jsonl(details: &[ExchangeDetail]) -> String {
    let mut out = String::new();
    for detail in details {
        out.push_str(&jsonl_line(detail).to_string());
        out.push('\n');
    }
    out
}
