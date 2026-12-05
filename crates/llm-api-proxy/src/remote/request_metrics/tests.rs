// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The request accounting's labels and counts (OBS-M16's
//! `t_request_accounting_labels_are_bounded`, and the unit side of
//! `t_request_accounting_counts_every_request`; the listener side is
//! `tests/admin_surface.rs`). No mocks: the families and the stream wrapper
//! are the real ones, over an in-memory duplex stream.

use std::collections::BTreeSet;

use tokio::io::AsyncWriteExt;

use super::*;

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn rendered(metrics: &RequestMetrics) -> String {
    let mut out = String::new();
    metrics.render(&mut out);
    out
}

/// The label values of every sample line of `family` in `text`, by name.
fn label_sets(text: &str, family: &str) -> Vec<Vec<(String, String)>> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let rest = line.strip_prefix(family)?;
            let rest = rest
                .strip_prefix("_bucket")
                .or(rest.strip_prefix("_sum"))
                .or(rest.strip_prefix("_count"))
                .unwrap_or(rest);
            // The last `}` closes the set: a route template carries braces too.
            let labels = rest.strip_prefix('{')?.rsplit_once('}')?.0;
            Some(
                labels
                    .split(',')
                    .filter_map(|pair| {
                        let (name, value) = pair.split_once('=')?;
                        Some((name.to_string(), value.trim_matches('"').to_string()))
                    })
                    .filter(|(name, _)| name != "le")
                    .collect(),
            )
        })
        .collect()
}

fn sample(text: &str, line_prefix: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(line_prefix)?.strip_prefix(' ')?.parse().ok())
}

#[test]
fn status_classes_set_404_and_409_apart() {
    for (status, class) in [
        (101, "1xx"),
        (200, "2xx"),
        (204, "2xx"),
        (302, "3xx"),
        (400, "4xx"),
        (401, "4xx"),
        (403, "4xx"),
        (404, "404"),
        (407, "4xx"),
        (408, "4xx"),
        (409, "409"),
        (429, "4xx"),
        (500, "5xx"),
        (502, "5xx"),
        (503, "5xx"),
    ] {
        assert_eq!(status_class(status), class, "status {status}");
        assert!(STATUS_CLASSES.contains(&class));
    }
}

#[test]
fn methods_are_their_standard_names_or_other() {
    assert_eq!(method_label("GET"), "GET");
    assert_eq!(method_label("get"), "GET");
    assert_eq!(method_label("Connect"), "CONNECT");
    assert_eq!(method_label("PATCH"), "PATCH");
    for odd in ["BREW", "", "GET ", "PROPFIND", "x".repeat(4096).as_str()] {
        assert_eq!(method_label(odd), "other", "{odd:?}");
    }
}

#[test]
fn the_credential_kind_comes_from_the_header_form_only() {
    let route = Route::BASE_URL;
    let kind =
        |route: &str, pairs: &[(&str, &str)]| CredentialKind::of_request(route, &headers(pairs));
    assert_eq!(kind(route, &[]), CredentialKind::None);
    // A device token in either form: the route tells the relay (Basic, with
    // its capture session) from the device side (Bearer) apart.
    assert_eq!(
        kind(route, &[("Proxy-Authorization", "Bearer ahpx_x")]),
        CredentialKind::Bearer
    );
    assert_eq!(
        kind(route, &[("proxy-authorization", "basic c2Vzc2lvbjp0b2s=")]),
        CredentialKind::Bearer
    );
    // As presented, never verified: a garbage token keeps the kind of its form.
    assert_eq!(
        kind(route, &[("Proxy-Authorization", "Bearer !!!")]),
        CredentialKind::Bearer
    );
    for odd in ["Digest x", "Negotiate abc", "Bearer", "basic", "", "   "] {
        assert_eq!(
            kind(route, &[("Proxy-Authorization", odd)]),
            CredentialKind::Other,
            "{odd:?}"
        );
    }
    // Two credentials: no single form to name.
    assert_eq!(
        kind(
            route,
            &[
                ("Proxy-Authorization", "Bearer a"),
                ("Proxy-Authorization", "Basic b")
            ]
        ),
        CredentialKind::Other
    );
    // A device route ignores `Authorization` (the provider's header, which
    // the proxy forwards); only `Proxy-Authorization` is the proxy's.
    assert_eq!(
        kind(route, &[("Authorization", "Bearer sk-provider")]),
        CredentialKind::None
    );
    // The admin surface reads either header.
    for admin in [Route::METRICS, Route::SHORT_STATUS] {
        assert_eq!(
            kind(admin, &[("Authorization", "Bearer ahadm_x")]),
            CredentialKind::Bearer
        );
        assert_eq!(
            kind(admin, &[("Proxy-Authorization", "Bearer ahadm_x")]),
            CredentialKind::Bearer
        );
        assert_eq!(kind(admin, &[]), CredentialKind::None);
    }
}

#[tokio::test]
async fn the_status_is_read_from_the_response_head_even_when_written_in_pieces() {
    let metrics = Arc::new(RequestMetrics::new());
    let (client, _server) = tokio::io::duplex(4096);
    let mut stream = Answered::new(client);

    let record = metrics.begin("GET", Route::CAPTURE_REQUESTS, CredentialKind::Bearer);
    stream.watch(&record);
    for piece in [
        "HT",
        "TP/1.1 4",
        "04 Not Found\r\n",
        "content-length: 0\r\n\r\n",
    ] {
        stream.write_all(piece.as_bytes()).await.expect("write");
    }
    let text = rendered(&metrics);
    assert_eq!(
        sample(
            &text,
            &format!(
                "{HTTP_REQUESTS_IN_FLIGHT}{{route=\"{}\",credential_kind=\"bearer\"}}",
                Route::CAPTURE_REQUESTS
            )
        ),
        Some(1.0),
        "in flight until the record ends:\n{text}"
    );
    assert_eq!(
        sample(
            &text,
            &format!(
                "{HTTP_REQUEST_DURATION_SECONDS}_count{{method=\"GET\",route=\"{}\",credential_kind=\"bearer\"}}",
                Route::CAPTURE_REQUESTS
            )
        ),
        Some(1.0),
        "timed at its head:\n{text}"
    );
    drop(record);

    // The next request on the same connection (keep-alive) is read anew;
    // a tunnel's later bytes are never taken for a status.
    let record = metrics.begin("CONNECT", Route::CONNECT, CredentialKind::Bearer);
    stream.watch(&record);
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .expect("write");
    stream.write_all(b"HTTP/1.1 503 inside the tunnel\r\n").await.expect("write");
    drop(record);

    let text = rendered(&metrics);
    for (labels, value) in [
        (
            format!(
                "method=\"GET\",route=\"{}\",status_class=\"404\",credential_kind=\"bearer\"",
                Route::CAPTURE_REQUESTS
            ),
            1.0,
        ),
        (
            format!(
                "method=\"CONNECT\",route=\"{}\",status_class=\"2xx\",credential_kind=\"bearer\"",
                Route::CONNECT
            ),
            1.0,
        ),
    ] {
        assert_eq!(
            sample(&text, &format!("{HTTP_REQUESTS_TOTAL}{{{labels}}}")),
            Some(value),
            "{labels}:\n{text}"
        );
    }
    assert!(
        !text.contains("5xx"),
        "a tunnel's inner bytes are not a status:\n{text}"
    );
    assert_eq!(
        sample(
            &text,
            &format!(
                "{HTTP_REQUESTS_IN_FLIGHT}{{route=\"{}\",credential_kind=\"bearer\"}}",
                Route::CAPTURE_REQUESTS
            )
        ),
        Some(0.0),
        "nothing in flight once ended:\n{text}"
    );
}

#[test]
fn a_request_ended_without_an_answer_leaves_in_flight_and_is_not_counted() {
    let metrics = Arc::new(RequestMetrics::new());
    drop(metrics.begin("POST", Route::BASE_URL, CredentialKind::Bearer));
    let text = rendered(&metrics);
    assert_eq!(
        sample(
            &text,
            &format!(
                "{HTTP_REQUESTS_IN_FLIGHT}{{route=\"{}\",credential_kind=\"bearer\"}}",
                Route::BASE_URL
            )
        ),
        Some(0.0),
        "{text}"
    );
    // As on the hub, the counter counts answered requests; never answered,
    // never timed either.
    assert!(!text.contains(HTTP_REQUESTS_TOTAL), "{text}");
    assert!(!text.contains(HTTP_REQUEST_DURATION_SECONDS), "{text}");
}

#[test]
fn a_status_line_that_is_not_one_is_not_a_status() {
    for prefix in [
        b"HTTP/2.0 200",
        b"HTTP/1.1x200",
        b"HTTP/1.1 2x0",
        b"garbage-byte",
    ] {
        assert_eq!(
            parse_status(prefix),
            None,
            "{:?}",
            String::from_utf8_lossy(prefix)
        );
    }
    assert_eq!(parse_status(b"HTTP/1.0 101"), Some(101));
    assert_eq!(parse_status(b"HTTP/1.1 503"), Some(503));
}

/// OBS-M16 `t_request_accounting_labels_are_bounded`: many devices, tokens,
/// capture sessions, provider hosts and paths yield series labelled only by
/// route template, method, status class and caller kind, none of them
/// carrying an identifier.
#[test]
fn t_request_accounting_labels_are_bounded() {
    let metrics = Arc::new(RequestMetrics::new());
    // `0`: ended without an answer.
    let statuses = [
        101, 200, 204, 401, 403, 404, 407, 408, 409, 429, 500, 502, 503, 0,
    ];
    let mut identifiers = Vec::new();
    for n in 0..500 {
        let session = format!("capture-session-{n:04}");
        let token = format!("ahpx_device_token_{n:04}");
        let host = format!("provider-{n}.example");
        identifiers.extend([session.clone(), token.clone(), host.clone()]);
        let (method, route, credential) = match n % 7 {
            0 => ("POST", Route::BASE_URL, format!("Basic {session}:{token}")),
            1 => (
                "CONNECT",
                Route::CONNECT,
                format!("Basic {session}:{token}"),
            ),
            2 => ("GET", Route::CAPTURE_REQUESTS, format!("Bearer {token}")),
            3 => ("POST", Route::CAPTURE_SESSIONS, format!("Bearer {token}")),
            4 => (
                "POST",
                Route::CREDENTIAL_SHIM,
                format!("Basic {session}:{token}"),
            ),
            5 => ("BREW", Route::UNMATCHED, format!("Negotiate {token}")),
            _ => ("GET", Route::METRICS, format!("Bearer ahadm_{n}")),
        };
        let header = if Route::is_admin(route) {
            "Authorization"
        } else {
            "Proxy-Authorization"
        };
        let caller = CredentialKind::of_request(route, &headers(&[(header, &credential)]));
        let record = metrics.begin(method, route, caller);
        let status = statuses[n % statuses.len()];
        if status != 0 {
            record.answered(status);
        }
    }

    let text = rendered(&metrics);
    for identifier in &identifiers {
        assert!(
            !text.contains(identifier.as_str()),
            "{identifier} leaked into a label"
        );
    }
    let allowed_callers: BTreeSet<&str> =
        CredentialKind::ALL.iter().map(|kind| kind.as_str()).collect();
    let mut series = BTreeSet::new();
    for (family, names) in [
        (
            HTTP_REQUESTS_TOTAL,
            &["method", "route", "status_class", "credential_kind"][..],
        ),
        (
            HTTP_REQUEST_DURATION_SECONDS,
            &["method", "route", "credential_kind"][..],
        ),
        (HTTP_REQUESTS_IN_FLIGHT, &["route", "credential_kind"][..]),
    ] {
        let sets = label_sets(&text, family);
        assert!(!sets.is_empty(), "{family} is rendered");
        for set in sets {
            let got: Vec<&str> = set.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(got, names, "{family} has exactly its labels");
            for (name, value) in &set {
                let allowed = match name.as_str() {
                    "method" => METHODS.contains(&value.as_str()) || value == "other",
                    "route" => Route::ALL.contains(&value.as_str()),
                    "status_class" => STATUS_CLASSES.contains(&value.as_str()),
                    "credential_kind" => allowed_callers.contains(value.as_str()),
                    _ => false,
                };
                assert!(allowed, "{family}: {name}={value:?} is not a bounded value");
            }
            series.insert((family, set));
        }
    }
    // Bounded by the label sets, not by the 500 requests: seven request
    // shapes here, each with at most the seven status classes.
    let totals = series.iter().filter(|(family, _)| *family == HTTP_REQUESTS_TOTAL).count();
    assert!(
        totals <= 7 * STATUS_CLASSES.len(),
        "{totals} counter series"
    );
}
