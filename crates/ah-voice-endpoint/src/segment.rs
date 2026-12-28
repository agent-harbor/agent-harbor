// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAD-forward speech segments on the wire (`specs/Voice-Apps.md` §
//! "Endpoints too slow for a spotter", "The segment request").
//!
//! A segment goes to the hub as chunks of at most [`MAX_CHUNK_SAMPLES`]. The
//! chunk's place (segment, chunk, start, final) is in the query string, which
//! the request signature covers; the body is 16-bit little-endian PCM at
//! [`SAMPLE_RATE`] Hz, mono.

use chrono::{DateTime, SecondsFormat, Utc};

/// The audio's sample rate.
pub const SAMPLE_RATE: u32 = 16_000;
/// The longest chunk: 5 s.
pub const MAX_CHUNK_SAMPLES: usize = 5 * SAMPLE_RATE as usize;
/// The body's media type.
pub const CONTENT_TYPE: &str = "application/octet-stream";

/// `POST /api/v1/voice/endpoints/{endpointId}/segments`.
pub fn path(endpoint_id: &str) -> String {
    format!("/api/v1/voice/endpoints/{endpoint_id}/segments")
}

/// A chunk's place in its segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkPlace {
    /// The endpoint's segment number since it started listening.
    pub segment: u64,
    /// The chunk's number within the segment, from 0.
    pub chunk: u32,
    /// When the chunk's first sample was heard.
    pub start: DateTime<Utc>,
    /// The segment's last chunk.
    pub last: bool,
}

/// Why a chunk's query or body is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChunkError {
    #[error("the query needs segment, chunk, start and final")]
    Malformed,
    #[error("the body is not whole 16-bit samples")]
    OddBody,
    #[error("a chunk is at most 5 s")]
    TooLong,
}

impl ChunkPlace {
    /// The query string, without the `?`.
    pub fn query(&self) -> String {
        format!(
            "segment={}&chunk={}&start={}&final={}",
            self.segment,
            self.chunk,
            self.start.to_rfc3339_opts(SecondsFormat::Millis, true),
            u8::from(self.last)
        )
    }

    /// Parse a query string (without the `?`). Every one of the four keys is
    /// required, once; no other key is accepted.
    pub fn parse_query(query: &str) -> Result<Self, ChunkError> {
        let (mut segment, mut chunk, mut start, mut last) = (None, None, None, None);
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').ok_or(ChunkError::Malformed)?;
            let slot_taken = match k {
                "segment" => segment.replace(v.parse::<u64>().map_err(|_| ChunkError::Malformed)?),
                "chunk" => chunk
                    .replace(v.parse::<u32>().map_err(|_| ChunkError::Malformed)?)
                    .map(u64::from),
                "start" => start
                    .replace(
                        DateTime::parse_from_rfc3339(v)
                            .map_err(|_| ChunkError::Malformed)?
                            .with_timezone(&Utc),
                    )
                    .map(|_| 0),
                "final" => last
                    .replace(match v {
                        "0" => false,
                        "1" => true,
                        _ => return Err(ChunkError::Malformed),
                    })
                    .map(|_| 0),
                _ => return Err(ChunkError::Malformed),
            };
            if slot_taken.is_some() {
                return Err(ChunkError::Malformed);
            }
        }
        Ok(Self {
            segment: segment.ok_or(ChunkError::Malformed)?,
            chunk: chunk.ok_or(ChunkError::Malformed)?,
            start: start.ok_or(ChunkError::Malformed)?,
            last: last.ok_or(ChunkError::Malformed)?,
        })
    }
}

/// Samples to the body.
pub fn encode_pcm(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// The body to samples, refusing an odd byte count or more than 5 s.
pub fn decode_pcm(body: &[u8]) -> Result<Vec<i16>, ChunkError> {
    if !body.len().is_multiple_of(2) {
        return Err(ChunkError::OddBody);
    }
    if body.len() / 2 > MAX_CHUNK_SAMPLES {
        return Err(ChunkError::TooLong);
    }
    Ok(body.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect())
}

/// Milliseconds of audio in `samples` samples.
pub fn samples_to_ms(samples: u64) -> u64 {
    samples * 1000 / u64::from(SAMPLE_RATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-24T12:00:01.250Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn the_query_round_trips() {
        let place = ChunkPlace {
            segment: 12,
            chunk: 3,
            start: at(),
            last: true,
        };
        let q = place.query();
        assert_eq!(
            q,
            "segment=12&chunk=3&start=2026-12-24T12:00:01.250Z&final=1"
        );
        assert_eq!(ChunkPlace::parse_query(&q).unwrap(), place);
        assert_eq!(path("ep-9"), "/api/v1/voice/endpoints/ep-9/segments");
    }

    #[test]
    fn a_bad_query_is_refused() {
        for q in [
            "",
            "segment=1&chunk=0&start=2026-12-24T12:00:00Z",
            "segment=1&chunk=0&start=2026-12-24T12:00:00Z&final=2",
            "segment=1&chunk=0&start=yesterday&final=0",
            "segment=-1&chunk=0&start=2026-12-24T12:00:00Z&final=0",
            "segment=1&segment=2&chunk=0&start=2026-12-24T12:00:00Z&final=0",
            "segment=1&chunk=0&start=2026-12-24T12:00:00Z&final=0&room=x",
            "segment=1&chunk&start=2026-12-24T12:00:00Z&final=0",
        ] {
            assert_eq!(
                ChunkPlace::parse_query(q),
                Err(ChunkError::Malformed),
                "{q}"
            );
        }
    }

    #[test]
    fn pcm_round_trips_and_is_bounded() {
        let samples = [0i16, 1, -1, i16::MAX, i16::MIN, 300];
        let body = encode_pcm(&samples);
        assert_eq!(body.len(), 12);
        assert_eq!(&body[..4], &[0, 0, 1, 0]);
        assert_eq!(decode_pcm(&body).unwrap(), samples);
        assert_eq!(decode_pcm(&body[..3]), Err(ChunkError::OddBody));
        assert_eq!(
            decode_pcm(&vec![0u8; MAX_CHUNK_SAMPLES * 2]).unwrap().len(),
            MAX_CHUNK_SAMPLES
        );
        assert_eq!(
            decode_pcm(&vec![0u8; MAX_CHUNK_SAMPLES * 2 + 2]),
            Err(ChunkError::TooLong)
        );
        assert_eq!(samples_to_ms(16_000), 1000);
        assert_eq!(samples_to_ms(320), 20);
    }
}
