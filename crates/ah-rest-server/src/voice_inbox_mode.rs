// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox voice mode's call on the hub (VCP-M1f): `specs/Voice-Channel.md`
//! § The Inbox Voice Mode, `specs/REST-Service/API.md` § Voice Input, TTS,
//! and Calls (`/voice/inbox-mode`, `/manager/inbox-items/{itemId}/brief`),
//! and `specs/Manager-Agent.md` FM-AREQ25 (the `inbox_item_brief_needed`
//! event).
//!
//! - **Turning the mode on** (`POST /api/v1/voice/inbox-mode`, naming the
//!   surface) reads the caller's waiting items in the inbox's own order and
//!   opens one call of `kind: inbox` on the call engine, with the items in
//!   that order (an explicit `order`, so the engine keeps it). Turning the
//!   mode on is the answer, so the call never rings: it is bound to the
//!   surface at once, and the engine is told `answer` when that surface's
//!   media socket attaches (`crate::voice_engine`). One inbox call runs per
//!   tenant at a time.
//! - **Each item's brief is asked of the Manager by an event,** never a REST
//!   call (fm-mgr, 2026-12-14): `inbox_item_brief_needed` for item 1 and
//!   item 2 when the mode starts, and for item k+1 when item k becomes
//!   current (the engine's `item` event), so the next item's brief is
//!   written while the current one is discussed. The event is handed to the
//!   Manager's [`ManagerLlm::respond`], which in a configured Manager is an
//!   event fork seeded from its journal (`crate::manager_session`). The
//!   brief it writes is stored here, by item and the item revision it
//!   describes, and read at `GET /api/v1/manager/inbox-items/{itemId}/brief`.
//! - **An item without the Manager's brief** (none written in time, or no
//!   Manager at all) opens from its own summary and says so first
//!   ([`NOT_BRIEFED`]); its `brief_source` is `item_summary`. Nothing passes
//!   the summary off as the Manager's brief.
//! - **Turning it off** (`DELETE`) hangs the call up at once, mid-item
//!   included, as `user_requested`.
//!
//! The briefs and the active calls live in memory, as the hub's answered
//! calls do: a restarted hub has no call to continue, and a brief is written
//! again when an item comes up in a later run.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_areq_ledger::journal;
use ah_manager_agent::decision::{ManagerLlm, ManagerSituation};
use ah_rest_api_contract::InboxItem;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::state::AppState;
use crate::voice_engine::EngineCall;

/// What an item without the Manager's brief opens with
/// (`specs/Voice-Channel.md` § The Inbox Voice Mode, Briefs).
pub const NOT_BRIEFED: &str =
    "The Manager hasn't briefed this one yet; here is what the item says.";
/// The event's prompt template, under `agents/manager/`.
pub const BRIEF_TEMPLATE: &str = "Inbox-Item-Brief";
/// The event's name (`specs/Manager-Agent.md` FM-AREQ25).
pub const BRIEF_EVENT: &str = "inbox_item_brief_needed";
/// The longest brief kept, in bytes: a call request's limit.
pub const MAX_BRIEF: usize = 64 * 1024;

/// A brief the Manager wrote for an inbox item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxBrief {
    pub item_id: String,
    pub brief: String,
    /// The item's state the brief describes ([`ModeItem::revision`]).
    pub item_revision: String,
    pub written_at: DateTime<Utc>,
}

/// One waiting item of an inbox voice mode call, in the call's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeItem {
    pub item_id: String,
    pub title: String,
    /// The inbox item's kind, as the inbox names it (`ended_turn`, …).
    pub kind: String,
    pub session_id: Option<String>,
    pub question: Option<String>,
    /// Why the item is where it is in the inbox.
    pub explanation: String,
    /// The item's state a brief describes: when it entered the inbox, and
    /// its question. A brief of another revision is stale.
    pub revision: String,
}

impl ModeItem {
    /// The mode's view of an inbox item.
    pub fn from_inbox(item: &InboxItem) -> Self {
        let question = item.question.clone().filter(|q| !q.trim().is_empty());
        let title = item
            .task_title
            .clone()
            .or_else(|| item.session.as_ref().and_then(|s| s.title.clone()))
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                question
                    .as_deref()
                    .and_then(|q| q.lines().next())
                    .map(|line| line.chars().take(80).collect())
            })
            .unwrap_or_else(|| "Inbox item".to_string());
        let kind = serde_json::to_value(item.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "item".to_string());
        let revision = format!(
            "{}#{:016x}",
            item.entered_at.to_rfc3339(),
            fnv1a(question.as_deref().unwrap_or(""))
        );
        Self {
            item_id: item.id.clone(),
            title,
            kind,
            session_id: item.session.as_ref().map(|s| s.id.clone()),
            question,
            explanation: item.explanation.clone(),
            revision,
        }
    }

    /// What the item says, for an opening without the Manager's brief.
    fn own_words(&self) -> String {
        self.question.clone().unwrap_or_else(|| {
            if self.explanation.trim().is_empty() {
                self.title.clone()
            } else {
                self.explanation.clone()
            }
        })
    }
}

/// The `inbox_item_brief_needed` event (`specs/Manager-Agent.md` FM-AREQ25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BriefNeeded {
    pub item_id: String,
    pub call_id: String,
    /// The item's place, 1-based: "Item `position` of `of`".
    pub position: usize,
    pub of: usize,
    /// The template the brief is written in.
    pub template: &'static str,
    pub item_revision: String,
}

/// The call of a tenant's inbox voice mode, while it runs.
#[derive(Debug)]
struct Active {
    call: Arc<EngineCall>,
    items: Vec<ModeItem>,
    /// The items (0-based) whose brief this call has asked for.
    asked: HashSet<usize>,
}

/// An inbox voice mode call, kept from its start: its items (a verdict's
/// `n` names one), whether it has ended, and the verdicts already handed to
/// the Manager.
#[derive(Debug)]
struct ModeCall {
    tenant: String,
    items: Vec<ModeItem>,
    /// The call has ended: a decided verdict is relayed at once.
    over: bool,
    /// The verdict numbers (1-based) already relayed.
    relayed: HashSet<u64>,
}

/// The hub's inbox voice mode calls and the briefs written for them.
#[derive(Debug, Default)]
pub struct InboxModes {
    /// (tenant, item id) → its brief.
    briefs: Mutex<HashMap<(String, String), InboxBrief>>,
    /// Tenant → its running inbox call.
    active: Mutex<HashMap<String, Active>>,
    /// Call id → every inbox call since the hub started (kept as the hub
    /// keeps its answered calls, in memory).
    calls: Mutex<HashMap<String, ModeCall>>,
}

/// The `inbox_verdict_confirmed` event (`specs/Manager-Agent.md` FM-AREQ25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerdictToRelay {
    pub call_id: String,
    /// The item's number in the call, 1-based (the verdict's `n`).
    pub n: u64,
    pub item_id: String,
    pub session_id: Option<String>,
    pub question: Option<String>,
    /// The verdict's confirmed text.
    pub decision: String,
}

/// The relay event's name (`specs/Manager-Agent.md` FM-AREQ25).
pub const RELAY_EVENT: &str = "inbox_verdict_confirmed";
/// The relay event's prompt template, under `agents/manager/`.
pub const RELAY_TEMPLATE: &str = "Relay-Inbox-Verdict";

/// The decision a verdict carries to relay, with its number: only one the
/// user confirmed. A delegated verdict is never relayed. The engine alone
/// marks it delegated, the hub has no record that the user delegated that
/// decision, and the read-back's Undo window (`specs/Voice-Channel.md` § The
/// Inbox Voice Mode) does not exist for it yet.
fn confirmed_decision(verdict: &crate::voice_engine::CallVerdict) -> Option<(u64, &str)> {
    use crate::voice_engine::VerdictState;
    match verdict.state {
        VerdictState::Confirmed => verdict.text.as_deref().map(|text| (verdict.n, text)),
        _ => None,
    }
}

impl InboxModes {
    /// The call has ended: each confirmed verdict not yet relayed is
    /// returned, marked relayed.
    fn end(&self, call: &EngineCall) -> Vec<VerdictToRelay> {
        let verdicts = call.verdicts();
        self.end_with(
            &call.call_id,
            verdicts.iter().filter_map(confirmed_decision),
        )
    }

    /// The call `call_id` has ended with these confirmed `decisions` (the
    /// verdict's number and text): each one not yet relayed is returned,
    /// marked relayed. A second end of the same call (a replayed `done`)
    /// returns only what was confirmed since.
    fn end_with<'a>(
        &self,
        call_id: &str,
        decisions: impl IntoIterator<Item = (u64, &'a str)>,
    ) -> Vec<VerdictToRelay> {
        let mut calls = self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = calls.get_mut(call_id) else {
            return Vec::new();
        };
        entry.over = true;
        decisions
            .into_iter()
            .filter_map(|(n, decision)| Self::take(entry, call_id, n, decision))
            .collect()
    }

    /// Marks verdict `n` of an ended call relayed and returns its event,
    /// unless it names no item or was relayed already. Every relay passes
    /// here under the `calls` lock, so a confirm racing the end relays once.
    fn take(entry: &mut ModeCall, call_id: &str, n: u64, decision: &str) -> Option<VerdictToRelay> {
        let index = usize::try_from(n.checked_sub(1)?).ok()?;
        let item = entry.items.get(index)?;
        if !entry.relayed.insert(n) {
            return None;
        }
        Some(VerdictToRelay {
            call_id: call_id.to_string(),
            n,
            item_id: item.item_id.clone(),
            session_id: item.session_id.clone(),
            question: item.question.clone(),
            decision: decision.to_string(),
        })
    }
}

/// Why the mode could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRefused {
    /// The tenant's inbox call is already running.
    AlreadyOn {
        call_id: String,
    },
    NothingWaits,
    /// No call engine is configured.
    NoEngine,
}

impl InboxModes {
    /// The brief of `item_id` the Manager wrote, of whatever revision.
    pub fn brief_of(&self, tenant: &str, item_id: &str) -> Option<InboxBrief> {
        self.briefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(tenant.to_string(), item_id.to_string()))
            .cloned()
    }

    /// The brief of `item`, when it describes the item's current revision.
    fn current_brief(&self, tenant: &str, item: &ModeItem) -> Option<InboxBrief> {
        self.brief_of(tenant, &item.item_id)
            .filter(|b| b.item_revision == item.revision)
    }

    fn store(&self, tenant: &str, brief: InboxBrief) {
        self.briefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((tenant.to_string(), brief.item_id.clone()), brief);
    }

    /// The tenant's running inbox call; one that has ended is forgotten.
    pub fn active_call(&self, tenant: &str) -> Option<Arc<EngineCall>> {
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match active.get(tenant) {
            Some(mode) if !mode.call.is_done() => Some(Arc::clone(&mode.call)),
            Some(_) => {
                active.remove(tenant);
                None
            }
            None => None,
        }
    }

    /// Marks item `index` of the tenant's call `call_id` as asked for and
    /// returns its event, unless it was asked for already, already has a
    /// current brief, or is past the last item.
    fn ask(&self, tenant: &str, call_id: &str, index: usize) -> Option<(BriefNeeded, ModeItem)> {
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mode = active.get_mut(tenant).filter(|m| m.call.call_id == call_id)?;
        let item = mode.items.get(index)?.clone();
        if self.current_brief(tenant, &item).is_some() || !mode.asked.insert(index) {
            return None;
        }
        Some((
            BriefNeeded {
                item_id: item.item_id.clone(),
                call_id: call_id.to_string(),
                position: index + 1,
                of: mode.items.len(),
                template: "call-brief",
                item_revision: item.revision.clone(),
            },
            item,
        ))
    }
}

/// The engine's `prepare` for an inbox call over `items`, in their order,
/// each with its current brief from `briefs` or, without one, its own words
/// headed by [`NOT_BRIEFED`].
pub fn prepare_frame(items: &[ModeItem], briefs: &dyn Fn(&ModeItem) -> Option<String>) -> Value {
    let entries: Vec<Value> = items
        .iter()
        .map(|item| match briefs(item) {
            Some(brief) => json!({
                "id": item.item_id,
                "title": item.title,
                "brief": brief,
                // The talker is briefed with the whole brief (the engine's
                // rule when `summary` is absent).
                "summary": Value::Null,
                "brief_source": "manager",
            }),
            None => {
                let words = item.own_words();
                json!({
                    "id": item.item_id,
                    "title": item.title,
                    "brief": format!(
                        "# Call brief: {}\n\n## In plain words\n\n{NOT_BRIEFED}\n\n## Situation\n\n{words}\n",
                        item.title
                    ),
                    "summary": format!("{NOT_BRIEFED} {words}"),
                    "situation": words,
                    "brief_source": "item_summary",
                })
            }
        })
        .collect();
    json!({
        "type": "prepare",
        "kind": "inbox",
        "title": "Inbox by voice",
        "items": entries,
        // The inbox's order, not the engine's default shuffle (which is the
        // prototype's experiment).
        "order": (0..items.len()).collect::<Vec<_>>(),
        // No audio is kept for a product call until the operator decides
        // (call-surfaces question 3, § 4).
        "record": { "keep_audio": false },
    })
}

/// The event's prompt: the Manager's role prompt, then `template` with the
/// event and the item filled in.
pub fn render_prompt(
    role_prompt: &str,
    template: &str,
    event: &BriefNeeded,
    item: &ModeItem,
) -> String {
    let position = event.position.to_string();
    let of = event.of.to_string();
    let body = fill_placeholders(
        template,
        &[
            ("ITEM_ID", &event.item_id),
            ("POSITION", &position),
            ("OF", &of),
            ("CALL_ID", &event.call_id),
            ("ITEM_REVISION", &event.item_revision),
            ("ITEM_TITLE", &item.title),
            ("ITEM_KIND", &item.kind),
            ("SESSION_ID", item.session_id.as_deref().unwrap_or("none")),
            ("QUESTION", item.question.as_deref().unwrap_or("none")),
            ("EXPLANATION", &item.explanation),
        ],
    );
    if role_prompt.trim().is_empty() {
        body
    } else {
        format!("{role_prompt}\n\n{body}")
    }
}

/// `template` with each `{{NAME}}` of `values` replaced by its value, in one
/// pass: a value is never scanned again. So a session's own text that
/// contains a placeholder (a question reading "{{DECISION}}") stays as
/// written, instead of being expanded by a later replacement. A `{{…}}` not
/// in `values` is kept as it is.
fn fill_placeholders(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let known = after.find("}}").and_then(|end| {
            let name = &after[..end];
            values.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value, end))
        });
        match known {
            Some((value, end)) => {
                out.push_str(value);
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Hands `event` to the Manager and stores the brief it writes. An empty or
/// oversized answer, or a Manager that cannot answer, stores nothing: the
/// item opens from its own summary.
pub async fn write_brief(
    modes: &InboxModes,
    llm: &dyn ManagerLlm,
    prompt: &str,
    tenant: &str,
    event: &BriefNeeded,
) -> Result<InboxBrief, String> {
    let answer = llm
        .respond(ManagerSituation::InboxItemBrief, prompt)
        .await
        .map_err(|error| format!("the Manager could not brief `{}`: {error}", event.item_id))?;
    let brief = answer.trim();
    if brief.is_empty() {
        return Err(format!(
            "the Manager wrote no brief for `{}`",
            event.item_id
        ));
    }
    if brief.len() > MAX_BRIEF {
        return Err(format!(
            "the Manager's brief for `{}` is longer than {MAX_BRIEF} bytes",
            event.item_id
        ));
    }
    // Kept as the Manager wrote it (its trailing newline included).
    let brief = InboxBrief {
        item_id: event.item_id.clone(),
        brief: answer,
        item_revision: event.item_revision.clone(),
        written_at: Utc::now(),
    };
    modes.store(tenant, brief.clone());
    Ok(brief)
}

/// Raises `inbox_item_brief_needed` for item `index` of the tenant's call
/// `call_id`, unless it is not needed ([`InboxModes::ask`]). The Manager
/// handles it in the background; with no Manager for the tenant nothing is
/// written and the item stays on its summary.
fn raise(state: &AppState, tenant: &str, call_id: &str, index: usize) {
    let modes = Arc::clone(&state.voice_rings.inbox_modes);
    let Some((event, item)) = modes.ask(tenant, call_id, index) else {
        return;
    };
    tracing::info!(event = BRIEF_EVENT, item = %event.item_id, position = event.position, of = event.of, "raised");
    let state = state.clone();
    let tenant = tenant.to_string();
    tokio::spawn(async move {
        crate::manager_fresh_spawn::ensure_installed(&state, &tenant).await;
        let Some(setup) = crate::manager_fresh_spawn::slot_for(&state, &tenant).get() else {
            tracing::info!(item = %event.item_id, "no Manager runs for this tenant: the item opens from its summary");
            return;
        };
        let template = match ah_lib_loader::AhLib::embedded().manager_template(BRIEF_TEMPLATE) {
            Ok(template) => template,
            Err(error) => {
                tracing::warn!(%error, "the inbox item brief prompt is missing; no brief");
                return;
            }
        };
        let role_prompt = state
            .config
            .manager_spawn
            .as_ref()
            .map(|spawn| spawn.seed.role_prompt.clone())
            .unwrap_or_default();
        let prompt = render_prompt(&role_prompt, &template, &event, &item);
        match write_brief(&modes, setup.llm.as_ref(), &prompt, &tenant, &event).await {
            Ok(_) => tracing::info!(item = %event.item_id, "the Manager briefed an inbox item"),
            Err(error) => tracing::warn!(%error, "no brief for an inbox item"),
        }
    });
}

/// Turns the tenant's inbox voice mode on, on `surface`, over `waiting`
/// (the caller's inbox, in its order). Returns the call.
pub fn start(
    state: &AppState,
    tenant: &str,
    surface: crate::voice_rings::Surface,
    waiting: &[InboxItem],
) -> Result<Arc<EngineCall>, StartRefused> {
    let modes = Arc::clone(&state.voice_rings.inbox_modes);
    if let Some(call) = modes.active_call(tenant) {
        return Err(StartRefused::AlreadyOn {
            call_id: call.call_id.clone(),
        });
    }
    if waiting.is_empty() {
        return Err(StartRefused::NothingWaits);
    }
    if !state.voice_rings.engine.configured() {
        return Err(StartRefused::NoEngine);
    }
    let items: Vec<ModeItem> = waiting.iter().map(ModeItem::from_inbox).collect();
    let prepare = prepare_frame(&items, &|item| {
        modes.current_brief(tenant, item).map(|b| b.brief)
    });
    let call_id = uuid::Uuid::new_v4().to_string();
    let answered = crate::voice_rings::AnsweredCall {
        tenant: tenant.to_string(),
        // The call never rang: its own id stands for the ring's.
        ring_id: call_id.clone(),
        call_id: call_id.clone(),
        surface,
        title: "Inbox by voice".to_string(),
        origin: None,
    };
    let call = {
        // Under the lock, so two starts cannot both open a call.
        let mut active = modes.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mode) = active.get(tenant).filter(|m| !m.call.is_done()) {
            return Err(StartRefused::AlreadyOn {
                call_id: mode.call.call_id.clone(),
            });
        }
        let call = state
            .voice_rings
            .engine
            .start_inbox(answered, prepare)
            .ok_or(StartRefused::NoEngine)?;
        modes.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(
            call.call_id.clone(),
            ModeCall {
                tenant: tenant.to_string(),
                items: items.clone(),
                over: false,
                relayed: HashSet::new(),
            },
        );
        active.insert(
            tenant.to_string(),
            Active {
                call: Arc::clone(&call),
                items,
                asked: HashSet::new(),
            },
        );
        call
    };
    // Item 1 is current, and item 2 is the next: both are briefed now.
    raise(state, tenant, &call_id, 0);
    raise(state, tenant, &call_id, 1);
    follow(state, tenant, &call);
    Ok(call)
}

/// Follows the call's events: when item k becomes current, item k+1 is
/// briefed. Ends with the call.
fn follow(state: &AppState, tenant: &str, call: &Arc<EngineCall>) {
    let (replay, mut live) = call.subscribe();
    let state = state.clone();
    let tenant = tenant.to_string();
    let call_id = call.call_id.clone();
    let call = Arc::clone(call);
    tokio::spawn(async move {
        let on_frame = |frame: &crate::voice_engine::CallFrame| -> bool {
            if frame.event == "item" {
                // `n` is 1-based: item n is current, so item n+1 (index n)
                // is the next.
                if let Some(n) = frame.data.get("n").and_then(Value::as_u64) {
                    if let Ok(next) = usize::try_from(n) {
                        raise(&state, &tenant, &call_id, next);
                    }
                }
            }
            if frame.event == "done" {
                // The call has ended: its decided verdicts go to the Manager now.
                for event in state.voice_rings.inbox_modes.end(&call) {
                    raise_relay(&state, &tenant, event);
                }
                return true;
            }
            false
        };
        for frame in &replay {
            if on_frame(frame) {
                return;
            }
        }
        loop {
            match live.recv().await {
                Ok(frame) => {
                    if on_frame(&frame) {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "the inbox voice mode missed call events");
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// A verdict of `call` was just confirmed. Returns whether `call` is an
/// inbox voice mode call, whose verdicts only this module relays: nothing
/// while the mode is on (they go when the call ends), and at once once it
/// has ended (`specs/Voice-Channel.md` § The Inbox Voice Mode).
pub fn verdict_confirmed(
    state: &AppState,
    call: &EngineCall,
    verdict: &crate::voice_engine::CallVerdict,
) -> bool {
    let modes = &state.voice_rings.inbox_modes;
    let event = {
        let mut calls = modes.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = calls.get_mut(&call.call_id) else {
            return false;
        };
        if !entry.over {
            // Nothing is relayed while the mode is on: it goes at the end.
            return true;
        }
        confirmed_decision(verdict)
            .and_then(|(n, decision)| InboxModes::take(entry, &call.call_id, n, decision))
            .map(|e| (entry.tenant.clone(), e))
    };
    if let Some((tenant, event)) = event {
        raise_relay(state, &tenant, event);
    }
    true
}

/// The relay event's prompt: the Manager's role prompt, then `template` with
/// the event filled in.
pub fn render_relay_prompt(role_prompt: &str, template: &str, event: &VerdictToRelay) -> String {
    let n = event.n.to_string();
    let body = fill_placeholders(
        template,
        &[
            ("CALL_ID", &event.call_id),
            ("N", &n),
            ("ITEM_ID", &event.item_id),
            ("SESSION_ID", event.session_id.as_deref().unwrap_or("none")),
            ("QUESTION", event.question.as_deref().unwrap_or("none")),
            ("DECISION", &event.decision),
        ],
    );
    if role_prompt.trim().is_empty() {
        body
    } else {
        format!("{role_prompt}\n\n{body}")
    }
}

/// Why a confirmed decision did not reach the Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayFailure {
    /// No Manager runs for the tenant.
    NoManager,
    /// The relay prompt could not be loaded.
    NoPrompt(String),
    /// The Manager was asked and failed.
    Manager(String),
}

impl std::fmt::Display for RelayFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoManager => write!(f, "no Manager runs for this tenant"),
            Self::NoPrompt(error) => write!(f, "the relay prompt is missing: {error}"),
            Self::Manager(error) => write!(f, "the Manager could not take it: {error}"),
        }
    }
}

/// Hands `event` to the Manager `llm` with the relay prompt (`template`,
/// after `role_prompt`).
pub async fn deliver_relay(
    llm: &dyn ManagerLlm,
    role_prompt: &str,
    template: &str,
    event: &VerdictToRelay,
) -> Result<(), RelayFailure> {
    let prompt = render_relay_prompt(role_prompt, template, event);
    llm.respond(ManagerSituation::InboxVerdictRelay, &prompt)
        .await
        .map(|_| ())
        .map_err(|error| RelayFailure::Manager(error.to_string()))
}

/// A confirmed decision did not reach the Manager: it is logged, and a
/// Manager Journal entry under `journal_root` (when one is known) records it,
/// so it is not dropped silently. It stays in the call's record. Delivery is
/// in memory and at most once, so nothing retries it. Returns the entry's
/// path, when one was written.
pub fn record_unrelayed(
    journal_root: Option<&Path>,
    event: &VerdictToRelay,
    failure: &RelayFailure,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<PathBuf> {
    tracing::warn!(
        event = RELAY_EVENT,
        call = %event.call_id,
        item = %event.item_id,
        n = event.n,
        %failure,
        "an inbox decision was not relayed; it stays in the call's record"
    );
    let root = journal_root?;
    let one_line = |text: &str| text.replace(['\n', '\r'], " ");
    let entry = journal::Entry {
        title: format!("Inbox decision not relayed: {}", one_line(&event.item_id)),
        scope: "fleet".to_string(),
        campaign: None,
        repos: Vec::new(),
        // Refs may hold no comma (the journal schema).
        refs: [
            format!("inbox-item:{}", event.item_id),
            format!("voice-call:{}", event.call_id),
        ]
        .into_iter()
        .map(|r| r.replace(',', "_"))
        .collect(),
        body: vec![
            format!(
                "The decision confirmed in inbox call {} for item {} (n {}) did not reach the Manager: {}.",
                event.call_id,
                event.item_id,
                event.n,
                one_line(&failure.to_string())
            ),
            format!("Decision: {}", one_line(&event.decision)),
            format!(
                "It stays in the call's record (GET /api/v1/voice/calls/{}/verdicts); session {} still waits for it.",
                event.call_id,
                event.session_id.as_deref().unwrap_or("none")
            ),
        ],
    };
    let slug = format!("inbox-decision-not-relayed-{}-{}", event.call_id, event.n);
    match journal::append_entry(root, &entry, &slug, now) {
        Ok(path) => Some(path),
        Err(error) => {
            tracing::warn!(%error, item = %event.item_id, "the unrelayed inbox decision could not be journaled");
            None
        }
    }
}

/// Raises `inbox_verdict_confirmed`: the Manager relays the decision to the
/// item's session through its owning manager and journals it, in an event
/// fork. A decision that cannot reach the Manager is logged and journaled
/// ([`record_unrelayed`]) and stays in the call's record.
fn raise_relay(state: &AppState, tenant: &str, event: VerdictToRelay) {
    tracing::info!(event = RELAY_EVENT, call = %event.call_id, item = %event.item_id, n = event.n, "raised");
    let state = state.clone();
    let tenant = tenant.to_string();
    tokio::spawn(async move {
        let spawn = state.config.manager_spawn.as_ref();
        let journal_root = spawn.map(|spawn| spawn.seed.root.clone());
        let outcome = async {
            crate::manager_fresh_spawn::ensure_installed(&state, &tenant).await;
            let setup = crate::manager_fresh_spawn::slot_for(&state, &tenant)
                .get()
                .ok_or(RelayFailure::NoManager)?;
            let template = ah_lib_loader::AhLib::embedded()
                .manager_template(RELAY_TEMPLATE)
                .map_err(|error| RelayFailure::NoPrompt(error.to_string()))?;
            let role_prompt =
                spawn.map(|spawn| spawn.seed.role_prompt.as_str()).unwrap_or_default();
            deliver_relay(setup.llm.as_ref(), role_prompt, &template, &event).await
        }
        .await;
        match outcome {
            Ok(()) => {
                tracing::info!(item = %event.item_id, "the Manager took an inbox decision to relay")
            }
            Err(failure) => {
                record_unrelayed(
                    journal_root.as_deref(),
                    &event,
                    &failure,
                    chrono::Utc::now(),
                );
            }
        }
    });
}

/// Turns the tenant's inbox voice mode off: its call is hung up at once.
/// `None` when the mode is not on.
pub async fn stop(state: &AppState, tenant: &str) -> Option<String> {
    let call = state.voice_rings.inbox_modes.active_call(tenant)?;
    call.hang_up("user_requested").await;
    Some(call.call_id.clone())
}

/// FNV-1a, 64-bit: a stable digest of an item's question for its revision
/// (<http://www.isthe.com/chongo/tech/comp/fnv/>), not a security hash.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, question: Option<&str>) -> ModeItem {
        ModeItem {
            item_id: id.into(),
            title: format!("Title of {id}"),
            kind: "ended_turn".into(),
            session_id: Some("s1".into()),
            question: question.map(str::to_owned),
            explanation: "waiting 3 min".into(),
            revision: "r1".into(),
        }
    }

    #[test]
    fn an_unbriefed_item_opens_from_its_own_words_and_says_so() {
        let items = [item("a", Some("Ship it?")), item("b", None)];
        let frame = prepare_frame(&items, &|i| (i.item_id == "b").then(|| "# B\n".to_string()));
        assert_eq!(frame["kind"], "inbox");
        assert_eq!(frame["order"], json!([0, 1]));
        let a = &frame["items"][0];
        assert_eq!(a["brief_source"], "item_summary");
        assert_eq!(a["summary"], format!("{NOT_BRIEFED} Ship it?"));
        assert!(a["brief"].as_str().unwrap().contains("Ship it?"));
        let b = &frame["items"][1];
        assert_eq!(b["brief_source"], "manager");
        assert_eq!(b["brief"], "# B\n");
        assert!(b["summary"].is_null());
    }

    #[test]
    fn the_prompt_names_the_item_and_its_place() {
        let event = BriefNeeded {
            item_id: "s1@5".into(),
            call_id: "c1".into(),
            position: 2,
            of: 3,
            template: "call-brief",
            item_revision: "r1".into(),
        };
        let prompt = render_prompt(
            "ROLE",
            "{{ITEM_ID}}: Item {{POSITION}} of {{OF}} ({{CALL_ID}}) {{ITEM_REVISION}} {{QUESTION}}",
            &event,
            &item("s1@5", Some("Ship it?")),
        );
        assert_eq!(prompt, "ROLE\n\ns1@5: Item 2 of 3 (c1) r1 Ship it?");
    }

    #[test]
    fn the_relay_prompt_carries_the_item_its_session_and_the_decision() {
        let event = VerdictToRelay {
            call_id: "c1".into(),
            n: 2,
            item_id: "s1@5".into(),
            session_id: Some("s1".into()),
            question: Some("Ship it?".into()),
            decision: "Ship it on Monday.".into(),
        };
        let prompt = render_relay_prompt(
            "",
            "{{CALL_ID}} {{N}} {{ITEM_ID}} {{SESSION_ID}} {{QUESTION}} | {{DECISION}}",
            &event,
        );
        assert_eq!(prompt, "c1 2 s1@5 s1 Ship it? | Ship it on Monday.");
    }

    #[test]
    fn a_changed_question_is_another_revision() {
        assert_ne!(fnv1a("Ship it?"), fnv1a("Ship it now?"));
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
    }

    fn relay_event(question: Option<&str>) -> VerdictToRelay {
        VerdictToRelay {
            call_id: "c1".into(),
            n: 1,
            item_id: "s1@5".into(),
            session_id: Some("s1".into()),
            question: question.map(str::to_owned),
            decision: "Ship it on Monday.".into(),
        }
    }

    /// An inbox call over items `a` and `b`, kept as the hub keeps one.
    fn modes_with_call(call_id: &str) -> InboxModes {
        let modes = InboxModes::default();
        modes.calls.lock().unwrap().insert(
            call_id.into(),
            ModeCall {
                tenant: "t1".into(),
                items: vec![item("a", Some("A?")), item("b", Some("B?"))],
                over: false,
                relayed: HashSet::new(),
            },
        );
        modes
    }

    fn items_of(events: &[VerdictToRelay]) -> Vec<&str> {
        events.iter().map(|e| e.item_id.as_str()).collect()
    }

    #[test]
    fn a_question_that_names_a_placeholder_is_not_expanded() {
        let event = relay_event(Some("Should I write {{DECISION}} into {{N}}?"));
        let prompt = render_relay_prompt("", "Q: {{QUESTION}} | D: {{DECISION}}", &event);
        assert_eq!(
            prompt,
            "Q: Should I write {{DECISION}} into {{N}}? | D: Ship it on Monday."
        );
    }

    #[test]
    fn an_unknown_or_unclosed_placeholder_is_kept_as_written() {
        let filled = fill_placeholders("{{NOPE}} {{N}} {{N", &[("N", "2")]);
        assert_eq!(filled, "{{NOPE}} 2 {{N");
    }

    #[test]
    fn a_replayed_end_relays_each_decision_once() {
        let modes = modes_with_call("c1");
        let first = modes.end_with("c1", [(1, "Yes")]);
        assert_eq!(items_of(&first), ["a"]);
        assert_eq!(first[0].decision, "Yes");
        // A second `done` for the same call relays nothing already relayed,
        // and only what was confirmed since.
        assert!(modes.end_with("c1", [(1, "Yes")]).is_empty());
        assert_eq!(
            items_of(&modes.end_with("c1", [(1, "Yes"), (2, "No")])),
            ["b"]
        );
    }

    #[test]
    fn a_confirm_racing_the_end_relays_once_in_either_order() {
        // The end takes the decision first: the confirm that follows finds it
        // relayed.
        let modes = modes_with_call("c1");
        assert_eq!(items_of(&modes.end_with("c1", [(1, "Yes")])), ["a"]);
        {
            let mut calls = modes.calls.lock().unwrap();
            let entry = calls.get_mut("c1").unwrap();
            assert!(InboxModes::take(entry, "c1", 1, "Yes").is_none());
        }
        // The confirm takes it first, once the call is over: the end that
        // follows relays nothing more.
        let modes = modes_with_call("c2");
        {
            let mut calls = modes.calls.lock().unwrap();
            let entry = calls.get_mut("c2").unwrap();
            entry.over = true;
            assert!(InboxModes::take(entry, "c2", 1, "Yes").is_some());
        }
        assert!(modes.end_with("c2", [(1, "Yes")]).is_empty());
    }

    #[test]
    fn a_verdict_naming_no_item_is_not_relayed() {
        let modes = modes_with_call("c1");
        assert!(modes.end_with("c1", [(0, "x"), (3, "y")]).is_empty());
        assert!(modes.end_with("unknown", [(1, "x")]).is_empty());
    }

    #[tokio::test]
    async fn a_relay_the_manager_fails_is_logged_and_journaled() {
        let dir = tempfile::tempdir().unwrap();
        let event = relay_event(Some("Ship it?"));
        // The scripted Manager has no answer for the relay: it fails.
        let manager = ah_manager_agent::decision::ScriptedManagerLlm::new();
        let failure = deliver_relay(&manager, "", "{{DECISION}}", &event)
            .await
            .expect_err("the Manager fails");
        assert!(matches!(failure, RelayFailure::Manager(_)), "{failure:?}");
        let path = record_unrelayed(Some(dir.path()), &event, &failure, Utc::now())
            .expect("a journal entry");
        let entry = std::fs::read_to_string(&path).unwrap();
        for expected in [
            "s1@5",
            "c1",
            "Ship it on Monday.",
            "did not reach the Manager",
            "session s1",
        ] {
            assert!(entry.contains(expected), "{expected:?} in {entry}");
        }
    }

    #[test]
    fn a_relay_with_no_manager_is_journaled_and_no_root_journals_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let event = relay_event(None);
        let path = record_unrelayed(
            Some(dir.path()),
            &event,
            &RelayFailure::NoManager,
            Utc::now(),
        )
        .expect("a journal entry");
        let entry = std::fs::read_to_string(path).unwrap();
        assert!(entry.contains("no Manager runs for this tenant"), "{entry}");
        assert!(record_unrelayed(None, &event, &RelayFailure::NoManager, Utc::now()).is_none());
    }

    #[tokio::test]
    async fn a_relay_the_manager_takes_succeeds() {
        let manager = ah_manager_agent::decision::ScriptedManagerLlm::new()
            .with(ManagerSituation::InboxVerdictRelay, "Relayed.");
        deliver_relay(&manager, "", "{{DECISION}}", &relay_event(None))
            .await
            .expect("relayed");
        assert_eq!(manager.recorded_prompts()[0].1, "Ship it on Monday.");
    }
}
