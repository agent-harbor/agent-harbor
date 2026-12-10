// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded decoding of an HTTP message body from its `Content-Encoding`
//! (<https://www.rfc-editor.org/rfc/rfc9110#section-8.4>), for the proxy's
//! own reading of a provider answer or of an agent's request.
//!
//! The proxy forwards the agent's `Accept-Encoding` upstream on its
//! pass-through paths (the MITM, `serve-remote`), so the provider may answer
//! with any coding the agent offered. Its HTTP client decodes only `gzip`
//! (the one `reqwest` decompression feature the workspace builds; `reqwest`
//! 0.12 decodes through `tower-http`'s `Decompression` whenever the
//! response's `content-encoding` is exactly `gzip`, and drops that header and
//! `content-length`), so a `br`, `zstd` or `deflate` answer reaches the proxy
//! as the provider's bytes, and Anthropic compresses even a small error with
//! `br`. Every decision the proxy
//! makes from a body's content (a fault classification, a usage body's limit
//! windows) reads it through [`decode_content_coding`], while the bytes passed
//! on to the agent stay the provider's own
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § Fault bodies are read
//! decoded, decision Q116).
//!
//! An agent may code its request bodies as well: Copilot CLI sends every
//! model request of an interactive session as a `zstd` frame
//! (<https://www.rfc-editor.org/rfc/rfc8878#section-7.2>). The MITM's
//! outbound secret shielding and its capture read a request body through the
//! same decoder (`specs/Outbound-Secret-Shielding.md` § Content-coded request
//! bodies).

use std::borrow::Cow;
use std::io::Read as _;

/// The largest zstd window a body may declare (2^23 = 8 MiB), the limit
/// RFC 8878 sets for the HTTP `zstd` content coding
/// (<https://www.rfc-editor.org/rfc/rfc8878#section-3.1.1.1.2>). A frame
/// declaring a larger window is refused before libzstd allocates it, so a
/// hostile frame header cannot make the proxy reserve its default 128 MiB.
///
/// The other codings bound their own working memory: gzip and deflate use a
/// 32 KiB window, and brotli at most 16 MiB (`brotli-decompressor` reads the
/// standard format; its large-window extension is off unless a caller asks
/// for it).
pub(crate) const ZSTD_WINDOW_LOG_MAX: u32 = 23;

/// `body` decoded from its `Content-Encoding` value `content_encoding`
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-8.4.1>), with at most
/// `max_decoded` bytes of output.
///
/// Each coding is one of identity, `gzip` / `x-gzip`, `deflate` (zlib-wrapped,
/// or raw deflate as some servers send it), `br`
/// (<https://www.rfc-editor.org/rfc/rfc7932>) or `zstd`
/// (<https://www.rfc-editor.org/rfc/rfc8878>), matched case-insensitively. A
/// comma-separated list names the codings in the order they were applied, so
/// they are undone last to first; `identity` and empty list members are
/// skipped. No header (`None`), an empty value or `identity` alone borrow the
/// body as it is.
///
/// `None` for an unknown coding anywhere in the list, a body that does not
/// decode, or one larger than `max_decoded` (raw or decoded). The bound is
/// enforced while decoding each layer, so a decompression bomb costs at most
/// `max_decoded + 1` bytes of output and is never decoded to its end.
pub fn decode_content_coding<'a>(
    content_encoding: Option<&str>,
    body: &'a [u8],
    max_decoded: usize,
) -> Option<Cow<'a, [u8]>> {
    let codings: Vec<String> = content_encoding
        .unwrap_or("")
        .split(',')
        .map(|coding| coding.trim().to_ascii_lowercase())
        .filter(|coding| !coding.is_empty() && coding != "identity")
        .collect();
    let mut decoded = Cow::Borrowed(body);
    for coding in codings.iter().rev() {
        let layer = decoded.as_ref();
        let next = match coding.as_str() {
            "gzip" | "x-gzip" => read_bounded(flate2::read::GzDecoder::new(layer), max_decoded),
            "deflate" => read_bounded(flate2::read::ZlibDecoder::new(layer), max_decoded)
                .or_else(|| read_bounded(flate2::read::DeflateDecoder::new(layer), max_decoded)),
            "br" => read_bounded(
                brotli_decompressor::Decompressor::new(layer, 4096),
                max_decoded,
            ),
            "zstd" => zstd::stream::read::Decoder::new(layer)
                .and_then(|mut decoder| {
                    decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
                    Ok(decoder)
                })
                .ok()
                .and_then(|decoder| read_bounded(decoder, max_decoded)),
            _ => None,
        }?;
        decoded = Cow::Owned(next);
    }
    (decoded.len() <= max_decoded).then_some(decoded)
}

/// Whether the `Content-Encoding` value `content_encoding` names any coding
/// other than identity: `false` for no header, an empty value, or a list of
/// only `identity` and empty members, which [`decode_content_coding`] passes
/// through as they are.
pub fn declares_content_coding(content_encoding: Option<&str>) -> bool {
    content_encoding
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .any(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case("identity"))
}

/// Everything `reader` yields, unless reading fails or it yields more than
/// `max` bytes. `take` stops the decoder one byte past the bound, so a body
/// that expands without limit costs at most that much output memory.
pub(crate) fn read_bounded(reader: impl std::io::Read, max: usize) -> Option<Vec<u8>> {
    let mut decoded = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut decoded).ok()?;
    (decoded.len() <= max).then_some(decoded)
}

#[cfg(test)]
mod tests {
    //! Real codecs on both sides (flate2, brotli, zstd): nothing is mocked.
    use super::*;
    use std::io::Write as _;

    const MAX: usize = 64 * 1024;

    fn gzip(body: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(body).expect("gzip");
        encoder.finish().expect("gzip")
    }

    fn zlib(body: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(body).expect("zlib");
        encoder.finish().expect("zlib")
    }

    fn raw_deflate(body: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(body).expect("deflate");
        encoder.finish().expect("deflate")
    }

    fn brotli(body: &[u8]) -> Vec<u8> {
        let mut encoded = Vec::new();
        {
            let mut encoder = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
            encoder.write_all(body).expect("brotli");
        }
        encoded
    }

    fn zstd(body: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(body, 3).expect("zstd")
    }

    /// Only a value naming a coding other than identity declares one.
    #[test]
    fn declares_content_coding_ignores_identity_and_empty_members() {
        for value in [
            None,
            Some(""),
            Some("identity"),
            Some(" Identity , "),
            Some(","),
        ] {
            assert!(!declares_content_coding(value), "{value:?}");
        }
        for value in [
            "zstd",
            "gzip, identity",
            "identity, br",
            "x-custom",
            "COMPRESS",
        ] {
            assert!(declares_content_coding(Some(value)), "{value}");
        }
    }

    const REFUSAL: &[u8] = br#"{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization."}}"#;

    /// Every coding an agent offers decodes to the original body, matched
    /// case-insensitively and with surrounding whitespace.
    #[test]
    fn each_offered_coding_decodes() {
        for (coding, encoded) in [
            (None, REFUSAL.to_vec()),
            (Some(""), REFUSAL.to_vec()),
            (Some("identity"), REFUSAL.to_vec()),
            (Some("gzip"), gzip(REFUSAL)),
            (Some(" X-GZIP "), gzip(REFUSAL)),
            (Some("deflate"), zlib(REFUSAL)),
            (Some("deflate"), raw_deflate(REFUSAL)),
            (Some("br"), brotli(REFUSAL)),
            (Some("BR"), brotli(REFUSAL)),
            (Some("zstd"), zstd(REFUSAL)),
        ] {
            assert_eq!(
                decode_content_coding(coding, &encoded, MAX).as_deref(),
                Some(REFUSAL),
                "{coding:?}"
            );
        }
    }

    /// A stacked list is undone last coding first; `identity` members are
    /// skipped; a list naming the layers in the wrong order does not decode.
    #[test]
    fn a_stacked_list_is_undone_in_reverse_order() {
        let gzip_then_br = brotli(&gzip(REFUSAL));
        assert_eq!(
            decode_content_coding(Some("gzip, br"), &gzip_then_br, MAX).as_deref(),
            Some(REFUSAL)
        );
        assert_eq!(
            decode_content_coding(Some("gzip,identity , br"), &gzip_then_br, MAX).as_deref(),
            Some(REFUSAL)
        );
        let three = zstd(&brotli(&zlib(REFUSAL)));
        assert_eq!(
            decode_content_coding(Some("deflate, br, zstd"), &three, MAX).as_deref(),
            Some(REFUSAL)
        );
        assert_eq!(
            decode_content_coding(Some("br, gzip"), &gzip_then_br, MAX),
            None
        );
    }

    /// Unknown codings and corrupt bodies are not guessed at.
    #[test]
    fn unknown_codings_and_corrupt_bodies_do_not_decode() {
        assert_eq!(
            decode_content_coding(Some("compress"), &gzip(REFUSAL), MAX),
            None
        );
        assert_eq!(
            decode_content_coding(Some("gzip, compress"), &gzip(REFUSAL), MAX),
            None
        );
        for coding in ["gzip", "deflate", "br", "zstd"] {
            assert_eq!(
                decode_content_coding(Some(coding), b"\x00\x01not a compressed body", MAX),
                None,
                "{coding}"
            );
        }
        // A truncated stream is corrupt, not a shorter body.
        let truncated = brotli(REFUSAL);
        assert_eq!(
            decode_content_coding(Some("br"), &truncated[..truncated.len() / 2], MAX),
            None
        );
    }

    /// A body that expands past the bound is refused for every coding,
    /// raw or decoded, while one exactly at the bound decodes.
    #[test]
    fn output_past_the_bound_is_refused() {
        let over = vec![b' '; MAX + 1];
        let at = vec![b' '; MAX];
        assert_eq!(decode_content_coding(None, &over, MAX), None);
        assert_eq!(
            decode_content_coding(None, &at, MAX).map(|body| body.len()),
            Some(MAX)
        );
        for (coding, encode) in [
            ("gzip", gzip as fn(&[u8]) -> Vec<u8>),
            ("deflate", zlib),
            ("br", brotli),
            ("zstd", zstd),
        ] {
            let bomb = encode(&over);
            assert!(bomb.len() < MAX, "{coding}: the compressed body is small");
            assert_eq!(
                decode_content_coding(Some(coding), &bomb, MAX),
                None,
                "{coding}"
            );
            assert_eq!(
                decode_content_coding(Some(coding), &encode(&at), MAX).map(|body| body.len()),
                Some(MAX),
                "{coding}"
            );
        }
        // Each layer of a stack is bounded: the inner layer expands past it.
        let stacked = brotli(&gzip(&over));
        assert_eq!(decode_content_coding(Some("gzip, br"), &stacked, MAX), None);
    }
}
