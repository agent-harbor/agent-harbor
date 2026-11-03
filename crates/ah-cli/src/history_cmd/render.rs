// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Markdown renderings of the history model, shared by `ah history` and
//! the `ah mcp history` tools. The JSON rendering is the model itself
//! (`ah_domain_types::conversation`), whose field names are a stable
//! contract.
//!
//! Content arrives from the daemon already masked for the reader; nothing
//! here unmasks or re-reads it. Message bodies are shown as they are: they
//! are Markdown already (`specs/Encrypted-Chat-History-Database.md` § 3.4).

use std::fmt::Write as _;

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, HistoryAuthorRole, HistoryConversations, HistoryMessage,
    HistorySearchResults, HistorySources, HistoryThread,
};
use ah_domain_types::screen_activity::ScreenActivitySearchResults;

/// One line of Markdown: newlines turned into spaces.
fn inline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn role_label(role: HistoryAuthorRole) -> &'static str {
    match role {
        HistoryAuthorRole::SelfUser => "You",
        HistoryAuthorRole::OtherHuman => "Participant",
        HistoryAuthorRole::Bot => "Bot",
        HistoryAuthorRole::Llm => "Assistant",
    }
}

fn conversation_facts(out: &mut String, conversation: &Conversation) {
    let _ = writeln!(out, "- Conversation: `{}`", conversation.id);
    let _ = writeln!(out, "- Source: {}", conversation.source);
    if let Some(partition) = &conversation.partition {
        let _ = writeln!(out, "- Partition: {partition}");
    }
    let _ = writeln!(out, "- Platform: {}", conversation.platform);
    if !conversation.participants.is_empty() {
        let _ = writeln!(
            out,
            "- Participants: {}",
            conversation.participants.join(", ")
        );
    }
    if let Some(first) = &conversation.first_activity {
        let _ = writeln!(out, "- First activity: {first}");
    }
    if let Some(last) = &conversation.last_activity {
        let _ = writeln!(out, "- Last activity: {last}");
    }
    let _ = writeln!(out, "- Messages: {}", conversation.message_count);
    if let Some(url) = &conversation.url {
        let _ = writeln!(out, "- URL: {url}");
    }
}

fn message(out: &mut String, message: &HistoryMessage, anchor: Option<&str>) {
    let mut heading = role_label(message.role).to_string();
    if let Some(author) = &message.message.author_display {
        let _ = write!(heading, " ({})", inline(author));
    }
    let mut facts = vec![format!("message `{}`", message.id())];
    if let Some(time) = &message.platform_time {
        facts.push(time.clone());
    }
    if let Some(edited) = &message.edited_at {
        facts.push(format!("edited {edited}"));
    }
    if let Some(parent) = &message.reply_to {
        facts.push(format!("reply to `{parent}`"));
    }
    if anchor == Some(message.id()) {
        facts.push("anchor".to_string());
    }
    let _ = writeln!(out, "## {heading} · {}\n", facts.join(" · "));
    let _ = writeln!(out, "{}\n", message.message.body.trim_end());
    if !message.attachments.is_empty() {
        let _ = writeln!(out, "Attachments:");
        for attachment in &message.attachments {
            let mut line = format!("- {}", inline(&attachment.name));
            if let Some(url) = &attachment.url {
                let _ = write!(line, " <{url}>");
            }
            if let Some(text) = &attachment.extracted_text {
                let _ = write!(line, ": {}", inline(text));
            }
            let _ = writeln!(out, "{line}");
        }
        out.push('\n');
    }
    if !message.reactions.is_empty() {
        let reactions: Vec<String> = message
            .reactions
            .iter()
            .map(|reaction| format!("{} ×{}", reaction.label, reaction.count))
            .collect();
        let _ = writeln!(out, "Reactions: {}\n", reactions.join(", "));
    }
}

/// `ah history sources`.
pub fn sources(sources: &HistorySources) -> String {
    let mut out = String::from("# History sources\n\n");
    if sources.sources.is_empty() {
        out.push_str("No history source is readable here.\n");
        return out;
    }
    for source in &sources.sources {
        let _ = writeln!(
            out,
            "- **{}**: {} conversation{}{}",
            source.source,
            source.conversations,
            if source.conversations == 1 { "" } else { "s" },
            source
                .last_activity
                .as_ref()
                .map(|last| format!(", last activity {last}"))
                .unwrap_or_default()
        );
        for partition in &source.partitions {
            let _ = writeln!(
                out,
                "  - {}: {}",
                partition.partition, partition.conversations
            );
        }
    }
    out
}

fn conversation_line(conversation: &Conversation) -> String {
    let mut facts = vec![conversation.source.clone()];
    if let Some(partition) = &conversation.partition {
        facts.push(partition.clone());
    }
    if let Some(last) = &conversation.last_activity {
        facts.push(last.clone());
    }
    facts.push(format!("{} messages", conversation.message_count));
    format!(
        "**{}** `{}` ({})",
        inline(&conversation.title),
        conversation.id,
        facts.join(", ")
    )
}

/// `ah history list`.
pub fn conversations(conversations: &HistoryConversations) -> String {
    let mut out = String::from("# Conversations\n\n");
    if conversations.conversations.is_empty() {
        out.push_str("No conversation matches.\n");
        return out;
    }
    for conversation in &conversations.conversations {
        let _ = writeln!(out, "- {}", conversation_line(conversation));
    }
    out
}

/// `ah history search`.
pub fn search(results: &HistorySearchResults) -> String {
    let mut out = format!("# History search: {}\n\n", inline(&results.query));
    let _ = writeln!(out, "Sources: {}\n", results.sources.join(", "));
    if results.hits.is_empty() {
        out.push_str("No conversation matches.\n");
        return out;
    }
    for (rank, hit) in results.hits.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}. {}",
            rank + 1,
            conversation_line(&hit.conversation)
        );
        if !hit.snippet.is_empty() {
            let _ = writeln!(out, "   > {}", inline(&hit.snippet));
        }
        if let Some(message) = &hit.matched_message {
            let _ = writeln!(
                out,
                "   Matched message `{message}` (`ah history thread {} --message {message}`)",
                hit.conversation.id
            );
        }
    }
    out
}

/// `ah history search --source screen-activity` (SDS17): screen-activity
/// entries, newest first, with the matching text and (when the grant allows
/// it) a note that a keyframe image is attached.
pub fn screen_activity(results: &ScreenActivitySearchResults) -> String {
    let mut out = format!("# Screen activity search: {}\n\n", inline(&results.query));
    let _ = writeln!(out, "Source: {} (mode: {})", results.source, results.mode);
    let _ = writeln!(
        out,
        "Images: {}\n",
        if results.images_allowed {
            "allowed by the grant"
        } else {
            "not allowed by the grant"
        }
    );
    if results.entries.is_empty() {
        out.push_str("No screen activity matches.\n");
        return out;
    }
    for (rank, entry) in results.entries.iter().enumerate() {
        let window = entry.window_title.as_deref().unwrap_or("");
        let _ = writeln!(
            out,
            "{}. {} — {}{}",
            rank + 1,
            entry.captured_at,
            entry.app_name,
            if window.is_empty() {
                String::new()
            } else {
                format!(" — {}", inline(window))
            }
        );
        if let Some(url) = &entry.url {
            let _ = writeln!(out, "   URL: {}", inline(url));
        }
        if let Some(session) = &entry.session {
            let _ = writeln!(out, "   Session: {session}");
        }
        if !entry.text.is_empty() {
            let _ = writeln!(out, "   > {}", inline(&entry.text));
        }
        if entry.image_included {
            let _ = writeln!(out, "   [keyframe image attached]");
        }
    }
    out
}

/// `ah history show`.
pub fn transcript(transcript: &ConversationTranscript) -> String {
    let mut out = format!("# {}\n\n", inline(&transcript.conversation.title));
    conversation_facts(&mut out, &transcript.conversation);
    out.push('\n');
    for item in &transcript.messages {
        message(&mut out, item, None);
    }
    out
}

/// `ah history thread`.
pub fn thread(thread: &HistoryThread) -> String {
    let mut out = format!("# {}\n\n", inline(&thread.conversation.title));
    conversation_facts(&mut out, &thread.conversation);
    let _ = writeln!(
        out,
        "- Thread around message `{}` ({} before, {} after)\n",
        thread.anchor, thread.bounds.before, thread.bounds.after
    );
    if thread.more_before {
        out.push_str("_Earlier messages are not shown._\n\n");
    }
    for item in &thread.messages {
        message(&mut out, item, Some(&thread.anchor));
    }
    if thread.more_after {
        out.push_str("_Later messages are not shown._\n");
    }
    out
}

/// `ah history sync`'s outcome: one line per account (SDS9).
pub fn sync(reports: &super::HistorySyncReports) -> String {
    let mut out = String::from("# History sync\n\n");
    if reports.accounts.is_empty() {
        out.push_str(
            "No history account is configured. Define one under [history-accounts.<name>] in \
             your configuration.\n",
        );
        return out;
    }
    for report in &reports.accounts {
        let _ = write!(
            out,
            "- **{}** ({} → {}",
            report.account, report.platform, report.source
        );
        if let Some(partition) = &report.partition {
            let _ = write!(out, ", partition {partition}");
        }
        out.push_str("): ");
        match (&report.error_kind, &report.error) {
            (Some(kind), Some(error)) => {
                let _ = write!(out, "failed ({kind}): {}", inline(error));
            }
            _ => {
                let _ = write!(
                    out,
                    "{} conversations written, {} in all{}",
                    report.written,
                    report.synced_conversations,
                    if report.complete {
                        ", up to date"
                    } else {
                        ", more to fetch"
                    }
                );
            }
        }
        out.push('\n');
    }
    out
}
