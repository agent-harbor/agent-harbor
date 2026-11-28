// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The screen-activity archive read surface over REST (Sensitive Data Sources
//! SDS17; `specs/Screen-Activity-Archive.md` § "Layer 4: search" and
//! `specs/Sensitive-Data-Sources.md` § "Delivery to agents").
//!
//! `GET /api/v1/history/screen-activity/search` is the endpoint `ah history
//! search --source screen-activity` and the `screen_activity_search` MCP tool
//! call. Unlike the conversation-model history tree, a screen-activity read
//! returns **entries** (time, application, window, matching text and, only
//! when the grant allows it, a keyframe image), because the archive records
//! screen states, not conversations.
//!
//! Every read goes through [`crate::data_access`] exactly like a history read:
//! the session token must list the `screen-activity` source (the data-auth
//! layer refuses one that does not, before the handler runs); the source's
//! governance is checked and recorded in the session's governing set; the read
//! is charged to the budget; the text is masked for every agent reader; and
//! the hash-chained audit records it. Images are returned only when the grant
//! additionally allows them ([`crate::screen_archive::SCREEN_ACTIVITY_IMAGES_GRANT`]),
//! since an image cannot be masked as reliably as text.

use ah_domain_types::screen_activity::{
    SCREEN_ACTIVITY_SOURCE, ScreenActivityEntry, ScreenActivitySearchResults,
};
use ah_local_db::TenantContext;
use ah_screen_archive::{ScreenActivityQuery, ScreenEntry, TrustMode};
use axum::{
    Extension, Json,
    extract::{Query, State},
};
use base64::Engine as _;
use serde::Deserialize;

use super::chat_history::{audit_org, response_bytes};
use crate::data_access::{ReadKind, ReadRequest, budget::Charge, masking};
use crate::data_auth::DataPrincipal;
use crate::error::{ServerError, ServerResult};
use crate::screen_archive::SCREEN_ACTIVITY_IMAGES_GRANT;
use crate::state::AppState;

/// The hits a screen-activity search returns by default.
pub const DEFAULT_SCREEN_SEARCH_LIMIT: usize = 20;
/// The most a screen-activity search ever returns.
pub const MAX_SCREEN_SEARCH_LIMIT: usize = 100;

/// `GET /api/v1/history/screen-activity/search` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ScreenActivitySearchParams {
    /// The query (words, `"phrases"`, `prefix*`); empty lists recent entries.
    pub q: Option<String>,
    /// The trust mode to search (`personal` by default).
    pub mode: Option<String>,
    /// Only entries whose application name or id contains this text.
    pub app: Option<String>,
    /// Only entries whose window title contains this text.
    pub window: Option<String>,
    /// Only entries whose URL contains this text.
    pub url: Option<String>,
    /// Only entries of this agent session.
    pub session: Option<String>,
    /// Only entries captured at or after this RFC 3339 instant.
    pub after: Option<String>,
    /// Only entries captured at or before this RFC 3339 instant.
    pub before: Option<String>,
    /// Whether to include keyframe images (default true; still gated by the
    /// grant). Set false to omit them even when the grant allows them.
    pub images: Option<bool>,
    /// At most this many entries (1-100).
    pub limit: Option<usize>,
}

fn non_empty(raw: &Option<String>) -> Option<String> {
    raw.as_deref().map(str::trim).filter(|raw| !raw.is_empty()).map(str::to_string)
}

fn instant(name: &str, raw: Option<&str>) -> ServerResult<Option<chrono::DateTime<chrono::Utc>>> {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            ah_local_db::chat_history::parse_chat_timestamp(raw).ok_or_else(|| {
                ServerError::BadRequest(format!("`{name}` is not an RFC 3339 instant: {raw:?}"))
            })
        })
        .transpose()
}

/// Whether `principal` may be served screen-activity images in this read.
///
/// An agent session is served images only when its grant lists the image
/// marker as well as the `screen-activity` source. A human UI gets images only
/// under a live step-up grant (the same grant that lifts text masking), since
/// an image cannot be masked. A bare REST credential never gets images.
fn images_allowed(principal: &DataPrincipal, masks: bool) -> bool {
    match principal {
        DataPrincipal::AgentSession { sources, .. } => {
            sources.iter().any(|s| s == SCREEN_ACTIVITY_IMAGES_GRANT)
        }
        DataPrincipal::HumanUi { .. } => !masks,
        DataPrincipal::RestCredential | DataPrincipal::TenantRestCredential { .. } => false,
    }
}

/// Map a stored [`ScreenEntry`] to the served DTO, masking its text for a
/// masked reader and including the keyframe only when images are allowed.
fn serve_entry(
    entry: ScreenEntry,
    masks: bool,
    images_allowed: bool,
    masked: &mut usize,
) -> ScreenActivityEntry {
    let mut app_id = entry.app_id;
    let mut app_name = entry.app_name;
    let mut window_title = entry.window_title;
    let mut url = entry.url;
    let mut text = entry.text;
    if masks {
        masking::mask_in_place(&mut text, masked);
        masking::mask_in_place(&mut app_name, masked);
        masking::mask_option_in_place(&mut app_id, masked);
        masking::mask_option_in_place(&mut window_title, masked);
        masking::mask_option_in_place(&mut url, masked);
    }
    let has_image = entry.keyframe_png.is_some();
    let image_included = images_allowed && has_image;
    let image_png_base64 = entry
        .keyframe_png
        .filter(|_| image_included)
        .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
    ScreenActivityEntry {
        entry_id: entry.entry_id,
        captured_at: entry.captured_at.to_rfc3339(),
        app_id,
        app_name,
        window_title,
        url,
        text,
        text_source: text_source_str(entry.text_source),
        session: entry.session,
        // The preceding-action link (SDS18) is an action id from the recorded
        // action stream, not captured screen content, so it passes through
        // unmasked — a reviewer needs it to line the entry up with the agent's
        // action.
        preceding_action: entry.preceding_action,
        image_included,
        image_png_base64,
    }
}

fn text_source_str(source: ah_screen_archive::EntryTextSource) -> String {
    match source {
        ah_screen_archive::EntryTextSource::Accessibility => "accessibility",
        ah_screen_archive::EntryTextSource::Ocr => "ocr",
        ah_screen_archive::EntryTextSource::None => "none",
    }
    .to_string()
}

/// Keep only the entries whose **masked** text still matches `word_expression`,
/// preserving their order.
///
/// This upholds the masking contract SDS3 enforces for chat history
/// (`ah_local_db::history` test `masked_content_is_neither_matched_nor_quoted`):
/// a masked secret must be *neither matched nor quoted*, so that a search for a
/// secret's literal text cannot even confirm that the secret exists in the
/// archive (an existence oracle), not merely redact it in the shown snippet.
///
/// The archive's on-disk FTS5 index ([`ScreenActivityQuery`]) is built at
/// ingest, before a reader is known, so it necessarily matches on *unmasked*
/// text and only narrows the candidate set. SDS3 solves the same problem by
/// re-ranking its decrypted candidates through an in-memory FTS5 over the
/// reader's masked content (`ah_local_db::history::rank_with_fts5`, which the
/// page-encrypted `history.sqlite` store that this index is modelled on uses —
/// `specs/Screen-Activity-Archive.md` § "Layer 3: storage", and
/// `specs/Sensitive-Data-Sources.md` → "content is filtered before it is
/// indexed"). This does the same for screen entries over the four indexed
/// columns, using the same tokenizer and word expression as the on-disk index,
/// so the only difference from the narrowing match is that the text has been
/// masked first.
///
/// Only the free-text query is re-matched. The application, window, URL,
/// session and capture-time filters narrow on plaintext columns before masking,
/// exactly as SDS3's participant and partition filters do — a known,
/// separately tracked behaviour, not a regression introduced here
/// ([issue](../../issues/2026-10-25-history-filters-match-participants-and-partitions-before-masking.org)).
async fn retain_matching_after_mask(
    entries: Vec<ScreenActivityEntry>,
    word_expression: &str,
) -> ServerResult<Vec<ScreenActivityEntry>> {
    use sqlx::{ConnectOptions as _, Connection as _, Row as _};
    use std::str::FromStr as _;

    let index_error =
        |e: sqlx::Error| ServerError::Internal(format!("screen-activity re-match index: {e}"));
    // A private in-memory database: its pages never reach a file, and it is gone
    // when the connection closes at the end of this function. The tokenizer is
    // the archive index's (`unicode61 remove_diacritics 2`), so a term matches
    // the masked text here exactly when it would have matched the stored text.
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")
        .map_err(index_error)?
        .connect()
        .await
        .map_err(index_error)?;
    for statement in [
        "PRAGMA temp_store = MEMORY",
        "CREATE VIRTUAL TABLE masked USING fts5(app_name, window_title, url, text, \
         tokenize = 'unicode61 remove_diacritics 2')",
    ] {
        sqlx::query(statement).execute(&mut conn).await.map_err(index_error)?;
    }
    for (index, entry) in entries.iter().enumerate() {
        let rowid = i64::try_from(index).unwrap_or(i64::MAX);
        sqlx::query(
            "INSERT INTO masked (rowid, app_name, window_title, url, text) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(rowid)
        .bind(&entry.app_name)
        .bind(entry.window_title.clone().unwrap_or_default())
        .bind(entry.url.clone().unwrap_or_default())
        .bind(&entry.text)
        .execute(&mut conn)
        .await
        .map_err(index_error)?;
    }
    let mut keep = std::collections::BTreeSet::new();
    for row in sqlx::query("SELECT rowid FROM masked WHERE masked MATCH ?")
        .bind(word_expression)
        .fetch_all(&mut conn)
        .await
        // The expression already parsed and ran against the on-disk index, so a
        // failure here is an internal defect, not a bad request.
        .map_err(index_error)?
    {
        let rowid: i64 = row.try_get("rowid").map_err(index_error)?;
        keep.insert(usize::try_from(rowid).unwrap_or(usize::MAX));
    }
    let _ = conn.close().await;
    Ok(entries
        .into_iter()
        .enumerate()
        .filter(|(index, _)| keep.contains(index))
        .map(|(_, entry)| entry)
        .collect())
}

/// `GET /api/v1/history/screen-activity/search`
pub async fn search(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    Query(params): Query<ScreenActivitySearchParams>,
) -> ServerResult<Json<ScreenActivitySearchResults>> {
    let principal = principal.as_ref().map(|Extension(p)| p);
    // Defence in depth: the data-auth layer already refused a session token
    // that does not list the source, but a handler never serves a source a
    // principal is not entitled to.
    if let Some(DataPrincipal::AgentSession { sources, .. }) = principal {
        if !sources.iter().any(|s| s == SCREEN_ACTIVITY_SOURCE) {
            return Err(ServerError::DataSourceNotGranted(
                "the session is not granted screen-activity".to_string(),
            ));
        }
    }

    let mode = match non_empty(&params.mode) {
        Some(raw) => TrustMode::parse(&raw).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "`mode` must be a trust mode (personal, agent-session, org-monitored): {raw:?}"
            ))
        })?,
        None => TrustMode::Personal,
    };
    let after = instant("after", params.after.as_deref())?;
    let before = instant("before", params.before.as_deref())?;
    if let (Some(after), Some(before)) = (after, before) {
        if after > before {
            return Err(ServerError::BadRequest(
                "`after` is later than `before`".to_string(),
            ));
        }
    }
    let limit = params
        .limit
        .unwrap_or(DEFAULT_SCREEN_SEARCH_LIMIT)
        .clamp(1, MAX_SCREEN_SEARCH_LIMIT);

    // The FTS match expression, validated the same way history search is.
    let raw_query = params.q.as_deref().map(str::trim).unwrap_or_default();
    let text_match = if raw_query.is_empty() {
        None
    } else {
        let parsed = ah_local_db::history::query::HistoryQuery::parse(raw_query)
            .map_err(|e| ServerError::BadRequest(format!("invalid query: {e}")))?;
        let expression = parsed.fts_word_expression();
        (!expression.trim().is_empty()).then_some(expression)
    };

    let sources: [&str; 1] = [SCREEN_ACTIVITY_SOURCE];
    let read = state
        .data_access
        .begin_read(
            &state.db,
            &audit_org(tenant.as_ref()),
            principal,
            ReadRequest {
                sources: &sources,
                kind: ReadKind::List,
                resource: "history/screen-activity/search",
                search: true,
            },
        )
        .await?;

    let masks = read.masks();
    let images_allowed = principal.is_some_and(|p| images_allowed(p, masks)) && {
        // The request may still opt out of images; the grant only decides the
        // ceiling.
        params.images.unwrap_or(true)
    };

    // Open the trust mode's index. A host with no such archive serves no
    // entries (still governed, charged and audited); an archive that exists but
    // cannot be opened is a service failure, not an empty result.
    let index = state
        .data_access
        .screen_activity_archives()
        .open_index(mode)
        .await
        .map_err(ServerError::ServiceUnavailable)?;

    let entries = match index {
        Some(index) => {
            let query = ScreenActivityQuery {
                text: text_match.clone(),
                app: non_empty(&params.app),
                window: non_empty(&params.window),
                url: non_empty(&params.url),
                session: non_empty(&params.session),
                after,
                before,
                limit,
            };
            index.query(&query).await.map_err(|e| ServerError::BadRequest(e.to_string()))?
        }
        None => Vec::new(),
    };

    let mut masked = 0usize;
    let served: Vec<ScreenActivityEntry> = entries
        .into_iter()
        .map(|e| serve_entry(e, masks, images_allowed, &mut masked))
        .collect();

    // Uphold the masking contract: when the read is masked and a free-text
    // query ran, drop any entry whose match survived only in now-masked text,
    // so a search for a masked secret is neither matched nor quoted (see
    // [`retain_matching_after_mask`]). An unmasked reader (a stepped-up human)
    // keeps the raw match. The budget charge and the returned entries are then
    // the surviving set.
    let served = match (masks, text_match.as_deref()) {
        (true, Some(expression)) => retain_matching_after_mask(served, expression).await?,
        _ => served,
    };

    let results = ScreenActivitySearchResults {
        query: text_match.unwrap_or_default(),
        mode: mode.as_str().to_string(),
        source: SCREEN_ACTIVITY_SOURCE.to_string(),
        images_allowed,
        entries: served,
    };
    let items: Vec<String> = results.entries.iter().map(|e| e.entry_id.clone()).collect();
    let charge = Charge {
        sessions: 0,
        snippets: items.len() as u64,
        bytes: response_bytes(&results)?,
    };
    read.commit(charge, items, masked).await?;
    Ok(Json(results))
}
