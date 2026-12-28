// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub link as every endpoint reads it (`specs/Voice-Apps.md` § "Pairing
//! and signed requests", "The hub's certificate"): three forms are accepted,
//! and everything else is refused with what is missing. Pure text; no mocks.

use ah_voice_endpoint::hub_link::{HubLink, HubLinkError, HubTrust};

const FP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[track_caller]
fn accepts(link: &str, base: &str, trust: HubTrust) {
    let read = HubLink::parse(link).unwrap_or_else(|e| panic!("{link}: {e}"));
    assert_eq!(read.base(), base, "{link}");
    assert_eq!(read.trust(), &trust, "{link}");
    // Written out, it is a link that means the same.
    assert_eq!(read.to_string().parse::<HubLink>(), Ok(read), "{link}");
}

#[track_caller]
fn refuses(links: &[String], why: HubLinkError) {
    for link in links {
        assert_eq!(HubLink::parse(link), Err(why.clone()), "{link:?}");
    }
}

fn texts(links: &[&str]) -> Vec<String> {
    links.iter().map(|link| link.to_string()).collect()
}

#[test]
fn a_hub_with_its_own_ca_is_named_with_the_fingerprint() {
    for (address, base) in [
        ("https://hub.example", "https://hub.example"),
        ("https://hub.example:8443", "https://hub.example:8443"),
        ("https://Hub.Example", "https://hub.example"),
        ("https://hub", "https://hub"),
        ("https://192.0.2.7:8443", "https://192.0.2.7:8443"),
        ("https://[2001:DB8::7]", "https://[2001:db8::7]"),
        ("https://[2001:db8::7]:8443", "https://[2001:db8::7]:8443"),
        ("https://127.0.0.1:8443", "https://127.0.0.1:8443"),
    ] {
        let fingerprint = FP.to_string();
        accepts(
            &format!("{address}#fp={FP}"),
            base,
            HubTrust::OwnCa { fingerprint },
        );
    }
    accepts(
        &format!("  https://hub.example#fp={FP}\n"),
        "https://hub.example",
        HubTrust::OwnCa {
            fingerprint: FP.to_string(),
        },
    );
}

#[test]
fn a_hub_with_a_public_certificate_is_named_by_dns_name() {
    accepts(
        "https://hub.example#public",
        "https://hub.example",
        HubTrust::PublicRoots,
    );
    accepts(
        "https://hub.example:8443#public",
        "https://hub.example:8443",
        HubTrust::PublicRoots,
    );
    refuses(
        &texts(&[
            "https://192.0.2.7#public",
            "https://192.0.2.7:8443#public",
            "https://[2001:db8::7]#public",
        ]),
        HubLinkError::PublicNeedsName,
    );
}

#[test]
fn only_a_loopback_address_goes_without_https_and_without_a_mark() {
    for base in [
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "http://127.8.9.1:8080",
        "http://[::1]:8080",
    ] {
        accepts(base, base, HubTrust::Loopback);
    }
    let marked = format!("http://127.0.0.1:8080#fp={FP}");
    let elsewhere = format!("http://hub.example#fp={FP}");
    refuses(&[marked, elsewhere], HubLinkError::PlainHttp);
    refuses(
        &texts(&[
            "http://127.0.0.1#public",
            "http://127.0.0.1#",
            "http://hub.example:8080",
            "http://192.0.2.7",
            "http://[2001:db8::7]",
            // A name is not an address: what it leads to is up to a resolver.
            "http://localhost:8080",
            "http://127.0.0.1.example",
        ]),
        HubLinkError::PlainHttp,
    );
}

#[test]
fn a_link_without_a_mark_is_refused() {
    refuses(
        &texts(&[
            "https://hub.example",
            "https://hub.example:8443",
            "https://127.0.0.1:8443",
        ]),
        HubLinkError::NoMark,
    );
}

#[test]
fn a_mark_of_any_other_form_is_refused() {
    let mut marks = texts(&[
        "", "fp", "fp=", "Public", "public ", "public,", "publicly", "sha256",
    ]);
    marks.extend([
        FP.to_string(),
        format!("fp={}", FP.to_uppercase()),
        format!("fp={}", &FP[1..]),
        format!("fp={FP}0"),
        format!("fp=g{}", &FP[1..]),
        format!("fp=sha256:{FP}"),
        format!("FP={FP}"),
        format!("fp= {FP}"),
        format!("fp={FP}#public"),
        format!("public#fp={FP}"),
        format!("fp={FP}&public"),
    ]);
    let links: Vec<String> =
        marks.iter().map(|mark| format!("https://hub.example#{mark}.")).collect();
    refuses(&links, HubLinkError::BadMark);
    // Without the dot, but for the one mark whose trailing space is trimmed.
    let links: Vec<String> = marks
        .iter()
        .filter(|mark| *mark != "public ")
        .map(|mark| format!("https://hub.example#{mark}"))
        .collect();
    refuses(&links, HubLinkError::BadMark);
}

/// Nothing but a host and a port: what an HTTP client might read otherwise
/// than this module is refused.
#[test]
fn an_address_with_anything_else_in_it_is_refused() {
    let links: Vec<String> = [
        "",
        "hub.example",
        "HTTPS://hub.example",
        "ftp://hub.example",
        "https:hub.example",
        "https://",
        "https:///hub.example",
        "https://hub.example/",
        "https://hub.example/path",
        "https://hub.example?query",
        "https://user@hub.example",
        "https://hub.example\\@other.example",
        "https://hub .example",
        "https://hub\t.example",
        "https://hub%2eexample",
        "https://hüb.example",
        "https://hub_1.example",
        "https://.example",
        "https://hub..example",
        "https://hub.example.",
        "https://-hub.example",
        "https://hub-.example",
        "https://hub.example:",
        "https://hub.example:0",
        "https://hub.example:0443",
        "https://hub.example:+443",
        "https://hub.example:65536",
        "https://hub.example:https",
        "https://hub.example:443:443",
        "https://2001:db8::7",
        "https://[2001:db8::7",
        "https://[2001:db8::7]8443",
        "https://[2001:db8::7%25eth0]",
        "https://[hub.example]",
        // IPv4 addresses in other notations.
        "https://127.1",
        "https://2130706433",
        "https://0x7f000001",
        "https://0177.0.0.1",
        "https://192.0.2.256",
        "https://hub.0x7F",
    ]
    .iter()
    .flat_map(|address| [format!("{address}#fp={FP}"), format!("{address}#public")])
    .collect();
    refuses(&links, HubLinkError::Address);
    let label = "a".repeat(64);
    let long = "a.".repeat(127) + "example";
    refuses(
        &[
            format!("https://{label}.example#public"),
            format!("https://{long}#public"),
        ],
        HubLinkError::Address,
    );
}

#[test]
fn a_refusal_says_what_is_missing() {
    for (link, says) in [
        ("https://hub.example", "#fp="),
        ("https://hub.example#fp=1", "64"),
        ("https://192.0.2.7#public", "DNS name"),
        ("http://hub.example", "https://"),
        ("hub.example", "https://"),
    ] {
        let error = HubLink::parse(link).expect_err(link).to_string();
        assert!(error.contains(says), "{link}: {error}");
    }
}
