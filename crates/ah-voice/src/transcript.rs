// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured transcription data shared by ASR backends and compatibility code.

/// Timing metadata for a complete transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTiming {
    /// Duration of the input audio in milliseconds, when the backend can
    /// determine it without an additional media probe.
    pub audio_duration_ms: Option<u64>,
    /// Backend processing duration in milliseconds.
    pub processing_duration_ms: Option<u64>,
}

/// A contiguous ASR transcript segment.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptSegment {
    /// Segment text exactly as reported by the backend after UTF-8 validation.
    pub text: String,
    /// Segment start offset in milliseconds.
    pub start_ms: Option<u64>,
    /// Segment end offset in milliseconds.
    pub end_ms: Option<u64>,
    /// Segment language when a backend reports per-segment language data.
    pub language: Option<String>,
    /// Segment confidence in the inclusive range 0.0-1.0 when available.
    pub confidence: Option<f32>,
}

/// Structured ASR output.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    /// Full transcript text.
    pub text: String,
    /// Segment-level transcript data. Backends that only return a single text
    /// result should still provide one segment so callers can use one shape.
    pub segments: Vec<TranscriptSegment>,
    /// Detected or configured language for the transcript.
    pub language: Option<String>,
    /// Transcript-level confidence in the inclusive range 0.0-1.0 when
    /// available from the backend.
    pub confidence: Option<f32>,
    /// Transcript timing data.
    pub timing: TranscriptTiming,
    /// Backend id that produced this transcript.
    pub backend_id: String,
}

impl Transcript {
    /// Build a structured transcript from a plain text compatibility result.
    pub fn from_plain_text(backend_id: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        let segments = if text.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptSegment {
                text: text.clone(),
                start_ms: None,
                end_ms: None,
                language: None,
                confidence: None,
            }]
        };

        Self {
            text,
            segments,
            language: None,
            confidence: None,
            timing: TranscriptTiming {
                audio_duration_ms: None,
                processing_duration_ms: None,
            },
            backend_id: backend_id.into(),
        }
    }

    /// Return a copy of this transcript attributed to a different backend id.
    pub fn with_backend_id(mut self, backend_id: impl Into<String>) -> Self {
        self.backend_id = backend_id.into();
        self
    }
}
