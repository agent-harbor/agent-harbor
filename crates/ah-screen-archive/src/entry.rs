// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The archive entry — the storage DTO the capture building blocks' output is
//! turned into before it is sealed (SDS16, Layer 3).
//!
//! The SDS15 building block type [`ah_screen_activity::snapshot::WindowSnapshot`]
//! is `Serialize`-only and skips its pixels, so the archive keeps its own
//! round-tripping [`ScreenEntry`]. The conversion from a [`Snapshot`] is where
//! the archive honours **exclusions are applied before anything is sealed**
//! (SAA-AREQ5): only a [`Snapshot::Captured`] becomes an entry. A
//! [`Snapshot::Excluded`] — a private window, a deny-listed app, a
//! capture-protected or unknown surface — carries no content out of the
//! building block (only its reason), so it produces **no entry and reaches no
//! chunk**. A discarded or focus-less snapshot likewise produces nothing.

use ah_screen_activity::snapshot::{Snapshot, TextSource};
use ah_vault_crypto::SymmetricKey;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Where an entry's text came from, mirroring
/// [`ah_screen_activity::snapshot::TextSource`] in a round-tripping form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryTextSource {
    /// The accessibility tree supplied the text (SAA-AREQ3, text first).
    Accessibility,
    /// OCR of the redacted frame supplied the text.
    Ocr,
    /// No usable text was found.
    None,
}

impl From<TextSource> for EntryTextSource {
    fn from(source: TextSource) -> Self {
        match source {
            TextSource::Accessibility => Self::Accessibility,
            TextSource::Ocr => Self::Ocr,
            TextSource::None => Self::None,
        }
    }
}

/// One captured, already-redacted screen state, as it is stored in a chunk and
/// indexed after unlock.
///
/// The fields are only what the building block let out of the capture path:
/// the text is the accessibility tree's (secure fields already removed) or
/// OCR's over the redacted frame, and `keyframe_png` is a redacted frame, never
/// a raw one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenEntry {
    /// A unique id for this entry, stable across a re-ingest.
    pub entry_id: String,
    /// When the state was captured.
    pub captured_at: DateTime<Utc>,
    /// The application id (bundle id, Flatpak/Snap id, or `WM_CLASS`), if known.
    pub app_id: Option<String>,
    /// The application name.
    pub app_name: String,
    /// The window title, if any.
    pub window_title: Option<String>,
    /// The browser address-bar URL, for a browser window.
    pub url: Option<String>,
    /// The visible text, with secure subtrees already removed.
    pub text: String,
    /// Whether the text is from the accessibility tree or from OCR.
    pub text_source: EntryTextSource,
    /// The agent session this entry belongs to, for an `agent-session` archive.
    pub session: Option<String>,
    /// The preceding agent action, linking the entry to the automation log
    /// (SDS18). Empty for a personal archive.
    pub preceding_action: Option<String>,
    /// A redacted keyframe thumbnail (PNG), returned on search only when the
    /// grant allows images (SDS17). `None` for a text-only capture.
    pub keyframe_png: Option<Vec<u8>>,
}

impl ScreenEntry {
    /// A random, collision-resistant entry id (128 bits of CSPRNG output, hex),
    /// reusing the vault's key generator as a random source.
    pub fn random_id() -> String {
        hex::encode(&SymmetricKey::generate().as_bytes()[..16])
    }

    /// Build an entry from a captured snapshot. Returns `None` for any snapshot
    /// that is not [`Snapshot::Captured`] — an excluded, discarded or
    /// focus-less snapshot carries no content and must not reach a chunk.
    ///
    /// `session` and `preceding_action` are supplied by the capture tool (set
    /// for an agent-session archive, `None` for a personal one). `keyframe_png`
    /// is an already-redacted frame the caller encoded, or `None` for a
    /// text-only capture.
    pub fn from_snapshot(
        snapshot: &Snapshot,
        captured_at: DateTime<Utc>,
        session: Option<String>,
        preceding_action: Option<String>,
        keyframe_png: Option<Vec<u8>>,
    ) -> Option<Self> {
        let Snapshot::Captured(window) = snapshot else {
            return None;
        };
        Some(Self {
            entry_id: Self::random_id(),
            captured_at,
            app_id: window.app_id.clone(),
            app_name: window.app_name.clone(),
            window_title: window.title.clone(),
            url: window.url.clone(),
            text: window.text.clone(),
            text_source: window.text_source.into(),
            session,
            preceding_action,
            keyframe_png,
        })
    }
}
