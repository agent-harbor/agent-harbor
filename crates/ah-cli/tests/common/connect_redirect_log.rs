// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reads the connect decisions the two capture shims log during a real-agent
//! cell, as SRS-AREQ1 evidence (`specs/SSH-Remote-Sessions.md`): every TCP
//! connect a shimmed process made to a destination off this host went to the
//! capture, and none was refused or left uncovered.
//!
//! Two logs, one per shim, each one JSON object per line:
//!
//! * the native command-trace shim (`crates/ah-command-trace-shim/src/net_redirect.rs`,
//!   `AH_CMDTRACE_CONNECT_REDIRECT_LOG`): `{"event":"connect","pid":…,
//!   "requested":"<ip>:<port>","redirected":"<ip>:<port>"|null,
//!   "result":"redirect"|"refused"|"no-match"|"no-rules"}`. The same file also
//!   receives the shim's `passthrough-*` and `preload-hide` entries, which are
//!   ignored here;
//! * the Node connect shim (`scripts/ah_node_connect_redirect.cjs`,
//!   `AH_NODE_CONNECT_REDIRECT_DEBUG` and `AH_NODE_CONNECT_REDIRECT_LOG`):
//!   `{"event":"net.connect","host":…,"port":…,"redirected":true|false,
//!   "refused":true,…}` for every `net.Socket` connect, and
//!   `{"event":"tls.connect",…,"redirected":true|false}` for a `tls.connect`
//!   call, which the shim redirects by rewriting its options. A `tls.connect`
//!   it does not redirect goes on to a `net.Socket` connect to the original
//!   host, judged by that connect's own `net.connect` entry; so only a
//!   redirected `tls.connect` is counted (as a redirect), and the plain
//!   `net.connect` to the capture's loopback listener that follows it is a
//!   local connect.
//!
//! A line that names a connect event but is not valid JSON counts as a
//! violation: an entry that cannot be read cannot show that its connect was
//! redirected.
//!
//! A connect to this host (loopback or unspecified) is the capture's own
//! listener, the scripted backend or a local service, and is never a
//! violation. A process with neither shim (the static grok) logs nothing, so
//! these logs say nothing about it.

use std::net::{IpAddr, SocketAddr};

/// What the connect logs of one cell show.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ConnectEvidence {
    /// Connects a shim redirected to the capture.
    pub redirected: usize,
    /// Connects that were refused, or that went to a destination off this
    /// host without a redirect, each as its log line.
    pub violations: Vec<String>,
}

/// Classify every connect entry of the native shim's log (`native`) and of
/// the Node shim's log (`node`). A line that is not a connect entry is
/// skipped: both files are shared with other events.
pub fn connect_evidence(native: &str, node: &str) -> ConnectEvidence {
    let mut evidence = ConnectEvidence::default();
    for line in native.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            if line.contains(r#""event":"connect""#) {
                evidence.violations.push(line.to_string());
            }
            continue;
        };
        if entry["event"] != "connect" {
            continue;
        }
        match entry["result"].as_str() {
            Some("redirect") => evidence.redirected += 1,
            Some("refused") => evidence.violations.push(line.to_string()),
            // `no-match`/`no-rules` (or a result this reader does not know):
            // the connect proceeded to its own destination, which is fine only
            // on this host. A destination that does not parse is not provably
            // local, so it counts.
            _ => {
                let local = entry["requested"]
                    .as_str()
                    .and_then(|addr| addr.parse::<SocketAddr>().ok())
                    .is_some_and(|addr| is_local_ip(addr.ip()));
                if !local {
                    evidence.violations.push(line.to_string());
                }
            }
        }
    }
    for line in node.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            if line.contains(r#""event":"net.connect""#)
                || line.contains(r#""event":"tls.connect""#)
            {
                evidence.violations.push(line.to_string());
            }
            continue;
        };
        if entry["event"] == "tls.connect" {
            if entry["redirected"] == true {
                evidence.redirected += 1;
            }
            continue;
        }
        if entry["event"] != "net.connect" {
            continue;
        }
        if entry["refused"] == true {
            evidence.violations.push(line.to_string());
        } else if entry["redirected"] == true {
            evidence.redirected += 1;
        } else if !entry["host"].as_str().is_some_and(is_local_host) {
            evidence.violations.push(line.to_string());
        }
    }
    evidence
}

/// Loopback (including IPv4-mapped loopback) or unspecified: the same set
/// `net_redirect::is_local_destination` never refuses.
fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
    }
}

/// A host the Node shim leaves alone as local: an IP literal [`is_local_ip`]
/// accepts, or `localhost` (Node's default host).
fn is_local_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(is_local_ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_count_and_local_connects_are_not_violations() {
        let native = concat!(
            r#"{"event":"connect","pid":1,"requested":"172.66.0.243:443","redirected":"127.0.0.1:4000","result":"redirect"}"#,
            "\n",
            r#"{"event":"connect","pid":1,"requested":"127.0.0.1:5000","redirected":null,"result":"no-match"}"#,
            "\n",
            r#"{"event":"connect","pid":2,"requested":"[::1]:5000","redirected":null,"result":"no-rules"}"#,
            "\n",
            r#"{"event":"passthrough-rewrite-decision","pid":3,"allowed":true}"#,
            "\nnot json\n",
        );
        let node = concat!(
            r#"{"event":"loaded","pid":7,"redirects":[],"failClosed":true}"#,
            "\n",
            r#"{"event":"net.connect","host":"api2.cursor.sh","port":443,"redirected":true,"target":{"host":"127.0.0.1","port":4000}}"#,
            "\n",
            r#"{"event":"tls.connect","host":"api2.cursor.sh","port":443,"redirected":true,"target":{"host":"127.0.0.1","port":4000}}"#,
            "\n",
            r#"{"event":"net.connect","host":"127.0.0.1","port":4000,"redirected":false}"#,
            "\n",
            // Not redirected at the TLS layer: judged by the net.connect after it.
            r#"{"event":"tls.connect","host":"example.test","port":443,"redirected":false}"#,
            "\n",
            r#"{"event":"net.connect","host":"localhost","port":5000,"redirected":false}"#,
            "\n",
        );
        assert_eq!(
            connect_evidence(native, node),
            ConnectEvidence {
                redirected: 3,
                ..ConnectEvidence::default()
            }
        );
    }

    #[test]
    fn refused_and_uncovered_connects_are_violations() {
        let refused = r#"{"event":"connect","pid":1,"requested":"160.79.104.10:443","redirected":null,"result":"refused"}"#;
        let uncovered = r#"{"event":"connect","pid":1,"requested":"[2001:db8::1]:443","redirected":null,"result":"no-match"}"#;
        let unparsable = r#"{"event":"connect","pid":1,"requested":"bogus","redirected":null,"result":"no-rules"}"#;
        let node_refused =
            r#"{"event":"net.connect","host":"api.anthropic.com","port":443,"refused":true}"#;
        let node_uncovered =
            r#"{"event":"net.connect","host":"192.0.2.10","port":443,"redirected":false}"#;
        let evidence = connect_evidence(
            &[refused, uncovered, unparsable].join("\n"),
            &[node_refused, node_uncovered].join("\n"),
        );
        assert_eq!(evidence.redirected, 0);
        assert_eq!(
            evidence.violations,
            vec![refused, uncovered, unparsable, node_refused, node_uncovered]
        );
    }

    #[test]
    fn an_unreadable_connect_entry_is_a_violation() {
        // Two writers interleaved inside one line.
        let garbled = r#"{"event":"connect","pid":{"event":"connect","requested":"127.0"#;
        let node_garbled = r#"{"event":"tls.connect","host":"api2.cur"#;
        let evidence = connect_evidence(
            &[garbled, r#"{"event":"passthrough-x","pid":1"#].join("\n"),
            node_garbled,
        );
        assert_eq!(evidence.violations, vec![garbled, node_garbled]);
    }

    #[test]
    fn empty_logs_show_nothing() {
        assert_eq!(connect_evidence("", ""), ConnectEvidence::default());
    }
}
