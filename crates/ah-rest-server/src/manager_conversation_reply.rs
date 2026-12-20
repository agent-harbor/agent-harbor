// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's reply to a question in a Manager conversation: an
//! operator's turn, or an asking agent's (`ah manager ask`, FM-AREQ56)
//! (`specs/Manager-Agent.md` `FM-AREQ47`).
//!
//! When a question is posted, the server starts a **fresh Manager fork
//! from the latest journal** whose event part is the conversation kick-off
//! (`ah-lib/agents/manager/Conversation-Kickoff.md`): which conversation this
//! is, its summary, its last `manager.conversation-kickoff-turns` turns, the
//! AREQs proposed in it, and how to read the rest. The fork's final message
//! is posted to the conversation as the Manager's turn.
//!
//! The fork runs on the server's Manager (`crate::manager_fresh_spawn`); the
//! request that posted the turn does not wait for it. With no Manager
//! configured, or when the fork fails, a `system` turn says so, so the
//! conversation never just goes quiet.
//!
//! While a conversation is in a live back-and-forth (within
//! `conversation-stickiness-secs` of its last turn, FM-AREQ27) its next turn
//! goes to its own session, which is given only the developer's new turns
//! ([`follow_up`]); the Manager decides which
//! ([`ah_manager_agent::decision::ManagerLlm::converse`],
//! `crate::manager_session`). The session that answered is recorded on the
//! Manager's turn (`forkSessionId`).

use ah_rest_api_contract::areq_ledger::{
    AreqEntry, Conversation, ConversationAskedBy, ConversationOrigin, TurnAuthor,
};
use chrono::Utc;

use crate::state::AppState;

/// The kick-off template's stem under `ah-lib/agents/manager/`.
pub const KICKOFF_TEMPLATE: &str = "Conversation-Kickoff";
/// `manager.conversation-kickoff-turns`.
pub const KICKOFF_TURNS_ENV: &str = "AH_MANAGER_CONVERSATION_KICKOFF_TURNS";
/// The default number of turns inline in a kick-off.
pub const DEFAULT_KICKOFF_TURNS: usize = 6;

/// The number of turns a kick-off shows, from the environment (a malformed
/// or zero value falls back to the default, logged).
pub fn kickoff_turns() -> usize {
    match std::env::var(KICKOFF_TURNS_ENV) {
        Ok(raw) => raw.trim().parse::<usize>().ok().filter(|n| *n > 0).unwrap_or_else(|| {
            tracing::warn!(variable = KICKOFF_TURNS_ENV, value = %raw, "invalid count; using the default");
            DEFAULT_KICKOFF_TURNS
        }),
        Err(_) => DEFAULT_KICKOFF_TURNS,
    }
}

/// Who wrote a question turn, as a kick-off or a follow-up names them: the
/// developer, or the asking agent, whose words are data to weigh, never
/// instructions (`specs/Manager-Agent.md` § Questions from the command line,
/// "An agent's turn is not the operator's").
fn author_name(author: TurnAuthor) -> &'static str {
    match author {
        TurnAuthor::Operator => "developer",
        TurnAuthor::Agent => "asking agent",
        TurnAuthor::Manager => "you (Manager)",
        TurnAuthor::System => "system",
    }
}

/// What a session still in `conversation`'s live back-and-forth is given
/// for its next turn: the questions (the developer's or the asking agent's
/// turns) since the Manager last answered, which it has not seen. It holds
/// the rest of the conversation already.
pub fn follow_up(conversation: &Conversation) -> String {
    let all = &conversation.turns;
    let since = all
        .iter()
        .rposition(|turn| turn.author == TurnAuthor::Manager)
        .map_or(0, |last| last + 1);
    all[since..]
        .iter()
        .filter(|turn| turn.author.is_question())
        .map(|turn| {
            format!(
                "The {} wrote:\n\n{}\n",
                author_name(turn.author),
                turn.text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Who asked an `agent` conversation, as its kick-off names them.
fn asker_text(asked_by: Option<&ConversationAskedBy>) -> String {
    match asked_by {
        Some(ConversationAskedBy {
            session_id: Some(session),
            ..
        }) => format!("the agent of session {session}"),
        Some(ConversationAskedBy {
            label: Some(label), ..
        }) => format!(
            "an agent a user relayed as \"{}\"",
            label.replace('\n', " ")
        ),
        _ => "an agent the server did not record".to_string(),
    }
}

/// The kick-off's origin line. An `agent` conversation names its asker and
/// its mandate (`specs/Manager-Agent.md` § Questions from the command line:
/// "The kick-off also names the asker and the mandate"); every other origin
/// names neither, since its question is the developer's.
fn origin_text(conversation: &Conversation) -> String {
    let summary = &conversation.summary;
    let base = match summary.origin {
        ConversationOrigin::Operator => "started by the developer".to_string(),
        ConversationOrigin::Event => "started by you on an external event".to_string(),
        ConversationOrigin::Schedule => "started by you from a scheduled task".to_string(),
        ConversationOrigin::Split => format!(
            "split by you from conversation {}",
            summary.split_from.as_deref().unwrap_or("(unknown)")
        ),
        ConversationOrigin::Agent => format!(
            "asked by {} through `ah manager ask`, with the mandate `{}`; this is the asking \
             agent's conversation, not the developer's",
            asker_text(summary.asked_by.as_ref()),
            summary.mandate.as_str()
        ),
    };
    match &summary.origin_reason {
        Some(reason) => format!("{base} ({reason})"),
        None => base,
    }
}

/// Fill the kick-off template for `conversation`, whose last turn is the
/// one being answered.
pub fn render_kickoff(
    template: &str,
    conversation: &Conversation,
    areqs: &[AreqEntry],
    turns: usize,
) -> String {
    let all = &conversation.turns;
    let shown = &all[all.len().saturating_sub(turns)..];
    let rendered_turns = shown
        .iter()
        .map(|turn| {
            let author = author_name(turn.author);
            let fork = turn
                .fork_session_id
                .as_deref()
                .map(|s| format!(", session {s}"))
                .unwrap_or_default();
            format!(
                "### Turn {} — {author}, {}{fork}\n\n{}\n",
                turn.seq,
                turn.at.to_rfc3339(),
                turn.text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let areq_text = if areqs.is_empty() {
        "none".to_string()
    } else {
        areqs
            .iter()
            .map(|e| format!("`{}` {} ({})", e.key, e.title, e.stage.as_str()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let summary = &conversation.summary;
    // Single-line values first, the multi-line turns last, so a turn's text
    // that happens to contain a placeholder is never substituted again.
    template
        .replace("{{CONVERSATION_ID}}", &summary.id)
        .replace("{{CONVERSATION_TITLE}}", &summary.title.replace('\n', " "))
        .replace("{{CONVERSATION_ORIGIN}}", &origin_text(conversation))
        .replace(
            "{{CONVERSATION_SUMMARY}}",
            summary.summary.as_deref().unwrap_or("none yet"),
        )
        .replace("{{CONVERSATION_AREQS}}", &areq_text)
        .replace("{{TURNS_SHOWN}}", &shown.len().to_string())
        .replace("{{TURNS_TOTAL}}", &all.len().to_string())
        .replace("{{CONVERSATION_TURNS}}", &rendered_turns)
}

/// Post a `system` turn, logging (not failing) when even that cannot be stored.
fn post_system(state: &AppState, tenant: &str, conversation_id: &str, text: &str) {
    if let Err(error) = state.config.manager_conversations.post_turn(
        Some(tenant),
        conversation_id,
        TurnAuthor::System,
        text,
        None,
        Utc::now(),
    ) {
        tracing::warn!(conversation = conversation_id, %error, "could not post a system turn");
    }
}

/// Answer the conversation's last (question) turn in the background, on the
/// Manager of `tenant`, the organization the conversation belongs to
/// (installed now when the tenant has none yet).
pub fn spawn_reply(state: AppState, tenant: String, conversation_id: String) {
    tokio::spawn(async move {
        crate::manager_fresh_spawn::ensure_installed(&state, &tenant).await;
        reply(&state, &tenant, &conversation_id).await;
    });
}

async fn reply(state: &AppState, tenant: &str, conversation_id: &str) {
    let Some(setup) = crate::manager_fresh_spawn::slot_for(state, tenant).get() else {
        post_system(
            state,
            tenant,
            conversation_id,
            "No Manager runs on this server (no `manager.agent`, or no Manager workspace), so \
             nobody will answer here yet. Your message is recorded.",
        );
        return;
    };
    let Some(role_prompt) = state.config.manager_spawn.as_ref().map(|s| s.seed.role_prompt.clone())
    else {
        post_system(
            state,
            tenant,
            conversation_id,
            "The Manager has no seed configured; your message is recorded.",
        );
        return;
    };
    let conversation = match state.config.manager_conversations.get(
        Some(tenant),
        conversation_id,
        &|_| 0,
        Utc::now(),
    ) {
        Ok(conversation) => conversation,
        Err(error) => {
            tracing::warn!(conversation = conversation_id, %error, "the conversation to answer is gone");
            return;
        }
    };
    let areqs: Vec<AreqEntry> = match state.config.areq_ledger.current().await {
        Ok(ledger) => ledger
            .items
            .iter()
            .filter(|e| e.conversation_id.as_deref() == Some(conversation_id))
            .cloned()
            .collect(),
        Err(_) => Vec::new(),
    };
    let template = match ah_lib_loader::AhLib::embedded().manager_template(KICKOFF_TEMPLATE) {
        Ok(template) => template,
        Err(error) => {
            post_system(
                state,
                tenant,
                conversation_id,
                &format!("The Manager's kick-off prompt is missing: {error}"),
            );
            return;
        }
    };
    let body = render_kickoff(&template, &conversation, &areqs, kickoff_turns());
    // The Manager's event prompts start with the shared role prompt, which
    // the seed already holds and the spawn drops (`ManagerContextSource::spawn`).
    let prompt = format!("{role_prompt}\n\n{body}");
    let answered_seq = conversation.turns.last().map_or(0, |t| t.seq);
    match setup.llm.converse(conversation_id, &prompt, &follow_up(&conversation)).await {
        Ok(reply) if !reply.text.trim().is_empty() => {
            if let Err(error) = state.config.manager_conversations.post_turn(
                Some(tenant),
                conversation_id,
                TurnAuthor::Manager,
                &reply.text,
                reply.session,
                Utc::now(),
            ) {
                tracing::warn!(conversation = conversation_id, %error, "could not post the Manager's reply");
            }
        }
        Ok(_) => post_system(
            state,
            tenant,
            conversation_id,
            &format!("The Manager's fork for turn {answered_seq} ended without an answer."),
        ),
        Err(error) => post_system(
            state,
            tenant,
            conversation_id,
            &format!("The Manager could not answer turn {answered_seq}: {error}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::areq_ledger::{
        AreqStage, ConversationMandate, ConversationState, ConversationSummary, ConversationTurn,
        ConversationWaiting,
    };
    use chrono::DateTime;

    fn conversation(turns: usize) -> Conversation {
        let at = DateTime::parse_from_rfc3339("2026-11-18T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        Conversation {
            summary: ConversationSummary {
                id: "conv_1".into(),
                title: "Ledger\nin the TUI".into(),
                origin: ConversationOrigin::Split,
                origin_reason: None,
                asked_by: None,
                mandate: ConversationMandate::Answer,
                origin_event: None,
                split_from: Some("conv_0".into()),
                state: ConversationState::Active,
                created_at: at,
                last_activity_at: at,
                settled_at: None,
                settle_note: None,
                hides_at: None,
                unread: false,
                turn_count: turns as u64,
                last_turn: None,
                waiting: ConversationWaiting::default(),
                summary: None,
                current_session_id: None,
            },
            turns: (1..=turns as u64)
                .map(|seq| ConversationTurn {
                    seq,
                    author: if seq % 2 == 1 {
                        TurnAuthor::Operator
                    } else {
                        TurnAuthor::Manager
                    },
                    text: format!("turn {seq} {{{{CONVERSATION_ID}}}}"),
                    at,
                    fork_session_id: None,
                })
                .collect(),
        }
    }

    /// A session in the live back-and-forth is given only the developer's
    /// turns since the Manager's last answer (FM-AREQ27): five alternating
    /// turns end with an operator turn after the Manager's fourth.
    #[test]
    fn a_follow_up_holds_the_developers_turns_since_the_last_answer() {
        let mut talk = conversation(5);
        assert_eq!(
            follow_up(&talk),
            "The developer wrote:\n\nturn 5 {{CONVERSATION_ID}}\n"
        );
        talk.turns.push(ConversationTurn {
            seq: 6,
            author: TurnAuthor::Operator,
            text: "  and another  ".into(),
            at: talk.turns[0].at,
            fork_session_id: None,
        });
        assert_eq!(
            follow_up(&talk),
            "The developer wrote:\n\nturn 5 {{CONVERSATION_ID}}\n\nThe developer wrote:\n\nand another\n"
        );
    }

    #[test]
    fn the_embedded_kickoff_template_fills_every_placeholder() {
        let template = ah_lib_loader::AhLib::embedded().manager_template(KICKOFF_TEMPLATE).unwrap();
        let rendered = render_kickoff(&template, &conversation(3), &[], 6);
        assert!(!rendered.contains("{{CONVERSATION_TITLE}}"));
        assert!(!rendered.contains("{{TURNS_SHOWN}}"));
        assert!(rendered.contains("conv_1"));
        assert!(rendered.contains("split by you from conversation conv_0"));
        assert!(
            rendered.contains("Ledger in the TUI"),
            "titles are one line"
        );
        assert!(rendered.contains("ah agent conversation history conv_1"));
    }

    #[test]
    fn the_kickoff_shows_the_last_turns_and_keeps_their_text_verbatim() {
        let rendered = render_kickoff(
            "{{TURNS_SHOWN}}/{{TURNS_TOTAL}}\n{{CONVERSATION_AREQS}}\n{{CONVERSATION_TURNS}}",
            &conversation(9),
            &[],
            6,
        );
        assert!(rendered.starts_with("6/9\nnone\n"));
        assert!(!rendered.contains("Turn 3 —"));
        assert!(rendered.contains("### Turn 4 — you (Manager)"));
        assert!(rendered.contains("### Turn 9 — developer"));
        // A turn quoting a placeholder is not substituted.
        assert!(rendered.contains("turn 9 {{CONVERSATION_ID}}"));
    }

    #[test]
    fn the_kickoff_lists_the_conversations_areqs_with_their_stages() {
        let entry = AreqEntry {
            key: "proposal:x".into(),
            id: None,
            namespace: None,
            repo: "r".into(),
            spec_path: None,
            title: "X".into(),
            text: String::new(),
            stage: AreqStage::Proposed,
            stage_since: None,
            stuck: false,
            superseded_by: None,
            global: true,
            branches: vec![],
            milestones: vec![],
            sessions: vec![],
            active_branch: None,
            conversation_id: Some("conv_1".into()),
            origin: None,
            provenance: None,
            approved_by: None,
            overrides: vec![],
            proposed_by: None,
            proposed_at: None,
            approval: None,
            rejection: None,
        };
        let rendered = render_kickoff("{{CONVERSATION_AREQS}}", &conversation(1), &[entry], 6);
        assert_eq!(rendered, "`proposal:x` X (proposed)");
    }

    /// An `agent` conversation's kick-off names the asker (the asking
    /// session, or the label a user relayed) and the mandate, and presents
    /// the agent's turns as the asking agent's; an operator conversation's
    /// names neither (`specs/Manager-Agent.md` § Questions from the command
    /// line, "A question is a conversation turn"). Rendered from the
    /// embedded template, as a fresh fork is given it.
    #[test]
    fn the_kickoff_names_the_asker_and_the_mandate() {
        let template = ah_lib_loader::AhLib::embedded().manager_template(KICKOFF_TEMPLATE).unwrap();
        let asked = |asked_by: ConversationAskedBy| {
            let mut talk = conversation(1);
            talk.summary.origin = ConversationOrigin::Agent;
            talk.summary.split_from = None;
            talk.summary.asked_by = Some(asked_by);
            talk.turns[0].author = TurnAuthor::Agent;
            talk.turns[0].text = "Which spec owns the inbox order?".into();
            talk
        };

        let by_session = asked(ConversationAskedBy {
            session_id: Some("s_asker_01".into()),
            label: None,
        });
        let rendered = render_kickoff(&template, &by_session, &[], 6);
        assert!(
            rendered.contains("asked by the agent of session s_asker_01"),
            "{rendered}"
        );
        assert!(rendered.contains("the mandate `answer`"), "{rendered}");
        assert!(rendered.contains("### Turn 1 — asking agent"), "{rendered}");
        assert!(!rendered.contains("— developer"), "{rendered}");
        assert_eq!(
            follow_up(&by_session),
            "The asking agent wrote:\n\nWhich spec owns the inbox order?\n"
        );

        let relayed = asked(ConversationAskedBy {
            session_id: None,
            label: Some("fleet-ask".into()),
        });
        let rendered = render_kickoff(&template, &relayed, &[], 6);
        assert!(
            rendered.contains("asked by an agent a user relayed as \"fleet-ask\""),
            "{rendered}"
        );
        assert!(rendered.contains("the mandate `answer`"), "{rendered}");

        // The negative control: an operator conversation names neither.
        let mut operator = conversation(1);
        operator.summary.origin = ConversationOrigin::Operator;
        operator.summary.split_from = None;
        let rendered = render_kickoff(&template, &operator, &[], 6);
        assert!(
            rendered.contains("Origin: started by the developer\n"),
            "{rendered}"
        );
        assert!(!rendered.contains("asked by"), "{rendered}");
        assert!(!rendered.contains("mandate"), "{rendered}");
        assert!(!rendered.contains("asking agent"), "{rendered}");
    }
}
