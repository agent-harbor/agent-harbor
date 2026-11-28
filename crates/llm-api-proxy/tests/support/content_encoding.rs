// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real encoders for the HTTP content codings a provider compresses its
//! answers with (decision Q116). A separate fixture from `remote_proxy.rs`,
//! which crates without these encoders (`ah-cli`'s tests) include too; the
//! simulators take an encoder function instead of naming the crates.

/// `body` compressed with the HTTP content coding `coding` (`gzip`,
/// `deflate` (zlib-wrapped, RFC 9110 § 8.4.1.2), `br` or `zstd`), as a
/// provider sends it to a client that offers it: the simulated provider
/// answers faults compressed so the proxy's classification of the decoded
/// body is tested (decision Q116).
pub fn encode_content(coding: &str, body: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    match coding {
        "gzip" => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(body).expect("gzip");
            encoder.finish().expect("gzip")
        }
        "deflate" => {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(body).expect("deflate");
            encoder.finish().expect("deflate")
        }
        "br" => {
            let mut encoded = Vec::new();
            {
                let mut encoder = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
                encoder.write_all(body).expect("brotli");
            }
            encoded
        }
        "zstd" => zstd::stream::encode_all(body, 3).expect("zstd"),
        other => panic!("no encoder for the content coding {other}"),
    }
}
