// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub link: the one string an endpoint is given to find its hub and to
//! recognise it (`specs/Voice-Apps.md` § "Pairing and signed requests", "The
//! hub's certificate").
//!
//! - `https://<host>[:<port>]#fp=<sha256>`: the hub has a CA of its own, and
//!   this is that CA's SHA-256 SPKI fingerprint.
//! - `https://<host>[:<port>]#public`: the hub's certificate is a publicly
//!   trusted one for this DNS name.
//! - `http://<loopback address>[:<port>]`: the hub is on the endpoint's own
//!   machine. The only link without a mark.
//!
//! Everything else is refused before the first request, and the refusal says
//! what is missing. The grammar is a small part of a URL's, so that every HTTP
//! client reads the address as this module does: no user name, path or query,
//! an IPv4 address only as four decimal numbers, and names in ASCII.
//!
//! This module only reads the link. The endpoint verifies the hub's
//! certificate as [`HubTrust`] says, on every connection, with its own HTTP
//! client.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Length of a SHA-256 in hexadecimal.
const FINGERPRINT_LEN: usize = 64;

/// How the endpoint recognises its hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubTrust {
    /// Against the CA with this SHA-256 SPKI fingerprint (64 lower-case
    /// hexadecimal digits) alone, for the address in the link, whatever the
    /// device's own store trusts.
    OwnCa { fingerprint: String },
    /// Against a list of public roots built into the endpoint, never the
    /// device's own store. An endpoint without such a list refuses the link.
    PublicRoots,
    /// Plain http to the endpoint's own machine: there is nothing to verify.
    Loopback,
}

/// Where the hub is, and how to recognise it. Written out ([`fmt::Display`])
/// it is the link again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubLink {
    base: String,
    trust: HubTrust,
}

/// Why a hub link is refused, for the person who gave it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HubLinkError {
    #[error(
        "the hub link does not say how to recognise the hub: it must end with #fp=<fingerprint> \
         or #public; copy the whole link from \"Add a device\""
    )]
    NoMark,
    #[error(
        "the hub link must end with #public, or with #fp= and exactly 64 lower-case hexadecimal \
         digits; copy it again from \"Add a device\""
    )]
    BadMark,
    #[error("a hub link with #public needs the hub's DNS name, not an IP address")]
    PublicNeedsName,
    #[error(
        "plain http is only for a hub on this machine, given by its loopback address \
         (http://127.0.0.1:<port>), without a mark; any other hub link starts with https://"
    )]
    PlainHttp,
    #[error(
        "the hub link must be https://, the hub's name or address, an optional port, and the \
         mark, with nothing else in it"
    )]
    Address,
}

enum Host {
    Name(String),
    Ip(IpAddr),
}

impl HubLink {
    /// Read a link. White space around it, from copying, is ignored.
    pub fn parse(link: &str) -> Result<Self, HubLinkError> {
        let link = link.trim();
        let (address, mark) = match link.split_once('#') {
            Some((address, mark)) => (address, Some(mark)),
            None => (link, None),
        };
        if let Some(authority) = address.strip_prefix("http://") {
            let (host, port) = split_authority(authority)?;
            return match host {
                Host::Ip(ip) if ip.is_loopback() && mark.is_none() => Ok(Self {
                    base: base("http", &host, port),
                    trust: HubTrust::Loopback,
                }),
                _ => Err(HubLinkError::PlainHttp),
            };
        }
        let authority = address.strip_prefix("https://").ok_or(HubLinkError::Address)?;
        let (host, port) = split_authority(authority)?;
        let mark = mark.ok_or(HubLinkError::NoMark)?;
        let trust = if mark == "public" {
            if matches!(host, Host::Ip(_)) {
                return Err(HubLinkError::PublicNeedsName);
            }
            HubTrust::PublicRoots
        } else {
            HubTrust::OwnCa {
                fingerprint: mark
                    .strip_prefix("fp=")
                    .filter(|text| is_fingerprint(text))
                    .ok_or(HubLinkError::BadMark)?
                    .to_string(),
            }
        };
        Ok(Self {
            base: base("https", &host, port),
            trust,
        })
    }

    /// The hub's address without the mark or a trailing slash, to put a path
    /// after.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// How to recognise the hub.
    pub fn trust(&self) -> &HubTrust {
        &self.trust
    }
}

impl FromStr for HubLink {
    type Err = HubLinkError;

    fn from_str(link: &str) -> Result<Self, HubLinkError> {
        Self::parse(link)
    }
}

impl fmt::Display for HubLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.base)?;
        match &self.trust {
            HubTrust::OwnCa { fingerprint } => write!(f, "#fp={fingerprint}"),
            HubTrust::PublicRoots => f.write_str("#public"),
            HubTrust::Loopback => Ok(()),
        }
    }
}

fn base(scheme: &str, host: &Host, port: Option<u16>) -> String {
    let host = match host {
        Host::Name(name) => name.clone(),
        Host::Ip(IpAddr::V4(ip)) => ip.to_string(),
        Host::Ip(IpAddr::V6(ip)) => format!("[{ip}]"),
    };
    match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    }
}

fn is_fingerprint(text: &str) -> bool {
    text.len() == FINGERPRINT_LEN && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<host>[:<port>]`, an IPv6 address in brackets.
fn split_authority(authority: &str) -> Result<(Host, Option<u16>), HubLinkError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (ip, rest) = rest.split_once(']').ok_or(HubLinkError::Address)?;
        let ip = Ipv6Addr::from_str(ip).map_err(|_| HubLinkError::Address)?;
        let port = match rest {
            "" => None,
            _ => Some(port(rest.strip_prefix(':').ok_or(HubLinkError::Address)?)?),
        };
        return Ok((Host::Ip(ip.into()), port));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, digits)) => (host, Some(port(digits)?)),
        None => (authority, None),
    };
    Ok((name_or_ipv4(host)?, port))
}

fn port(digits: &str) -> Result<u16, HubLinkError> {
    let canonical = digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0');
    digits.parse().ok().filter(|_| canonical).ok_or(HubLinkError::Address)
}

/// A DNS name, lower-cased, or an IPv4 address.
fn name_or_ipv4(host: &str) -> Result<Host, HubLinkError> {
    if let Ok(ip) = Ipv4Addr::from_str(host) {
        return Ok(Host::Ip(ip.into()));
    }
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    // An HTTP client reads a host whose last label is a number as an IPv4
    // address in another notation: `127.1`, `2130706433`, `0x7f.1`
    // (<https://url.spec.whatwg.org/#ends-in-a-number-checker>).
    let last = host.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    let is_number = last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
    if host.len() > 253 || is_number || !host.split('.').all(label) {
        return Err(HubLinkError::Address);
    }
    Ok(Host::Name(host.to_ascii_lowercase()))
}
