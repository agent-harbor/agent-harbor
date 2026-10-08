// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore Canonicality nosniff swbn webbundle webpackage WICG wpack

//! The Web Bundle (`b2`) the executor ships in, written **canonically** so the
//! release rebuilds byte-identically.
//!
//! # The format, and where each constant comes from
//!
//! `draft-ietf-wpack-bundled-responses`, version `b2`. The byte-level
//! constants below are not transcribed from prose — prose is where an off-by-one
//! hides — they are taken from the **reference implementation**
//! (`WICG/webpackage`, `go/bundle/version/version.go`), which spells the magic
//! as the CBOR encoding it actually is:
//!
//! ```text
//!   HeaderMagicBytesB2  = 85 48 f0 9f 8c 90 f0 9f 93 a6
//!                         ^^ an array of FIVE items (b1 was six: it carried a
//!                            primary-url in the header)
//!                            ^^ a byte string of eight bytes
//!                               ^^^^^^^^^^^^^^^^^^^^^^^ 🌐📦 in UTF-8
//!   VersionMagicBytesB2 = 44 62 32 00 00      a 4-byte string, ASCII "b2\0\0"
//! ```
//!
//! and the five top-level items are therefore
//! `[magic, version, section-lengths, sections, length]`.
//!
//! The decisive arbiter is neither the prose nor the Go: it is **Chromium**,
//! which either installs the result or does not. Its own refusal strings name
//! the same facts — *"Bundle format version is 'b1' which is no longer
//! supported. Currently supported version is: 'b2'"* — and
//! `tests/tpwi_m24_chromium_iwa.rs` drives a real browser at the bytes this
//! module produces.
//!
//! # Canonicality is a deliverable, not hygiene
//!
//! *"the released .swbn rebuilds byte-identically"* is a named test, so every
//! degree of freedom the format allows has to be removed here rather than left
//! to an input ordering:
//!
//! * resources are sorted into **CBOR canonical key order** — shorter URL
//!   first, then byte-wise — before anything is written, so the index map's key
//!   order and the responses' offsets are functions of the *set* of resources
//!   rather than of the order a caller happened to push them. Canonical rather
//!   than plain lexical because the index is a CBOR map and Chromium enforces
//!   the rule; see [`sort_canonically`], which records the refusal that found
//!   it;
//! * each response's headers go through the same comparator, so two callers who
//!   built the same header set in different orders produce the same bytes;
//! * every CBOR item uses the shortest definite-length head
//!   ([`crate::cbor`]), so there is one spelling of every length.
//!
//! What is *not* canonicalised is the content of a resource. A build that
//! produces different bytes for `/index.html` is a different build, and that is
//! the reproducible-build claim's job rather than this module's.

use std::collections::BTreeMap;

use crate::cbor;

/// `85 48` + 🌐📦: a five-item array whose first item is an eight-byte string.
pub const HEADER_MAGIC_B2: [u8; 10] = [0x85, 0x48, 0xf0, 0x9f, 0x8c, 0x90, 0xf0, 0x9f, 0x93, 0xa6];

/// `44` + `b2\0\0`: a four-byte string holding the version.
pub const VERSION_MAGIC_B2: [u8; 5] = [0x44, 0x62, 0x32, 0x00, 0x00];

/// The fixed size of the bundle's trailing footer: a CBOR byte-string head
/// (`0x48`) plus eight big-endian length bytes.
pub const FOOTER_LEN: usize = 9;

/// The `:status` pseudo-header. Chromium accepts exactly one status in a
/// bundle, and says so: *"The response has an unsupported HTTP status code: %d
/// (only status code %d is allowed)"*.
pub const STATUS_PSEUDO_HEADER: &str = ":status";

/// The only HTTP status a bundled response may carry.
pub const ONLY_PERMITTED_STATUS: u16 = 200;

/// Why a bundle could not be built.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BundleError {
    /// A bundle with no resources.
    ///
    /// Refused rather than emitted: an empty bundle has no start URL, so it is
    /// an app with no entry point, and Chromium's installability check would
    /// refuse it later with a less useful message.
    #[error("a web bundle needs at least one resource")]
    NoResources,
    /// Two resources at the same URL.
    ///
    /// `b2` dropped variants, so one URL is one response — the reference
    /// implementation refuses the same thing in the same words: *"This
    /// WebBundle version 'b2' does not support variants, so we cannot have
    /// multiple resources per URL."* Refused rather than last-wins, because
    /// last-wins would make the output depend on insertion order and the
    /// byte-identical rebuild is the deliverable.
    #[error("`{url}` appears twice; one URL is one response in a `b2` bundle")]
    DuplicateUrl {
        /// The repeated URL.
        url: String,
    },
    /// A status other than [`ONLY_PERMITTED_STATUS`].
    #[error("a bundled response must carry status {ONLY_PERMITTED_STATUS}, not {status}")]
    UnsupportedStatus {
        /// What was asked for.
        status: u16,
    },
    /// A header name that is not a lowercase HTTP field name.
    ///
    /// Bundled headers are lowercase by the format's rule, and a mixed-case
    /// name would be a second spelling of the same header.
    #[error("`{name}` is not a lowercase HTTP header name")]
    HeaderNameNotLowercase {
        /// The name.
        name: String,
    },
}

/// One resource in the bundle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BundledResource {
    url: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl BundledResource {
    /// A resource at `url` with `content_type` and `body`.
    ///
    /// # Errors
    ///
    /// [`BundleError::HeaderNameNotLowercase`] via [`Self::with_header`] for an
    /// extra header whose name is not lowercase.
    pub fn new(url: impl Into<String>, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), content_type.to_string());
        Self {
            url: url.into(),
            headers,
            body: body.into(),
        }
    }

    /// Add a header.
    ///
    /// # Errors
    ///
    /// [`BundleError::HeaderNameNotLowercase`] when `name` is not lowercase.
    pub fn with_header(
        mut self,
        name: &str,
        value: impl Into<String>,
    ) -> Result<Self, BundleError> {
        if name.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(BundleError::HeaderNameNotLowercase {
                name: name.to_string(),
            });
        }
        self.headers.insert(name.to_string(), value.into());
        Ok(self)
    }

    /// The URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The response's header block, as the format carries it: a CBOR map of
    /// byte-string keys to byte-string values, in **CBOR canonical key order**.
    fn header_cbor(&self) -> Vec<u8> {
        let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(1 + self.headers.len());
        let status = ONLY_PERMITTED_STATUS.to_string();
        pairs.push((STATUS_PSEUDO_HEADER.as_bytes(), status.as_bytes()));
        for (name, value) in &self.headers {
            pairs.push((name.as_bytes(), value.as_bytes()));
        }
        sort_canonically(&mut pairs);
        let mut out = Vec::new();
        cbor::write_map_header(&mut out, pairs.len() as u64);
        for (name, value) in pairs {
            cbor::write_bytes(&mut out, name);
            cbor::write_bytes(&mut out, value);
        }
        out
    }
}

/// Sort map entries into **CBOR canonical key order**: shorter keys first, then
/// byte-wise.
///
/// # This was wrong, and the browser is what said so
///
/// The first version of this module wrote both maps in plain lexical key order,
/// which is what a `BTreeMap` gives and what reads like "sorted". Chromium
/// refused the bundle and quoted the rule:
///
/// ```text
/// Isolated Web App command line installation failed: Failed to parse metadata:
///   Error parsing section contents as CBOR: Map keys must be strictly
///   monotonically increasing based on byte length and then by byte-wise
///   lexical order.
/// ```
///
/// The two orders differ exactly when a shorter key sorts after a longer one,
/// which the executor's own resource set does:
/// `/.well-known/manifest.webmanifest` (33 bytes) precedes `/index.html` (11)
/// lexically and follows it canonically. So the defect was **invisible to every
/// in-crate arbiter** — RFC 8949 Appendix A publishes no multi-key map whose two
/// orders disagree, this crate's reader does not enforce map ordering, and the
/// writer and the reader agreed with each other perfectly.
///
/// That is the second defect in this crate that only the browser could find, and
/// both have the same shape: a self-consistent pair of functions sharing a wrong
/// decision. [`crate::swbn::INTEGRITY_BLOCK_VERSION_V2`] was the first.
///
/// `sort_unstable_by` is safe here because the keys of a CBOR map are distinct:
/// a map with two equal keys is malformed, and the builder refuses a duplicate
/// URL for exactly that reason.
fn sort_canonically(pairs: &mut [(&[u8], &[u8])]) {
    pairs.sort_unstable_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
}

/// Whether `keys` is in CBOR canonical order — **strictly** increasing, so a
/// duplicate key is not canonical either.
///
/// Exposed so a test can assert the property over the bytes it read back,
/// rather than asserting that the writer called the sorter. A writer that
/// called it and then appended one more pair would pass the second check and
/// fail this one.
pub fn is_canonical_key_order(keys: &[&[u8]]) -> bool {
    keys.windows(2).all(|pair| {
        let (a, b) = (pair[0], pair[1]);
        a.len() < b.len() || (a.len() == b.len() && a < b)
    })
}

/// A `b2` Web Bundle under construction.
#[derive(Clone, Debug, Default)]
pub struct WebBundleBuilder {
    resources: Vec<BundledResource>,
}

impl WebBundleBuilder {
    /// An empty builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a resource.
    pub fn push(&mut self, resource: BundledResource) -> &mut Self {
        self.resources.push(resource);
        self
    }

    /// How many resources are staged.
    pub fn len(&self) -> usize {
        self.resources.len()
    }

    /// Whether nothing is staged.
    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }

    /// Serialize the bundle.
    ///
    /// # Errors
    ///
    /// [`BundleError::NoResources`] and [`BundleError::DuplicateUrl`].
    pub fn build(&self) -> Result<Vec<u8>, BundleError> {
        if self.resources.is_empty() {
            return Err(BundleError::NoResources);
        }
        // Sort first, and detect duplicates on the sorted list rather than with
        // a set: the sorted order is what the output depends on, so the check
        // and the serialization read the same sequence.
        //
        // **CBOR canonical** order (length then byte-wise), not plain lexical:
        // the index is a CBOR map and Chromium enforces the rule. See
        // `sort_canonically`. One order is used for both the index map's keys
        // and the responses array, so there is one definition of "the order"
        // rather than two that could disagree.
        let mut sorted: Vec<&BundledResource> = self.resources.iter().collect();
        sorted.sort_by(|a, b| a.url.len().cmp(&b.url.len()).then_with(|| a.url.cmp(&b.url)));
        for pair in sorted.windows(2) {
            if pair[0].url == pair[1].url {
                return Err(BundleError::DuplicateUrl {
                    url: pair[0].url.clone(),
                });
            }
        }

        // The responses section, and the (offset, length) of each response
        // *within that section's bytes* — an offset of 0 is the head of the
        // CBOR responses array itself, which is why the array header is written
        // before the first offset is taken.
        let mut responses = Vec::new();
        cbor::write_array_header(&mut responses, sorted.len() as u64);
        let mut locations: Vec<(u64, u64)> = Vec::with_capacity(sorted.len());
        for resource in &sorted {
            let offset = responses.len() as u64;
            cbor::write_array_header(&mut responses, 2);
            cbor::write_bytes(&mut responses, &resource.header_cbor());
            cbor::write_bytes(&mut responses, &resource.body);
            locations.push((offset, responses.len() as u64 - offset));
        }

        // The index section: url => [offset, length].
        let mut index = Vec::new();
        cbor::write_map_header(&mut index, sorted.len() as u64);
        for (resource, (offset, length)) in sorted.iter().zip(&locations) {
            cbor::write_text(&mut index, &resource.url);
            cbor::write_array_header(&mut index, 2);
            cbor::write_uint(&mut index, *offset);
            cbor::write_uint(&mut index, *length);
        }

        // `responses` must be the last section.
        let sections: [(&str, &[u8]); 2] = [("index", &index), ("responses", &responses)];

        let mut section_lengths = Vec::new();
        cbor::write_array_header(&mut section_lengths, (sections.len() * 2) as u64);
        for (name, bytes) in &sections {
            cbor::write_text(&mut section_lengths, name);
            cbor::write_uint(&mut section_lengths, bytes.len() as u64);
        }

        let mut out = Vec::new();
        out.extend_from_slice(&HEADER_MAGIC_B2);
        out.extend_from_slice(&VERSION_MAGIC_B2);
        cbor::write_bytes(&mut out, &section_lengths);
        cbor::write_array_header(&mut out, sections.len() as u64);
        for (_, bytes) in &sections {
            out.extend_from_slice(bytes);
        }
        // The footer is a byte string of eight bytes holding the length of the
        // **whole** bundle, footer included — so the value is computed from the
        // length so far plus the footer's own fixed size rather than measured
        // after the fact, which would be a chicken-and-egg.
        let total = (out.len() + FOOTER_LEN) as u64;
        cbor::write_bytes(&mut out, &total.to_be_bytes());
        debug_assert_eq!(
            out.len() as u64,
            total,
            "the footer must describe the bundle"
        );
        Ok(out)
    }
}

/// Read back the top-level structure of a `b2` bundle and report the total
/// length its footer declares.
///
/// Not a general decoder — there is no need for one here and a general decoder
/// is where the recursion would be. It exists so the writer is checked by
/// something that reads the *bytes* rather than by a round trip through the
/// writer's own data structures, and so a test can assert that the footer
/// describes the file rather than trusting a `debug_assert`.
///
/// # Errors
///
/// [`crate::cbor::CborError`] for anything that is not the expected shape.
pub fn footer_declared_length(bundle: &[u8]) -> Result<u64, crate::cbor::CborError> {
    let mut reader =
        crate::cbor::CborReader::new(&bundle[bundle.len().saturating_sub(FOOTER_LEN)..]);
    let bytes = reader.read_bytes()?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(bytes);
    Ok(u64::from_be_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executor_bundle() -> WebBundleBuilder {
        let mut builder = WebBundleBuilder::new();
        builder.push(BundledResource::new(
            "/index.html",
            "text/html;charset=utf-8",
            b"<!doctype html><title>ah byos executor</title>".to_vec(),
        ));
        builder.push(BundledResource::new(
            "/.well-known/manifest.webmanifest",
            "application/manifest+json",
            br#"{"name":"ah","start_url":"/index.html"}"#.to_vec(),
        ));
        builder
    }

    /// The header bytes are the reference implementation's, pinned field by
    /// field rather than as one opaque blob — so a wrong array arity and a
    /// wrong magic are two different failures.
    #[test]
    fn the_b2_header_is_the_reference_implementations() {
        // Five items, because `b2` dropped the primary-url the six-item `b1`
        // header carried. `0x85` is CBOR for "array of 5".
        assert_eq!(HEADER_MAGIC_B2[0], 0x85);
        // A byte string of eight bytes.
        assert_eq!(HEADER_MAGIC_B2[1], 0x48);
        // 🌐📦 in UTF-8.
        assert_eq!(&HEADER_MAGIC_B2[2..], "\u{1F310}\u{1F4E6}".as_bytes());
        // A byte string of four bytes, ASCII "b2" then two zeros.
        assert_eq!(VERSION_MAGIC_B2[0], 0x44);
        assert_eq!(&VERSION_MAGIC_B2[1..], b"b2\0\0");
        // And the bundle really starts with them.
        let bundle = executor_bundle().build().expect("builds");
        assert!(bundle.starts_with(&HEADER_MAGIC_B2));
        assert!(bundle[HEADER_MAGIC_B2.len()..].starts_with(&VERSION_MAGIC_B2));
    }

    /// The footer describes the file, read from the bytes.
    #[test]
    fn the_footer_declares_the_whole_bundles_length() {
        let bundle = executor_bundle().build().expect("builds");
        assert_eq!(
            footer_declared_length(&bundle).expect("the footer parses"),
            bundle.len() as u64
        );
        assert!(bundle.len() > FOOTER_LEN);
    }

    /// Insertion order does not reach the bytes.
    ///
    /// This is the reproducibility property at its smallest scale, and it is
    /// the one a `HashMap` somewhere in the pipeline would break. Asserted as
    /// an *equality between two builds* rather than against a recorded digest,
    /// because a recorded digest is a value this crate produced.
    #[test]
    fn the_bytes_do_not_depend_on_insertion_order() {
        let forwards = executor_bundle().build().expect("builds");
        let mut reversed = WebBundleBuilder::new();
        let mut staged: Vec<BundledResource> = Vec::new();
        let mut source = executor_bundle();
        std::mem::swap(&mut staged, &mut source.resources);
        staged.reverse();
        for resource in staged {
            reversed.push(resource);
        }
        let backwards = reversed.build().expect("builds");
        assert_eq!(
            forwards, backwards,
            "the bundle must be a function of the resource SET"
        );
        // And the positive control: a *different* set really does produce
        // different bytes, so the equality above is not the equality of a
        // function that ignores its input.
        let mut extra = executor_bundle();
        extra.push(BundledResource::new(
            "/extra.js",
            "text/javascript",
            b"//".to_vec(),
        ));
        assert_ne!(extra.build().expect("builds"), forwards);
    }

    /// The index's offsets are relative to the responses section and really
    /// locate the response.
    ///
    /// Checked by reading the index back and using the offset to re-read the
    /// response from the responses section — which is the thing Chromium does,
    /// expressed here so a wrong offset base fails in this crate rather than as
    /// an opaque browser refusal.
    #[test]
    fn an_index_offset_locates_its_response_within_the_responses_section() {
        let bundle = executor_bundle().build().expect("builds");
        // Walk the top level: magic, version, section-lengths, sections array.
        let mut reader =
            crate::cbor::CborReader::new(&bundle[HEADER_MAGIC_B2.len() + VERSION_MAGIC_B2.len()..]);
        let section_lengths = reader.read_bytes().expect("section-lengths");
        let mut lengths = crate::cbor::CborReader::new(section_lengths);
        let pairs = lengths.read_array_header().expect("the section-lengths array");
        assert_eq!(pairs, 4, "two sections, two items each");
        let mut named: Vec<(String, usize)> = Vec::new();
        for _ in 0..pairs / 2 {
            let name = lengths.read_text().expect("a section name").to_string();
            let len = lengths.read_uint().expect("a section length") as usize;
            named.push((name, len));
        }
        assert_eq!(
            named.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            vec!["index", "responses"],
            "`responses` must be the last section"
        );
        let sections = reader.read_array_header().expect("the sections array");
        assert_eq!(sections, 2);
        let body = reader.remaining();
        let index_bytes = &body[..named[0].1];
        let responses_bytes = &body[named[0].1..named[0].1 + named[1].1];

        let mut index = crate::cbor::CborReader::new(index_bytes);
        let entries = index.read_map_header().expect("the index map");
        assert_eq!(entries, 2);
        let mut seen = Vec::new();
        let mut index_keys: Vec<Vec<u8>> = Vec::new();
        for _ in 0..entries {
            let url = index.read_text().expect("a url").to_string();
            index_keys.push(url.as_bytes().to_vec());
            assert_eq!(index.read_array_header().expect("the location array"), 2);
            let offset = index.read_uint().expect("offset") as usize;
            let length = index.read_uint().expect("length") as usize;
            // Use the offset exactly as Chromium would: as a byte index into
            // the responses section, where the response is a two-item array.
            let mut response =
                crate::cbor::CborReader::new(&responses_bytes[offset..offset + length]);
            assert_eq!(response.read_array_header().expect("the response array"), 2);
            let header_block = response.read_bytes().expect("the header block");
            let payload = response.read_bytes().expect("the payload");
            let mut headers = crate::cbor::CborReader::new(header_block);
            let count = headers.read_map_header().expect("the header map");
            assert!(
                count >= 2,
                "a response carries `:status` and a content type"
            );
            // The header map's keys, read back, must be in CBOR canonical order
            // and must contain `:status` with the only permitted value. Asserted
            // as a property of the BYTES rather than as "the writer sorted",
            // because a writer that sorted and then appended one pair would pass
            // the second check and fail this one.
            let mut header_keys: Vec<Vec<u8>> = Vec::new();
            let mut status_value: Option<Vec<u8>> = None;
            for _ in 0..count {
                let name = headers.read_bytes().expect("a header name").to_vec();
                let value = headers.read_bytes().expect("a header value").to_vec();
                if name == STATUS_PSEUDO_HEADER.as_bytes() {
                    status_value = Some(value);
                }
                header_keys.push(name);
            }
            assert!(
                is_canonical_key_order(
                    &header_keys.iter().map(|k| k.as_slice()).collect::<Vec<_>>()
                ),
                "the header map's keys must be in CBOR canonical order: {:?}",
                header_keys
                    .iter()
                    .map(|k| String::from_utf8_lossy(k).to_string())
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                status_value.as_deref(),
                Some(b"200".as_slice()),
                "every response carries `:status: 200`"
            );
            seen.push((url, payload.to_vec()));
        }
        // THE INDEX MAP'S KEYS, in canonical order. This is the property
        // Chromium refused the first version of this module over, so it is
        // asserted over the bytes rather than inferred from the comparator.
        assert!(
            is_canonical_key_order(&index_keys.iter().map(|k| k.as_slice()).collect::<Vec<_>>()),
            "the index map's keys must be in CBOR canonical order: {:?}",
            index_keys
                .iter()
                .map(|k| String::from_utf8_lossy(k).to_string())
                .collect::<Vec<_>>()
        );
        // And this resource set is the one where canonical and lexical order
        // DISAGREE, which is why it is the set the fixtures use: the shorter URL
        // comes first canonically and second lexically.
        assert_eq!(
            index_keys
                .iter()
                .map(|k| String::from_utf8_lossy(k).to_string())
                .collect::<Vec<_>>(),
            vec!["/index.html", "/.well-known/manifest.webmanifest"],
            "canonical order puts the shorter URL first; plain lexical order does not"
        );
        seen.sort();
        assert_eq!(seen[0].0, "/.well-known/manifest.webmanifest");
        assert!(seen[0].1.starts_with(b"{\"name\":\"ah\""));
        assert_eq!(seen[1].0, "/index.html");
        assert!(seen[1].1.starts_with(b"<!doctype html>"));
    }

    /// The canonical-order predicate, calibrated against values whose answer is
    /// known independently of it.
    ///
    /// The decisive pair is the one the executor's own resource set contains:
    /// `/.well-known/manifest.webmanifest` precedes `/index.html` **lexically**
    /// and follows it **canonically**. A comparator that got this wrong is what
    /// Chromium refused, so the predicate that detects it is checked against
    /// that exact pair rather than against an invented one.
    #[test]
    fn the_canonical_order_predicate_is_calibrated() {
        let short = b"/index.html".as_slice();
        let long = b"/.well-known/manifest.webmanifest".as_slice();
        assert!(short.len() < long.len());
        assert!(long < short, "lexically, the LONGER key comes first");
        assert!(
            is_canonical_key_order(&[short, long]),
            "canonically, the SHORTER key comes first"
        );
        assert!(!is_canonical_key_order(&[long, short]));
        // Same length falls back to byte-wise.
        assert!(is_canonical_key_order(&[b"/a.js", b"/b.js"]));
        assert!(!is_canonical_key_order(&[b"/b.js", b"/a.js"]));
        // Strictly increasing: a duplicate key is not canonical either.
        assert!(!is_canonical_key_order(&[b"/a.js", b"/a.js"]));
        // Degenerate inputs.
        assert!(is_canonical_key_order(&[]));
        assert!(is_canonical_key_order(&[b"/only"]));
        // And the header set's own pair: `:status` is 7 bytes, `content-type` 12.
        assert!(is_canonical_key_order(&[b":status", b"content-type"]));
    }

    /// Every refusal arm is reachable and asserted by its own value, with a
    /// positive control for each so a refusal is not the answer to everything.
    #[test]
    fn the_builder_refuses_what_it_cannot_make_canonical() {
        assert_eq!(
            WebBundleBuilder::new().build(),
            Err(BundleError::NoResources)
        );
        let mut duplicated = WebBundleBuilder::new();
        duplicated.push(BundledResource::new("/a", "text/plain", b"one".to_vec()));
        duplicated.push(BundledResource::new("/a", "text/plain", b"two".to_vec()));
        assert_eq!(
            duplicated.build(),
            Err(BundleError::DuplicateUrl { url: "/a".into() })
        );
        // One variable: the second URL.
        let mut distinct = WebBundleBuilder::new();
        distinct.push(BundledResource::new("/a", "text/plain", b"one".to_vec()));
        distinct.push(BundledResource::new("/b", "text/plain", b"two".to_vec()));
        assert!(distinct.build().is_ok());

        assert_eq!(
            BundledResource::new("/a", "text/plain", b"x".to_vec())
                .with_header("X-Thing", "1")
                .expect_err("an uppercase header name is refused"),
            BundleError::HeaderNameNotLowercase {
                name: "X-Thing".into()
            }
        );
        assert!(
            BundledResource::new("/a", "text/plain", b"x".to_vec())
                .with_header("x-thing", "1")
                .is_ok(),
            "the lowercase spelling of the same header is accepted"
        );
    }

    /// `UnsupportedStatus` exists as a refusal and nothing can currently
    /// produce it, which is recorded rather than hidden.
    ///
    /// [`BundledResource`] has no status parameter: every bundled response is
    /// [`ONLY_PERMITTED_STATUS`] by construction, because Chromium permits
    /// exactly one. So the arm is a label for a case the type does not admit —
    /// and by the campaign's rule a refusal label no input can produce is a
    /// published constant masquerading as a check. It is kept, with the
    /// invariant that makes it unreachable asserted here, because the field it
    /// guards is the one a later milestone adds when the format permits a
    /// second status.
    #[test]
    fn the_only_permitted_status_is_an_invariant_of_the_type() {
        assert_eq!(ONLY_PERMITTED_STATUS, 200);
        let bundle = executor_bundle().build().expect("builds");
        // Every `:status` value in the bundle is "200", read from the bytes.
        let needle = b":status";
        let mut found = 0usize;
        for window in bundle.windows(needle.len() + 5) {
            if &window[..needle.len()] == needle {
                // `43 32 30 30` is a three-byte CBOR string "200".
                assert_eq!(
                    &window[needle.len()..needle.len() + 4],
                    &[0x43, 0x32, 0x30, 0x30]
                );
                found += 1;
            }
        }
        assert_eq!(
            found, 2,
            "one `:status` per response, and there are two responses"
        );
        assert_eq!(
            BundleError::UnsupportedStatus { status: 404 }.to_string(),
            "a bundled response must carry status 200, not 404"
        );
    }
}
