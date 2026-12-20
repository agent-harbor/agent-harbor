// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A settled Manager conversation's summary, written before it is hidden
//! (`specs/Manager-Agent.md` `FM-AREQ48`): "With
//! `manager.conversation-summarize-on-expiry = true` (default off), when a
//! settled conversation is about to be hidden, an event fork writes a short
//! summary of it (what was asked, decided and left open, with pointers),
//! stored with the conversation and pointed to by a journal entry. […] With
//! the knob off, a conversation is hidden without a summary."
//!
//! A sweep runs every [`SWEEP_INTERVAL`] while the knob is on. Each settled
//! conversation within [`SUMMARY_LEAD`] of its hide time, not yet summarized
//! for this settling, is given to a Manager fork with the
//! `agents/manager/Summarize-Conversation.md` prompt; its answer is stored
//! as the conversation's `summary` and a Manager Journal entry points to it.
//! A failed attempt is recorded too, so a conversation is asked about once
//! per settling. Hiding never waits on it: hiding is computed from the
//! settle time alone (`crate::manager_conversations`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_areq_ledger::journal::{self, Entry};
use ah_manager_agent::decision::{ManagerLlm, ManagerSituation};
use ah_rest_api_contract::areq_ledger::AreqEntry;
use chrono::{DateTime, Utc};

use crate::manager_conversation_reply::render_kickoff;
use crate::manager_conversations::ConversationStore;
use crate::state::AppState;

/// The prompt template, under `agents/manager/`.
pub const SUMMARY_TEMPLATE: &str = "Summarize-Conversation";
/// How long before its hide time a settled conversation is summarized: the
/// spec's "about to be hidden".
pub const SUMMARY_LEAD: chrono::Duration = chrono::Duration::hours(1);
/// How often the sweep looks for conversations to summarize.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The most turns the prompt shows; the fork reads the rest with
/// `ah agent conversation history` when there are more.
const MAX_PROMPT_TURNS: usize = 200;

/// What one summary attempt did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Summarized {
    /// The summary is stored, and the journal entry pointing to it written
    /// (when a journal root is known).
    Stored { journal_entry: Option<PathBuf> },
    /// The Manager wrote nothing; the attempt is recorded.
    Empty,
}

/// Summarize the conversation `id` of `tenant` with `llm` and record the
/// result in `store`. `role_prompt` is the Manager's shared role prompt,
/// which its event prompts start with; `journal_root` is the workspace whose
/// Manager Journal receives the pointer entry.
#[allow(clippy::too_many_arguments)]
pub async fn summarize_one(
    store: &ConversationStore,
    llm: &dyn ManagerLlm,
    role_prompt: &str,
    template: &str,
    areqs: &[AreqEntry],
    journal_root: Option<&Path>,
    tenant: &str,
    id: &str,
    now: DateTime<Utc>,
) -> Result<Summarized, String> {
    let conversation = store
        .get(Some(tenant), id, &|_| 0, now)
        .map_err(|e| format!("conversation `{id}`: {e}"))?;
    let body = render_kickoff(template, &conversation, areqs, MAX_PROMPT_TURNS);
    let prompt = format!("{role_prompt}\n\n{body}");
    let answer = match llm.respond(ManagerSituation::ChannelMessage, &prompt).await {
        Ok(text) => text,
        Err(error) => {
            // Recorded as attempted: a Manager that cannot answer is not
            // asked again for this settling.
            let _ = store.record_summary(Some(tenant), id, None, now);
            return Err(format!("the Manager could not summarize `{id}`: {error}"));
        }
    };
    let text = answer.trim();
    if text.is_empty() {
        store.record_summary(Some(tenant), id, None, now).map_err(|e| e.to_string())?;
        return Ok(Summarized::Empty);
    }
    store
        .record_summary(Some(tenant), id, Some(text), now)
        .map_err(|e| e.to_string())?;
    let journal_entry = match journal_root {
        Some(root) => {
            let title = &conversation.summary.title;
            let entry = Entry {
                title: format!("Conversation summary: {}", title.replace('\n', " ")),
                scope: "fleet".to_string(),
                campaign: None,
                repos: Vec::new(),
                refs: vec![format!("conversation:{id}")],
                body: vec![
                    format!(
                        "{id} was settled and is about to be hidden; its summary is stored with it (FM-AREQ48)."
                    ),
                    format!(
                        "Read it in GET /api/v1/manager/conversations/{id} (summary), or its turns with `ah agent conversation history {id}`."
                    ),
                ],
            };
            Some(
                journal::append_entry(root, &entry, &format!("conversation-summary-{id}"), now)
                    .map_err(|e| {
                        format!(
                            "the summary of `{id}` is stored, but its journal entry is not: {e}"
                        )
                    })?,
            )
        }
        None => None,
    };
    Ok(Summarized::Stored { journal_entry })
}

/// Summarize every conversation that is due, on each tenant's Manager.
async fn sweep(state: &AppState) {
    let store = &state.config.manager_conversations;
    let now = Utc::now();
    let due = store.due_for_summary(SUMMARY_LEAD, now);
    if due.is_empty() {
        return;
    }
    let Some(spawn) = state.config.manager_spawn.as_ref() else {
        return;
    };
    let template = match ah_lib_loader::AhLib::embedded().manager_template(SUMMARY_TEMPLATE) {
        Ok(template) => template,
        Err(error) => {
            tracing::warn!(%error, "the conversation summary prompt is missing; no summaries");
            return;
        }
    };
    let ledger = state.config.areq_ledger.current().await.ok();
    for (tenant, id) in due {
        crate::manager_fresh_spawn::ensure_installed(state, &tenant).await;
        let Some(setup) = crate::manager_fresh_spawn::slot_for(state, &tenant).get() else {
            // No Manager runs for this tenant yet: try again next sweep.
            continue;
        };
        let areqs: Vec<AreqEntry> = ledger
            .as_ref()
            .map(|l| {
                l.items
                    .iter()
                    .filter(|e| e.conversation_id.as_deref() == Some(id.as_str()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        match summarize_one(
            store,
            setup.llm.as_ref(),
            &spawn.seed.role_prompt,
            &template,
            &areqs,
            Some(&spawn.seed.root),
            &tenant,
            &id,
            Utc::now(),
        )
        .await
        {
            Ok(outcome) => {
                tracing::info!(conversation = %id, ?outcome, "conversation summarized before hiding")
            }
            Err(error) => tracing::warn!(conversation = %id, %error, "conversation summary failed"),
        }
    }
}

/// Start the sweep, when `manager.conversation-summarize-on-expiry` is on.
pub fn start_summary_sweeper(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    if !state.config.manager_conversations.summarize_on_expiry() {
        return None;
    }
    let state = state.clone();
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            sweep(&state).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    //! The LLM is `ScriptedManagerLlm`, the decision framework's replayable
    //! double: FM17's verification allows a mock for the LLM only, and
    //! everything else here is the real store on a real directory and a
    //! real journal file.
    use super::*;
    use crate::manager_conversations::ConversationSettings;
    use ah_manager_agent::decision::ScriptedManagerLlm;
    use ah_rest_api_contract::areq_ledger::{CreateConversationRequest, TurnAuthor};

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-26T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + chrono::Duration::minutes(minutes)
    }

    fn settled_store(dir: &Path, knob: bool) -> (ConversationStore, String) {
        let store = ConversationStore::open(ConversationSettings {
            dir: Some(dir.join("conversations")),
            summarize_on_expiry: knob,
            ..ConversationSettings::default()
        });
        let id = store
            .create(
                ah_local_db::DEFAULT_TENANT_ID,
                CreateConversationRequest {
                    message: "Show the AREQ ledger in the TUI.".into(),
                    title: Some("AREQ ledger in the TUI".into()),
                    origin: None,
                    split_from: None,
                    origin_reason: None,
                    origin_event: None,
                    mandate: None,
                    asker: None,
                },
                TurnAuthor::Operator,
                at(0),
            )
            .unwrap()
            .summary
            .id;
        store
            .post_turn(
                None,
                &id,
                TurnAuthor::Manager,
                "Proposed agent-harbor:TUI-AREQ3.",
                None,
                at(1),
            )
            .unwrap();
        store.settle(None, &id, Some("done".into()), &[], at(2)).unwrap();
        (store, id)
    }

    #[tokio::test]
    async fn manager_conversation_summary_on_expiry_knob() {
        let template = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ah-lib/agents/manager/Summarize-Conversation.md"
        ))
        .unwrap();
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::ChannelMessage,
            "**Asked:** the ledger in the TUI.\n**Decided:** proposed `agent-harbor:TUI-AREQ3`.\n**Open:** nothing.",
        );
        let hide = 3 * 24 * 60;

        // Knob on: the conversation is due before it hides; the summary is
        // stored and a journal entry points to it.
        let dir = tempfile::tempdir().unwrap();
        let (store, id) = settled_store(dir.path(), true);
        assert!(store.summarize_on_expiry());
        let due = store.due_for_summary(SUMMARY_LEAD, at(hide - 30));
        assert_eq!(due.len(), 1);
        let outcome = summarize_one(
            &store,
            &llm,
            "ROLE",
            &template,
            &[],
            Some(dir.path()),
            &due[0].0,
            &id,
            at(hide - 30),
        )
        .await
        .unwrap();
        let Summarized::Stored {
            journal_entry: Some(entry),
        } = outcome
        else {
            panic!("expected a stored summary with its journal entry: {outcome:?}");
        };
        let read = store.get(None, &id, &|_| 0, at(hide - 29)).unwrap();
        assert!(read.summary.summary.as_deref().unwrap().contains("TUI-AREQ3"));
        let journal = std::fs::read_to_string(&entry).unwrap();
        assert!(
            journal.contains(&format!(":REFS: conversation:{id}")),
            "{journal}"
        );
        assert!(entry.starts_with(dir.path().join(".ah/manager-journal")));
        // The prompt carried the conversation and its turns.
        let (_, prompt) = llm.recorded_prompts().pop().unwrap();
        assert!(prompt.starts_with("ROLE\n\n"));
        assert!(prompt.contains(&id) && prompt.contains("Proposed agent-harbor:TUI-AREQ3."));
        // Once per settling.
        assert!(store.due_for_summary(SUMMARY_LEAD, at(hide)).is_empty());

        // Knob off: no sweep runs, so nothing is written.
        let off = tempfile::tempdir().unwrap();
        let (quiet, quiet_id) = settled_store(off.path(), false);
        assert!(!quiet.summarize_on_expiry());
        assert!(
            quiet
                .get(None, &quiet_id, &|_| 0, at(hide + 1))
                .unwrap()
                .summary
                .summary
                .is_none()
        );
        assert!(!off.path().join(".ah/manager-journal").exists());
    }
}
