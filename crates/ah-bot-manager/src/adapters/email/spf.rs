// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SPF lookup recorder (RFC 7208).
//!
//! M1 SCOPE: this module ONLY records the SPF TXT-record outcome for
//! a sender domain — it does NOT enforce any policy.  M3's DMARC
//! enforcement consumes the recorded result.  The dispatcher writes
//! the recorded result into the per-delivery audit metadata; agents
//! can read it but the M1 dispatch path treats SPF as informational
//! only.

use std::sync::Arc;

use trust_dns_resolver::TokioAsyncResolver;
use trust_dns_resolver::error::ResolveErrorKind;

/// Outcome of a single SPF lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpfResult {
    /// The domain published an SPF record (v=spf1 ...) and the lookup
    /// returned its raw TXT-record content.  M1 does not parse the
    /// mechanism list; M3 will.
    Found(SpfRecord),
    /// The domain has no SPF record.  Per RFC 7208 §4.7 this maps to
    /// `none` and DMARC's `policy_evaluated.spf` becomes `none`.
    None,
    /// DNS lookup failed (NXDOMAIN, transport error, ...).
    LookupFailed(String),
}

/// SPF record carrier — the raw `v=spf1 ...` string.  M3 will swap
/// this for a parsed mechanism list when DMARC enforcement lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpfRecord {
    /// `v=spf1 ...` payload.
    pub raw: String,
}

impl SpfRecord {
    /// True when the record carries the canonical SPF v1 marker.
    pub fn is_spf_v1(&self) -> bool {
        self.raw.trim_start().to_ascii_lowercase().starts_with("v=spf1")
    }
}

/// Look up the SPF record for `domain` using the provided async DNS
/// resolver.  Returns [`SpfResult::Found`] when at least one TXT
/// record begins with `v=spf1`; [`SpfResult::None`] otherwise.
pub async fn lookup_spf(domain: &str, resolver: Arc<TokioAsyncResolver>) -> SpfResult {
    let lookup = match resolver.txt_lookup(domain).await {
        Ok(l) => l,
        Err(err) => {
            return match err.kind() {
                ResolveErrorKind::NoRecordsFound { .. } => SpfResult::None,
                _ => SpfResult::LookupFailed(err.to_string()),
            };
        }
    };
    for txt in lookup.iter() {
        let mut joined = String::new();
        for data in txt.iter() {
            joined.push_str(&String::from_utf8_lossy(data));
        }
        if joined.trim_start().to_ascii_lowercase().starts_with("v=spf1") {
            return SpfResult::Found(SpfRecord { raw: joined });
        }
    }
    SpfResult::None
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn spf_record_is_v1() {
        let r = SpfRecord {
            raw: "v=spf1 ip4:192.0.2.0/24 -all".to_string(),
        };
        assert!(r.is_spf_v1());
        let not_spf = SpfRecord {
            raw: "google-site-verification=abc".to_string(),
        };
        assert!(!not_spf.is_spf_v1());
    }

    use std::collections::HashMap;
    use std::net::SocketAddr;

    use trust_dns_resolver::config::{NameServerConfig, Protocol, ResolverConfig, ResolverOpts};
    use trust_dns_resolver::proto::op::{Message, MessageType, ResponseCode};
    use trust_dns_resolver::proto::rr::rdata::TXT;
    use trust_dns_resolver::proto::rr::{RData, Record};
    use trust_dns_resolver::proto::serialize::binary::{BinDecodable, BinEncodable};

    /// A DNS server on a loopback UDP port that answers each TXT query from
    /// `zone`: a name it lists gets its TXT records (each a list of
    /// character-strings, as one record carries them), any other name
    /// `NXDOMAIN`. It serves until the test's runtime ends.
    async fn fixture_dns_server(zone: HashMap<&'static str, Vec<Vec<&'static str>>>) -> SocketAddr {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.expect("bind");
        let addr = socket.local_addr().expect("local addr");
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
                    return;
                };
                let Ok(query) = Message::from_bytes(&buf[..len]) else {
                    continue;
                };
                let mut response = Message::new();
                response
                    .set_id(query.id())
                    .set_message_type(MessageType::Response)
                    .set_op_code(query.op_code())
                    .set_recursion_desired(query.recursion_desired())
                    .set_recursion_available(true);
                for question in query.queries() {
                    response.add_query(question.clone());
                    let name = question.name().to_ascii().to_ascii_lowercase();
                    match zone.get(name.trim_end_matches('.')) {
                        Some(records) => {
                            for strings in records {
                                let txt =
                                    TXT::new(strings.iter().map(|s| (*s).to_string()).collect());
                                response.add_answer(Record::from_rdata(
                                    question.name().clone(),
                                    60,
                                    RData::TXT(txt),
                                ));
                            }
                        }
                        None => {
                            response.set_response_code(ResponseCode::NXDomain);
                        }
                    }
                }
                if let Ok(bytes) = response.to_bytes() {
                    let _ = socket.send_to(&bytes, peer).await;
                }
            }
        });
        addr
    }

    /// A resolver that asks only the server at `addr`, once per query, and
    /// caches nothing.
    fn resolver_for(addr: SocketAddr) -> Arc<TokioAsyncResolver> {
        let mut config = ResolverConfig::new();
        config.add_name_server(NameServerConfig::new(addr, Protocol::Udp));
        let mut opts = ResolverOpts::default();
        opts.attempts = 1;
        opts.cache_size = 0;
        opts.use_hosts_file = false;
        Arc::new(TokioAsyncResolver::tokio(config, opts))
    }

    /// `lookup_spf` finds the domain's SPF record among its TXT records: the
    /// one beginning with `v=spf1` (case-insensitively, after leading
    /// whitespace), its character-strings joined without separators as
    /// RFC 7208 §3.3 requires. TXT records that are not SPF records are
    /// skipped, and a domain without any SPF record is `None`, as is a domain
    /// that does not exist (`NXDOMAIN`, RFC 7208 §4.3) — neither is a failed
    /// lookup.
    ///
    /// Falsifying mutation: `lookup_spf` without its `NoRecordsFound` arm —
    /// the nonexistent domain is `LookupFailed`.
    #[tokio::test]
    async fn lookup_spf_reads_the_spf_record_and_reports_its_absence_as_none() {
        let zone = HashMap::from([
            (
                "example.com",
                vec![
                    vec!["google-site-verification=abc"],
                    vec!["v=spf1 ip4:192.0.2.0/24", " include:_spf.example.net -all"],
                ],
            ),
            ("mixed-case.example", vec![vec!["  V=SPF1 mx ~all"]]),
            (
                "no-spf.example",
                vec![vec!["v=DMARC1; p=reject"], vec!["verification v=spf1 -all"]],
            ),
        ]);
        let resolver = resolver_for(fixture_dns_server(zone).await);

        assert_eq!(
            lookup_spf("example.com", Arc::clone(&resolver)).await,
            SpfResult::Found(SpfRecord {
                raw: "v=spf1 ip4:192.0.2.0/24 include:_spf.example.net -all".to_string()
            })
        );
        match lookup_spf("mixed-case.example", Arc::clone(&resolver)).await {
            SpfResult::Found(record) => {
                assert_eq!(record.raw, "  V=SPF1 mx ~all", "kept as published");
                assert!(record.is_spf_v1());
            }
            other => panic!("the record is an SPF record: {other:?}"),
        }
        assert_eq!(
            lookup_spf("no-spf.example", Arc::clone(&resolver)).await,
            SpfResult::None,
            "TXT records, none of them SPF"
        );
        assert_eq!(
            lookup_spf("nonexistent.example", Arc::clone(&resolver)).await,
            SpfResult::None,
            "NXDOMAIN is the absence of a record, not a failed lookup"
        );
    }
}
