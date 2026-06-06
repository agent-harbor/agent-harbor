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
}
