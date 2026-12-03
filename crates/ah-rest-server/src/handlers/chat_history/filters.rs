// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured filters of `GET /api/v1/chat-history/sessions` and the
//! `GET /api/v1/chat-history/facets` endpoint.
//!
//! The WebUI parses the sidebar's filter language (`webui/shared/src/lib/history-query.ts`)
//! and sends structured parameters, exactly as `historyQueryToRestParams`
//! emits them; this module validates them into a [`ChatHistoryFilter`] and
//! answers from the store. See §7.1 of `specs/Encrypted-Chat-History-Database.md`
//! for the contract, including which filters run in SQL before decryption.

use std::sync::OnceLock;

use ah_local_db::history::ChatSessionStore;
use ah_local_db::{
    ChatHistoryFacets, ChatHistoryFilter, ChatHistoryHasFeature, ChatModelFacetCache,
    ChatOriginKind, SessionKind,
};
#[cfg(test)]
use ah_local_db::{ChatSessionRowDecryptor, EncryptedChatHistoryStore};
use ah_local_db::{TeamContext, TenantContext};
use axum::{Extension, Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{
    ChatHistorySessionsResponse, HistoryAudience, attributed_principal, index_recorded_sessions,
    item_from_decrypted, map_chat_history_err, open_session_store_for_tenant,
};
use crate::data_auth::DataPrincipal;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Default and maximum page sizes of the session list.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;

/// Bounds on the free-valued list parameters, so one request cannot bind an
/// unbounded number of SQL parameters.
const MAX_ALTERNATIVES: usize = 64;
const MAX_VALUE_CHARS: usize = 256;

/// Raw query parameters of `GET /api/v1/chat-history/sessions`.
///
/// Every value is kept as text so that a malformed one is reported as a 400
/// naming its parameter (see [`SessionsRequest::parse`]) instead of a generic
/// deserialization failure. List parameters take comma-separated
/// alternatives; an absent or empty parameter does not filter.
#[derive(Debug, Default, Deserialize)]
pub struct ChatHistorySessionsParams {
    /// `all`, `coding` or `chat` (legacy spellings `both`, `code`, `tasks`,
    /// `chats`, `conversations` are accepted).
    pub kind: Option<String>,
    /// Free text for the search (FTS5 in the encrypted database, BM25 ranking).
    pub q: Option<String>,
    pub provider: Option<String>,
    pub not_provider: Option<String>,
    pub account: Option<String>,
    pub profile: Option<String>,
    /// `human`, `agent_ask` or `all` (legacy `human_only`, `agent_ask_only`).
    pub origin: Option<String>,
    /// Model id prefixes.
    pub model: Option<String>,
    /// RFC 3339 instant, inclusive.
    pub after: Option<String>,
    /// RFC 3339 instant, exclusive.
    pub before: Option<String>,
    /// `citations`, `attachments`.
    pub has: Option<String>,
    /// 1–500, default 100; larger values are clamped.
    pub limit: Option<String>,
    /// What to return per row: `snippets` (the default — titles, previews and
    /// snippets, charged to the content budget) or `metadata` (ids, timestamps
    /// and counts only, no content, not charged). SDS27: the metadata view is
    /// the over-budget skeleton the UI shows with the step-up prompt.
    pub content: Option<String>,
}

/// A validated sessions request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsRequest {
    pub filter: ChatHistoryFilter,
    /// Trimmed, non-empty free text, if any.
    pub text: Option<String>,
    pub limit: usize,
    /// The `kind` echoed in the response: `coding`, `chat` or `all`.
    pub kind_label: &'static str,
}

fn invalid(name: &str, detail: impl std::fmt::Display) -> ServerError {
    ServerError::BadRequest(format!("invalid value for parameter `{name}`: {detail}"))
}

/// Present, non-blank value of a parameter.
fn present(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|v| !v.is_empty())
}

/// Split a comma-separated list parameter into distinct trimmed values.
fn split_list(name: &str, raw: Option<&str>) -> ServerResult<Vec<String>> {
    let Some(raw) = present(raw) else {
        return Ok(Vec::new());
    };
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let value = part.trim();
        if value.is_empty() {
            return Err(invalid(name, format!("empty alternative in {raw:?}")));
        }
        if value.chars().count() > MAX_VALUE_CHARS {
            return Err(invalid(
                name,
                format!("a value is longer than {MAX_VALUE_CHARS} characters"),
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(invalid(name, "values must not contain control characters"));
        }
        if !out.iter().any(|existing| existing == value) {
            out.push(value.to_string());
        }
    }
    if out.len() > MAX_ALTERNATIVES {
        return Err(invalid(
            name,
            format!("more than {MAX_ALTERNATIVES} alternatives"),
        ));
    }
    Ok(out)
}

/// Parse an enumerated list parameter. `None` from `map` marks the value
/// that means "no filter" (`all`); it clears the list.
fn parse_enum_list<T: PartialEq>(
    name: &str,
    raw: Option<&str>,
    expected: &str,
    map: impl Fn(&str) -> Option<Option<T>>,
) -> ServerResult<Vec<T>> {
    let mut out = Vec::new();
    let mut unrestricted = false;
    for value in split_list(name, raw)? {
        match map(&value.to_ascii_lowercase()) {
            Some(Some(item)) => {
                if !out.contains(&item) {
                    out.push(item);
                }
            }
            Some(None) => unrestricted = true,
            None => return Err(invalid(name, format!("{value:?} is not one of {expected}"))),
        }
    }
    Ok(if unrestricted { Vec::new() } else { out })
}

fn parse_instant(name: &str, raw: Option<&str>) -> ServerResult<Option<DateTime<Utc>>> {
    let Some(value) = present(raw) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(value)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| {
            invalid(
                name,
                format!("{value:?} is not an RFC 3339 timestamp such as 2026-10-01T04:00:00Z"),
            )
        })
}

impl SessionsRequest {
    /// Validate raw parameters. Any invalid value is a
    /// [`ServerError::BadRequest`] naming the parameter.
    pub fn parse(params: &ChatHistorySessionsParams) -> ServerResult<Self> {
        let mut kinds = parse_enum_list(
            "kind",
            params.kind.as_deref(),
            "all, coding, chat",
            |v| match v {
                "all" | "both" => Some(None),
                "coding" | "code" | "tasks" => Some(Some(SessionKind::Coding)),
                "chat" | "chats" | "conversations" => Some(Some(SessionKind::Chat)),
                _ => None,
            },
        )?;
        // Both kinds is no kind filter.
        if kinds.len() > 1 {
            kinds.clear();
        }
        let kind_label = match kinds.as_slice() {
            [SessionKind::Coding] => "coding",
            [SessionKind::Chat] => "chat",
            _ => "all",
        };

        let mut origins = parse_enum_list(
            "origin",
            params.origin.as_deref(),
            "human, agent_ask, all",
            |v| match v {
                "all" => Some(None),
                "human" | "human_only" => Some(Some(ChatOriginKind::Human)),
                "agent_ask" | "agent_ask_only" => Some(Some(ChatOriginKind::AgentAsk)),
                _ => None,
            },
        )?;
        if origins.len() > 1 {
            origins.clear();
        }
        // Backward compatibility: a chat-only list without an explicit
        // origin shows human chats only, as before the structured filters
        // existed (§5: agent consultations are hidden from the chat view by
        // default). `origin=all` or `origin=human,agent_ask` shows both.
        if origins.is_empty() && present(params.origin.as_deref()).is_none() && kind_label == "chat"
        {
            origins.push(ChatOriginKind::Human);
        }

        let has = parse_enum_list(
            "has",
            params.has.as_deref(),
            "citations, attachments",
            |v| match v {
                "citations" => Some(Some(ChatHistoryHasFeature::Citations)),
                "attachments" => Some(Some(ChatHistoryHasFeature::Attachments)),
                _ => None,
            },
        )?;

        let limit = match present(params.limit.as_deref()) {
            None => DEFAULT_LIMIT,
            Some(raw) => raw
                .parse::<usize>()
                .map_err(|_| invalid("limit", format!("{raw:?} is not a non-negative integer")))?
                .clamp(1, MAX_LIMIT),
        };

        let filter = ChatHistoryFilter {
            kinds,
            providers: split_list("provider", params.provider.as_deref())?,
            not_providers: split_list("not_provider", params.not_provider.as_deref())?,
            accounts: split_list("account", params.account.as_deref())?,
            profiles: split_list("profile", params.profile.as_deref())?,
            origins,
            model_prefixes: split_list("model", params.model.as_deref())?,
            updated_after: parse_instant("after", params.after.as_deref())?,
            updated_before: parse_instant("before", params.before.as_deref())?,
            has,
        };

        Ok(Self {
            filter,
            text: present(params.q.as_deref()).map(ToOwned::to_owned),
            limit,
            kind_label,
        })
    }

    /// Whether coding sessions can be in the result (so live coding
    /// sessions are worth indexing first).
    pub fn may_include_coding(&self) -> bool {
        self.filter.kinds.is_empty() || self.filter.kinds.contains(&SessionKind::Coding)
    }
}

/// Answer a validated sessions request from `store`, through the
/// chat-session seam (`ah_local_db::history::ChatSessionStore`, SDS3 cutover
/// step 2).
pub async fn sessions_response(
    store: &dyn ChatSessionStore,
    request: &SessionsRequest,
) -> ServerResult<ChatHistorySessionsResponse> {
    let found = if let Some(text) = request.text.as_deref() {
        Found::Hits(
            store
                .search_sessions_structured(text, &request.filter, request.limit)
                .await
                .map_err(map_chat_history_err)?,
        )
    } else {
        Found::Sessions(
            store
                .list_sessions_structured(&request.filter, request.limit)
                .await
                .map_err(map_chat_history_err)?,
        )
    };
    Ok(respond(request, found))
}

/// [`sessions_response`] over the SDS8 store, decrypting through
/// `decryptor`, so a test can observe which rows are decrypted.
#[cfg(test)]
async fn sessions_response_with(
    store: &EncryptedChatHistoryStore,
    request: &SessionsRequest,
    decryptor: &dyn ChatSessionRowDecryptor,
) -> ServerResult<ChatHistorySessionsResponse> {
    let found = if let Some(text) = request.text.as_deref() {
        Found::Hits(
            store
                .search_sessions_structured_with(text, &request.filter, request.limit, decryptor)
                .await
                .map_err(map_chat_history_err)?,
        )
    } else {
        Found::Sessions(
            store
                .list_sessions_structured_with(&request.filter, request.limit, decryptor)
                .await
                .map_err(map_chat_history_err)?,
        )
    };
    Ok(respond(request, found))
}

/// What a sessions request found: ranked hits of a search, or the sessions
/// of a listing.
enum Found {
    Hits(Vec<ah_local_db::ChatStructuredSearchHit>),
    Sessions(Vec<ah_local_db::DecryptedChatSession>),
}

/// The response for what a request found.
fn respond(request: &SessionsRequest, found: Found) -> ChatHistorySessionsResponse {
    let sessions = match found {
        Found::Hits(hits) => hits
            .into_iter()
            .map(|found| {
                let mut item = item_from_decrypted(found.session);
                item.snippet = Some(found.hit.snippet.clone());
                item.matched_snippet = Some(found.hit.snippet.clone());
                item.preview_snippet = found.hit.snippet;
                item.score = Some(found.hit.bm25_score);
                item
            })
            .collect::<Vec<_>>(),
        Found::Sessions(sessions) => sessions.into_iter().map(item_from_decrypted).collect(),
    };

    let total = sessions.len();
    ChatHistorySessionsResponse {
        items: sessions.clone(),
        sessions,
        total,
        kind: request.kind_label.to_string(),
        query: request.text.clone(),
    }
}

/// The daemon's model-facet cache.
///
/// It is a process-wide static rather than an `AppState` field for two
/// reasons. `AppState` is built by struct literal at about 25 sites across
/// several crates and test suites, so a new field would touch all of them for
/// a cache no other handler uses. And the static is sound without per-daemon
/// scoping: the store is reopened per request, and every entry is keyed by the
/// store's identity and an exact fingerprint of its model-relevant content
/// (see [`ChatModelFacetCache`]), so a lookup can never return facets computed
/// for another database or for an earlier state of this one. At worst two
/// stores sharing a process evict each other's single entry.
fn model_facet_cache() -> &'static ChatModelFacetCache {
    static CACHE: OnceLock<ChatModelFacetCache> = OnceLock::new();
    CACHE.get_or_init(ChatModelFacetCache::new)
}

/// `GET /api/v1/chat-history/facets`
///
/// Providers, accounts and profiles (each with its provider) and models,
/// with session counts, for completion in the sidebar search. Carries no
/// titles, snippets or turn content.
pub async fn get_facets(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
) -> ServerResult<Json<ChatHistoryFacets>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(principal)| principal),
        &audience,
    );
    let store =
        open_session_store_for_tenant(&state, tenant.as_ref(), principal.as_ref(), &audience)
            .await?;
    let _ = index_recorded_sessions(&state, store.scope().org_id()).await;
    let facets = store.facets(model_facet_cache()).await.map_err(map_chat_history_err)?;
    Ok(Json(facets))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use super::*;
    use ah_local_db::{
        ChatAeadCipher, ChatCitation, ChatConversationPayload, ChatHistoryResult, ChatOrigin,
        ChatOriginFilter, ChatRole, ChatSessionAccount, ChatSurface, ChatTurn,
        CodingSessionIndexInput, Database, DecryptedChatSession, EncryptedSessionRow,
        SessionKindFilter, SymmetricKey, UpsertChatSessionRequest,
    };
    use axum::extract::Query;
    use axum::http::{StatusCode, Uri};
    use axum::response::IntoResponse;

    /// Invented fixture: one chat session.
    struct Fixture {
        id: &'static str,
        provider: &'static str,
        profile: &'static str,
        account: Option<&'static str>,
        ask: bool,
        model: Option<&'static str>,
        updated_at: &'static str,
        title: &'static str,
        turns: Vec<ChatTurn>,
    }

    fn turn(index: u32, role: ChatRole, content: &str, citations: Vec<ChatCitation>) -> ChatTurn {
        ChatTurn {
            turn_index: index,
            role,
            content: content.to_string(),
            created_at: None,
            model: None,
            citations,
        }
    }

    fn citation(kind: Option<&str>, title: &str) -> ChatCitation {
        ChatCitation {
            index: 1,
            url: kind.is_none().then(|| "https://example.test/lighthouse-ledger".to_string()),
            title: Some(title.to_string()),
            cited_text: None,
            kind: kind.map(ToOwned::to_owned),
        }
    }

    fn fixtures() -> Vec<Fixture> {
        vec![
            Fixture {
                id: "s-chatgpt-1",
                provider: "chatgpt",
                profile: "Profile 1",
                account: Some("ada@example.test"),
                ask: false,
                model: Some("gpt-5"),
                updated_at: "2026-09-10T09:00:00.000Z",
                title: "Tuning the copper kettle thermostat",
                turns: vec![
                    turn(
                        0,
                        ChatRole::User,
                        "Why does the copper kettle overshoot its setpoint?",
                        vec![],
                    ),
                    turn(
                        1,
                        ChatRole::Assistant,
                        "Thermal lag in the copper kettle base causes it [1].",
                        vec![citation(None, "Kettle thermal lag primer")],
                    ),
                ],
            },
            Fixture {
                id: "s-claude-1",
                provider: "claude",
                profile: "Work",
                account: Some("grace@example.test"),
                ask: false,
                model: Some("claude-opus-4-1"),
                updated_at: "2026-10-02T09:00:00.000Z",
                title: "Zebrafish tank cycling schedule",
                turns: vec![
                    turn(
                        0,
                        ChatRole::User,
                        "Plan a zebrafish tank cycling schedule.\n\n*Attachment: tank-log.csv (text/csv, 1.2 KB)*",
                        vec![],
                    ),
                    turn(
                        1,
                        ChatRole::Assistant,
                        "Cycle the zebrafish tank for four weeks first.",
                        vec![],
                    ),
                ],
            },
            Fixture {
                id: "s-gemini-1",
                provider: "gemini",
                profile: "Profile 1",
                account: Some("ada@example.test"),
                ask: true,
                model: Some("gemini-2.5-pro"),
                updated_at: "2026-10-05T09:00:00.000Z",
                title: "Zebrafish larvae feeding consult",
                turns: vec![turn(
                    0,
                    ChatRole::User,
                    "What do zebrafish larvae eat in week one?",
                    vec![],
                )],
            },
            Fixture {
                id: "s-grok-1",
                provider: "grok",
                profile: "default",
                account: None,
                ask: false,
                model: None,
                updated_at: "2026-10-10T09:00:00.000Z",
                title: "Reading the orchard frost report",
                turns: vec![turn(
                    0,
                    ChatRole::Assistant,
                    "The orchard frost report you uploaded predicts a hard freeze [1].",
                    vec![citation(Some("file"), "orchard-frost-report.pdf")],
                )],
            },
            Fixture {
                id: "s-claude-2",
                provider: "claude",
                profile: "Personal",
                account: Some("ada@example.test"),
                ask: true,
                model: Some("claude-sonnet-4-5"),
                updated_at: "2026-08-01T09:00:00.000Z",
                title: "Sourdough starter hydration ratios",
                turns: vec![turn(
                    0,
                    ChatRole::User,
                    "Compare sourdough starter hydration ratios.",
                    vec![],
                )],
            },
        ]
    }

    const CODING_ID: &str = "s-coding-1";
    const CODING_TITLE: &str = "Refactor the zebrafish telemetry parser";
    const CODING_TURN: &str = "Split the zebrafish telemetry parser into streaming stages.";

    async fn seeded_store() -> (Database, EncryptedChatHistoryStore) {
        let db = Database::open_in_memory().await.expect("in-memory DB");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([0x37; 32]),
        )
        .await
        .expect("open store");
        for fixture in fixtures() {
            upsert_fixture(&store, &fixture).await;
        }
        store
            .index_coding_session(&CodingSessionIndexInput {
                session_id: CODING_ID.to_string(),
                task_id: Some("task-coding-1".to_string()),
                agent_name: "claude-code".to_string(),
                model: Some("claude-sonnet-4".to_string()),
                title: CODING_TITLE.to_string(),
                working_dir: None,
                ahr_path: None,
                created_at: "2026-10-12T08:00:00.000Z".to_string(),
                updated_at: "2026-10-12T09:00:00.000Z".to_string(),
                turns: vec![turn(0, ChatRole::User, CODING_TURN, vec![])],
            })
            .await
            .expect("index coding session");
        (db, store)
    }

    /// The account of a fixture (HBR8, `specs/Chat-History-Sync-State.md`
    /// §4.1): a chat session of a backfill provider is stored under its
    /// account key. The invented id has the provider's shape (§4.1.2) and is
    /// derived from the fixture's email (its id when it has none), so the
    /// fixtures of one email share one account.
    fn fixture_account(fixture: &Fixture) -> Option<ChatSessionAccount> {
        if !ah_local_db::chat_history::is_sync_provider(fixture.provider) {
            return None;
        }
        let seed = fixture.account.unwrap_or(fixture.id);
        // FNV-1a, twice with different offsets: 32 hex digits from the seed.
        let fnv = |offset: u64| {
            seed.bytes().fold(offset, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            })
        };
        let hex = format!(
            "{:016x}{:016x}",
            fnv(0xcbf2_9ce4_8422_2325),
            fnv(0x84222325cbf29ce4)
        );
        let id = match fixture.provider {
            "chatgpt" => format!("user-{}", &hex[..24]),
            "gemini" => hex.bytes().take(21).map(|b| char::from(b'0' + b % 10)).collect(),
            _ => format!(
                "{}-{}-{}-{}-{}",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            ),
        };
        Some(ChatSessionAccount {
            account_key: ah_local_db::chat_history::account_key_for_id(&id),
            label: fixture.account.map(str::to_string),
        })
    }

    async fn upsert_fixture(store: &EncryptedChatHistoryStore, fixture: &Fixture) {
        let mut extra_metadata = BTreeMap::new();
        if let Some(account) = fixture.account {
            extra_metadata.insert("account_email".to_string(), account.to_string());
        }
        let origin = if fixture.ask {
            ChatOrigin::AgentAsk {
                in_agent_shell: true,
                incognito: false,
                ahr_session_id: None,
                ahr_path: None,
            }
        } else {
            ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            }
        };
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: fixture.id.to_string(),
                provider: fixture.provider.to_string(),
                profile_name: fixture.profile.to_string(),
                provider_conversation_id: Some(format!("conv-{}", fixture.id)),
                origin,
                cipher: ChatAeadCipher::Aes256Gcm,
                source: None,
                account: fixture_account(fixture),
                created_at: fixture.updated_at.to_string(),
                updated_at: fixture.updated_at.to_string(),
                payload: ChatConversationPayload {
                    title: fixture.title.to_string(),
                    provider_url: None,
                    model: fixture.model.map(ToOwned::to_owned),
                    turns: fixture.turns.clone(),
                    extra_metadata,
                },
            })
            .await
            .expect("upsert fixture");
    }

    fn params(query: &str) -> ChatHistorySessionsParams {
        let uri: Uri = format!("/api/v1/chat-history/sessions?{query}").parse().expect("uri");
        Query::<ChatHistorySessionsParams>::try_from_uri(&uri).expect("query").0
    }

    async fn ids_with(
        store: &EncryptedChatHistoryStore,
        query: &str,
        decryptor: &dyn ChatSessionRowDecryptor,
    ) -> Vec<String> {
        let request = SessionsRequest::parse(&params(query))
            .unwrap_or_else(|err| panic!("{query}: rejected: {err}"));
        sessions_response_with(store, &request, decryptor)
            .await
            .unwrap_or_else(|err| panic!("{query}: failed: {err}"))
            .items
            .into_iter()
            .map(|item| item.session_id)
            .collect()
    }

    /// Decrypts through the store and records every row it is handed.
    struct CountingDecryptor<'a> {
        inner: &'a EncryptedChatHistoryStore,
        decrypted: Mutex<Vec<String>>,
    }

    impl<'a> CountingDecryptor<'a> {
        fn new(inner: &'a EncryptedChatHistoryStore) -> Self {
            Self {
                inner,
                decrypted: Mutex::new(Vec::new()),
            }
        }

        fn take(&self) -> BTreeSet<String> {
            std::mem::take(&mut *self.decrypted.lock().expect("lock")).into_iter().collect()
        }
    }

    impl ChatSessionRowDecryptor for CountingDecryptor<'_> {
        fn decrypt_row(
            &self,
            row: EncryptedSessionRow<'_>,
        ) -> ChatHistoryResult<DecryptedChatSession> {
            self.decrypted.lock().expect("lock").push(row.session_id()?);
            self.inner.decrypt_row(row)
        }
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn chat_history_sessions_structured_filters() {
        let (_db, store) = seeded_store().await;

        // Listing (no `q`): exact ids, newest first.
        let list_cases: &[(&str, &[&str])] = &[
            (
                "",
                &[
                    "s-coding-1",
                    "s-grok-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            (
                "kind=all",
                &[
                    "s-coding-1",
                    "s-grok-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            (
                "kind=coding,chat",
                &[
                    "s-coding-1",
                    "s-grok-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            ("kind=coding", &["s-coding-1"]),
            // Backward-compatible default: chat without origin is human only.
            ("kind=chat", &["s-grok-1", "s-claude-1", "s-chatgpt-1"]),
            (
                "kind=chat&origin=human,agent_ask",
                &[
                    "s-grok-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            (
                "kind=chat&origin=all",
                &[
                    "s-grok-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            ("kind=chat&origin=agent_ask", &["s-gemini-1", "s-claude-2"]),
            ("provider=claude", &["s-claude-1", "s-claude-2"]),
            (
                "provider=CLAUDE,gemini",
                &["s-gemini-1", "s-claude-1", "s-claude-2"],
            ),
            ("provider=claude-code", &["s-coding-1"]),
            (
                "not_provider=grok",
                &[
                    "s-coding-1",
                    "s-gemini-1",
                    "s-claude-1",
                    "s-chatgpt-1",
                    "s-claude-2",
                ],
            ),
            (
                "not_provider=grok,claude",
                &["s-coding-1", "s-gemini-1", "s-chatgpt-1"],
            ),
            (
                "provider=claude,gemini&not_provider=gemini",
                &["s-claude-1", "s-claude-2"],
            ),
            (
                "account=ADA@example.test",
                &["s-gemini-1", "s-chatgpt-1", "s-claude-2"],
            ),
            (
                "account=ada@example.test,grace@example.test",
                &["s-gemini-1", "s-claude-1", "s-chatgpt-1", "s-claude-2"],
            ),
            ("account=ada@example", &[]),
            ("profile=profile%201", &["s-gemini-1", "s-chatgpt-1"]),
            ("profile=Work,personal", &["s-claude-1", "s-claude-2"]),
            ("origin=agent_ask", &["s-gemini-1", "s-claude-2"]),
            (
                "origin=human",
                &["s-coding-1", "s-grok-1", "s-claude-1", "s-chatgpt-1"],
            ),
            ("model=claude", &["s-coding-1", "s-claude-1", "s-claude-2"]),
            ("model=Claude-Sonnet", &["s-coding-1", "s-claude-2"]),
            ("model=gpt,gemini", &["s-gemini-1", "s-chatgpt-1"]),
            ("model=sonnet", &[]),
            (
                "after=2026-10-02T09:00:00Z",
                &["s-coding-1", "s-grok-1", "s-gemini-1", "s-claude-1"],
            ),
            (
                "before=2026-10-10T09:00:00Z",
                &["s-gemini-1", "s-claude-1", "s-chatgpt-1", "s-claude-2"],
            ),
            (
                "after=2026-10-02T09:00:00Z&before=2026-10-10T09:00:00Z",
                &["s-gemini-1", "s-claude-1"],
            ),
            // An offset is converted to UTC: 05:00-04:00 is 09:00Z.
            (
                "after=2026-10-02T05:00:00-04:00&before=2026-10-05T09:00:00.001Z",
                &["s-gemini-1", "s-claude-1"],
            ),
            ("has=citations", &["s-grok-1", "s-chatgpt-1"]),
            ("has=attachments", &["s-grok-1", "s-claude-1"]),
            (
                "has=citations,attachments",
                &["s-grok-1", "s-claude-1", "s-chatgpt-1"],
            ),
            (
                "provider=claude,gemini&origin=agent_ask&model=claude",
                &["s-claude-2"],
            ),
            (
                "account=ada@example.test&not_provider=gemini&after=2026-09-01T00:00:00Z",
                &["s-chatgpt-1"],
            ),
            (
                "kind=chat&origin=all&has=attachments&not_provider=grok",
                &["s-claude-1"],
            ),
            ("limit=2", &["s-coding-1", "s-grok-1"]),
            ("model=claude&limit=1", &["s-coding-1"]),
        ];
        for (query, expected) in list_cases {
            let got = ids_with(&store, query, &store).await;
            assert_eq!(got, *expected, "list `{query}`");
        }

        // Search (`q`): ranked, so compare as sets.
        let search_cases: &[(&str, &[&str])] = &[
            ("q=zebrafish", &["s-claude-1", "s-gemini-1", "s-coding-1"]),
            ("q=zebrafish&provider=claude", &["s-claude-1"]),
            ("q=zebrafish&kind=coding", &["s-coding-1"]),
            ("q=zebrafish&kind=chat", &["s-claude-1"]),
            (
                "q=zebrafish&not_provider=gemini,claude-code",
                &["s-claude-1"],
            ),
            ("q=zebrafish&model=gemini", &["s-gemini-1"]),
            ("q=zebrafish&origin=agent_ask", &["s-gemini-1"]),
            ("q=zebrafish&has=attachments", &["s-claude-1"]),
            ("q=zebrafish&account=ADA@example.test", &["s-gemini-1"]),
            (
                "q=zebrafish&after=2026-10-03T00:00:00Z",
                &["s-gemini-1", "s-coding-1"],
            ),
            ("q=kettle&before=2026-09-10T09:00:00Z", &[]),
        ];
        for (query, expected) in search_cases {
            let got: BTreeSet<String> = ids_with(&store, query, &store).await.into_iter().collect();
            assert_eq!(got, set(expected), "search `{query}`");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn chat_history_post_decryption_filters_only_touch_survivors() {
        let (_db, store) = seeded_store().await;
        let counting = CountingDecryptor::new(&store);

        // Listing: provider runs in SQL, so only the two claude rows are
        // decrypted, and model then keeps one of them.
        let got = ids_with(&store, "provider=claude&model=claude-sonnet", &counting).await;
        assert_eq!(got, ["s-claude-2"]);
        assert_eq!(counting.take(), set(&["s-claude-1", "s-claude-2"]));

        let got = ids_with(&store, "kind=coding&has=citations", &counting).await;
        assert!(got.is_empty());
        assert_eq!(counting.take(), set(&[CODING_ID]));

        let got = ids_with(
            &store,
            "account=ada@example.test&origin=agent_ask&model=gemini",
            &counting,
        )
        .await;
        assert_eq!(got, ["s-gemini-1"]);
        assert_eq!(counting.take(), set(&["s-gemini-1", "s-claude-2"]));

        // Search: every stored session is a candidate (this in-memory store
        // keeps no index, SDS30), and only the one the routing filters keep
        // is decrypted.
        let got = ids_with(
            &store,
            "q=zebrafish&provider=gemini&model=gemini",
            &counting,
        )
        .await;
        assert_eq!(got, ["s-gemini-1"]);
        assert_eq!(counting.take(), set(&["s-gemini-1"]));

        // Control: without routing filters every row is decrypted, so the
        // counter does see rows that SQL does not exclude.
        let got = ids_with(&store, "model=gpt", &counting).await;
        assert_eq!(got, ["s-chatgpt-1"]);
        assert_eq!(counting.take().len(), 6);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn chat_history_facets_have_no_content() {
        let (_db, store) = seeded_store().await;
        let facets = store.facets(&ChatModelFacetCache::new()).await.expect("facets");

        // Expected counts, recomputed from the decrypted store.
        let all = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 1000)
            .await
            .expect("list all");
        assert_eq!(all.len(), 6);
        let mut providers = BTreeMap::<String, u64>::new();
        let mut accounts = BTreeMap::<(String, String), u64>::new();
        let mut profiles = BTreeMap::<(String, String), u64>::new();
        let mut models = BTreeMap::<String, u64>::new();
        for session in &all {
            *providers.entry(session.provider.clone()).or_default() += 1;
            if let Some(account) = session.account_email() {
                *accounts.entry((account.to_string(), session.provider.clone())).or_default() += 1;
            }
            // Coding sessions have no browser profile.
            if session.session_kind() == SessionKind::Chat {
                *profiles
                    .entry((session.profile_name.clone(), session.provider.clone()))
                    .or_default() += 1;
            }
            if let Some(model) = &session.summary.model {
                *models.entry(model.clone()).or_default() += 1;
            }
        }
        let got_providers: BTreeMap<String, u64> =
            facets.providers.iter().map(|f| (f.value.clone(), f.count)).collect();
        let got_accounts: BTreeMap<(String, String), u64> = facets
            .accounts
            .iter()
            .map(|f| ((f.value.clone(), f.provider.clone()), f.count))
            .collect();
        let got_profiles: BTreeMap<(String, String), u64> = facets
            .profiles
            .iter()
            .map(|f| ((f.value.clone(), f.provider.clone()), f.count))
            .collect();
        let got_models: BTreeMap<String, u64> =
            facets.models.iter().map(|f| (f.value.clone(), f.count)).collect();
        assert_eq!(got_providers, providers);
        assert_eq!(got_accounts, accounts);
        assert_eq!(got_profiles, profiles);
        assert_eq!(got_models, models);
        assert_eq!(got_providers.get("claude"), Some(&2));
        assert_eq!(facets.providers[0].value, "claude", "ordered by count");
        assert_eq!(got_models.len(), 5);
        assert!(
            facets.profiles.iter().all(|p| p.provider != "claude-code"),
            "coding sessions offer no profile: {:?}",
            facets.profiles
        );

        // The serialized response names no title, snippet, turn or citation
        // text of any fixture.
        let json = serde_json::to_string(&facets).expect("serialize");
        let mut forbidden: Vec<String> = Vec::new();
        for session in &all {
            forbidden.push(session.summary.title.clone());
            forbidden.push(session.summary.preview_snippet.clone());
            for turn in &session.payload.turns {
                forbidden.push(turn.content.clone());
                forbidden.extend(
                    turn.content
                        .split_whitespace()
                        .filter(|w| w.len() >= 8)
                        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string()),
                );
                forbidden.extend(turn.citations.iter().filter_map(|c| c.title.clone()));
            }
        }
        forbidden.retain(|text| text.len() >= 8);
        assert!(
            forbidden.len() > 20,
            "vacuity guard: {} probes",
            forbidden.len()
        );
        for text in &forbidden {
            assert!(!json.contains(text.as_str()), "facets leak {text:?}");
        }
        for key in ["title", "snippet", "content", "turns"] {
            assert!(!json.contains(key), "facets carry a {key:?} field");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn chat_history_facets_cache_invalidated_on_write() {
        let (db, store) = seeded_store().await;
        let cache = ChatModelFacetCache::new();

        let before = store.facets(&cache).await.expect("facets");
        assert!(before.models.iter().all(|m| m.value != "nimbus-7b"));
        let computed = cache.computations();
        assert_eq!(computed, 1);

        // Unchanged store: served from the cache.
        let again = store.facets(&cache).await.expect("facets");
        assert_eq!(again, before);
        assert_eq!(cache.computations(), computed, "no write, no recomputation");

        upsert_fixture(
            &store,
            &Fixture {
                id: "s-new-1",
                provider: "claude",
                profile: "Work",
                account: Some("grace@example.test"),
                ask: false,
                model: Some("nimbus-7b"),
                updated_at: "2026-10-15T09:00:00.000Z",
                title: "Weatherproofing the garden shed",
                turns: vec![turn(
                    0,
                    ChatRole::User,
                    "How do I weatherproof a garden shed?",
                    vec![],
                )],
            },
        )
        .await;

        let after = store.facets(&cache).await.expect("facets");
        assert!(
            cache.computations() > computed,
            "the write must invalidate the cache"
        );
        let nimbus = after.models.iter().find(|m| m.value == "nimbus-7b");
        assert_eq!(nimbus.map(|m| m.count), Some(1));
        let claude = after.providers.iter().find(|p| p.value == "claude");
        assert_eq!(claude.map(|p| p.count), Some(3));

        // An update that keeps the row count and every `last_synced_at`
        // unchanged, as a second process writing within the same millisecond
        // would, still invalidates the cache: change the model of an existing
        // session, then restore the row's old `last_synced_at`.
        let computed = cache.computations();
        let synced_before: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT session_id, last_synced_at FROM chat_sessions ORDER BY session_id",
        )
        .fetch_all(db.pool())
        .await
        .expect("read last_synced_at");
        let mut renamed = fixtures().into_iter().find(|f| f.id == "s-chatgpt-1").expect("fixture");
        renamed.model = Some("aurora-3");
        upsert_fixture(&store, &renamed).await;
        let old_synced = synced_before
            .iter()
            .find(|(id, _)| id == "s-chatgpt-1")
            .and_then(|(_, synced)| synced.clone())
            .expect("s-chatgpt-1 was synced");
        sqlx::query("UPDATE chat_sessions SET last_synced_at = ? WHERE session_id = ?")
            .bind(&old_synced)
            .bind("s-chatgpt-1")
            .execute(db.pool())
            .await
            .expect("restore last_synced_at");
        let synced_after: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT session_id, last_synced_at FROM chat_sessions ORDER BY session_id",
        )
        .fetch_all(db.pool())
        .await
        .expect("read last_synced_at");
        assert_eq!(
            synced_after, synced_before,
            "count and timestamps unchanged"
        );

        let updated = store.facets(&cache).await.expect("facets");
        assert_eq!(
            cache.computations(),
            computed + 1,
            "the update must invalidate the cache"
        );
        let models: BTreeMap<String, u64> =
            updated.models.iter().map(|m| (m.value.clone(), m.count)).collect();
        assert_eq!(models.get("aurora-3"), Some(&1));
        assert_eq!(models.get("gpt-5"), None, "the replaced model is gone");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn chat_history_sessions_rejects_invalid_values_naming_parameter() {
        let cases: &[(&str, &str)] = &[
            ("kind=bogus", "kind"),
            ("kind=chat,", "kind"),
            ("origin=ask", "origin"),
            ("origin=robot", "origin"),
            ("has=images", "has"),
            ("after=2026-10-01", "after"),
            ("after=2026-10-01T00:00:00Z,2026-11-01T00:00:00Z", "after"),
            ("before=yesterday", "before"),
            ("limit=abc", "limit"),
            ("limit=-1", "limit"),
            ("provider=claude,", "provider"),
            ("not_provider=,grok", "not_provider"),
            ("account=a@example.test,,b@example.test", "account"),
            ("profile=Work,%20", "profile"),
            ("model=gpt%01", "model"),
        ];
        for (query, name) in cases {
            let err = SessionsRequest::parse(&params(query))
                .err()
                .unwrap_or_else(|| panic!("`{query}` must be rejected"));
            let ServerError::BadRequest(message) = &err else {
                panic!("`{query}`: expected BadRequest, got {err:?}");
            };
            assert!(
                message.contains(&format!("parameter `{name}`")),
                "`{query}`: message {message:?} must name `{name}`"
            );
            let response = err.into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "`{query}`");
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await.expect("body");
            // A problem-details document whose `detail` names the parameter.
            let body: serde_json::Value = serde_json::from_slice(&body)
                .unwrap_or_else(|err| panic!("`{query}`: body is not JSON: {err}"));
            assert_eq!(body["status"], 400, "`{query}`: body {body}");
            let detail = body["detail"].as_str().unwrap_or_default();
            assert!(
                detail.contains(&format!("parameter `{name}`")),
                "`{query}`: detail {detail:?} must name `{name}`"
            );
        }

        // Empty parameters do not filter, and are not errors.
        let request = SessionsRequest::parse(&params("provider=&kind=&after=&limit=")).expect("ok");
        assert_eq!(request.filter, ChatHistoryFilter::default());
        assert_eq!(request.limit, DEFAULT_LIMIT);
        assert_eq!(
            SessionsRequest::parse(&params("limit=9999")).expect("ok").limit,
            MAX_LIMIT
        );
    }
}
