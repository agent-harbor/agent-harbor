// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client-facing result types of a screen-activity search (SDS17).
//!
//! A screen-activity read is served as **entries**, not conversations: time,
//! application, window, matching text and, only when the grant allows images,
//! a redacted keyframe thumbnail
//! (`specs/Screen-Activity-Archive.md` § "Layer 4: search";
//! `specs/Sensitive-Data-Sources.md` § "Delivery to agents"). These are the
//! DTOs `GET /api/v1/history/screen-activity/search` returns and that
//! `ah history search --source screen-activity` and the `screen_activity_search`
//! MCP tool deserialize. They carry no key material and no sealed-chunk bytes;
//! the text is masked for every agent reader exactly like a history snippet,
//! and the image is present only when the reader's grant permits it, since an
//! image cannot be masked as reliably as text.

use serde::{Deserialize, Serialize};

/// The source name of every screen-activity archive, as the delivery surfaces
/// name it (`--source screen-activity`). Mirrors
/// `ah_config_types::data_sources::SCREEN_ACTIVITY_SOURCE` without pulling the
/// configuration crate into clients.
pub const SCREEN_ACTIVITY_SOURCE: &str = "screen-activity";

/// One screen-activity entry as served to a reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenActivityEntry {
    /// The entry's stable id within its archive.
    pub entry_id: String,
    /// When the screen state was captured (RFC 3339).
    pub captured_at: String,
    /// The application id (bundle id, Flatpak/Snap id, or `WM_CLASS`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// The application name.
    pub app_name: String,
    /// The window title, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    /// The browser address-bar URL, for a browser window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The visible text, masked for an agent reader (as a history snippet is).
    pub text: String,
    /// Whether the text came from the accessibility tree or from OCR
    /// (`accessibility`, `ocr` or `none`).
    pub text_source: String,
    /// The agent session this entry belongs to, for an `agent-session` archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The agent action that preceded this change, linking the entry to the
    /// automation log so a reviewer can see cause and effect (SDS18). Present
    /// only for an `agent-session` archive entry that was linked to one. It is
    /// an action identifier from the recorded action stream, not captured
    /// screen content, so it is served as-is (never masked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preceding_action: Option<String>,
    /// Whether a keyframe image is included (true only when the grant allows
    /// images and the entry has one).
    pub image_included: bool,
    /// The redacted keyframe thumbnail (PNG, base64), present only when
    /// [`Self::image_included`] is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_png_base64: Option<String>,
}

/// The result of one screen-activity search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenActivitySearchResults {
    /// The query that was run (the FTS match expression, or empty for a plain
    /// recent-first listing).
    pub query: String,
    /// The trust mode searched (`personal`, `agent-session`, `org-monitored`).
    pub mode: String,
    /// The source name (`screen-activity`).
    pub source: String,
    /// Whether images were requested and the grant allowed them for this read.
    pub images_allowed: bool,
    /// The matching entries, newest first.
    pub entries: Vec<ScreenActivityEntry>,
}
