// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 Slice 2: group-room attention model classifier.
//!
//! Decides whether an inbound group message should:
//!
//! - **[`Attention::Buffer`]** — only persist to `channel_messages` (no
//!   LLM call, no outbound reply); the un-addressed turn-cluster will
//!   eventually flow into the next `Invoke` call as context, OR
//! - **[`Attention::Invoke`]** — dispatch to the bound workspace's
//!   agent, passing the recent buffered messages as context.
//!
//! Inputs are the [`ah_core::communication::InboundMessage`] surfaced by
//! the transport plus three pieces of bot-specific configuration: the
//! bot's own platform user id, the bot's `@handle`, and the list of
//! slash-command prefixes that should always invoke the agent (the
//! default in Slice 2 is `["/ask", "/work", "/status", "/connect"]`).
//!
//! Per the spec at `External-Conversation-Routing.md` §"Group attention
//! model":
//!
//! - default = `Buffer`,
//! - explicit `@bot` entity mention → `Invoke`,
//! - reply-to-bot → `Invoke`,
//! - recognized slash command (exact word match) → `Invoke`,
//! - DM (`chat_kind = Private`, or absent) → always `Invoke`
//!   (the dispatcher consults the classifier from the group path only,
//!   but the classifier handles DMs defensively).
//!
//! The "exact word match" semantics on slash commands prevent
//! near-misses (`/asking` is not `/ask`).  The entity-based mention
//! check prevents text-only lookalikes (`@bot_lookalike` reading the
//! bot's handle as a substring) from invoking — mentions must come
//! through the transport's entity list, not raw text search.

use ah_core::communication::{ChatKind, InboundMessage};

/// What the dispatcher should do with a group-chat inbound message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    /// Persist the message to `channel_messages` but do not invoke the
    /// agent; the un-addressed message becomes part of the buffered
    /// turn-cluster for the next `Invoke`.
    Buffer,
    /// Dispatch to the agent — the agent receives the recent
    /// un-addressed messages plus this one as context.
    Invoke,
}

/// Classifier that decides whether a group-chat inbound message should
/// buffer or invoke the agent.
///
/// Construct one per platform-bot worker at startup (via
/// [`AttentionClassifier::new`]) using the bot's `getMe` result for the
/// `platform_user_id` and `handle`, and a workspace-configured list of
/// recognized slash commands.  Cheap to clone (small `String` + `Vec`).
#[derive(Debug, Clone)]
pub struct AttentionClassifier {
    /// Bot's own stable platform user id (e.g. Telegram `from.id`
    /// rendered as a string).  Matched against
    /// [`InboundMessage::mentions`] for the entity-based path and
    /// against [`MessageReplyContext::platform_user_id`] for the
    /// reply-to-bot path.
    bot_platform_user_id: String,
    /// Bot's `@handle` (without the leading `@`).  Matched against
    /// [`InboundMessage::mentions`] alongside the platform user id so
    /// `mention`-type entities (`@username` slices) classify correctly
    /// without requiring the dispatcher to resolve them up-front.
    bot_handle: String,
    /// Slash commands whose presence at the START of a message
    /// classifies it as `Invoke`.  Stored with the leading `/` and
    /// matched as a whole-word prefix (the next char in the message
    /// must be whitespace, `@`, or end-of-string — see
    /// [`AttentionClassifier::starts_with_invoke_slash_command`]).
    invoke_slash_commands: Vec<String>,
}

impl AttentionClassifier {
    /// Build a new classifier.
    ///
    /// * `bot_platform_user_id` — the bot's own platform user id (e.g.
    ///   the value of `getMe().id` rendered as a string).
    /// * `bot_handle` — the bot's `@username` WITHOUT the leading `@`
    ///   (e.g. `"AgentHarborBot"`).  May be empty if the transport
    ///   does not surface a handle; then handle-based mention matching
    ///   simply never fires.
    /// * `invoke_slash_commands` — slash-command prefixes that always
    ///   invoke the agent (e.g. `["/ask", "/work", "/status",
    ///   "/connect"]`).  Each entry MUST start with `/`.
    pub fn new(
        bot_platform_user_id: String,
        bot_handle: String,
        invoke_slash_commands: Vec<String>,
    ) -> Self {
        Self {
            bot_platform_user_id,
            bot_handle,
            invoke_slash_commands,
        }
    }

    /// The default slash-command set for M7 Slice 2: `/ask`, `/work`,
    /// `/status`, `/connect`.  `/connect` is included so the Flow B
    /// picker fires when a user runs the bare command; `/connect
    /// <token>` (Flow A) is handled BEFORE the classifier sees it so
    /// the carve-out doesn't double-fire.
    pub fn default_slash_commands() -> Vec<String> {
        vec![
            "/ask".to_string(),
            "/work".to_string(),
            "/status".to_string(),
            "/connect".to_string(),
        ]
    }

    /// Classify a single inbound message.
    pub fn classify(&self, msg: &InboundMessage) -> Attention {
        // DM / private fallback: always invoke.  The dispatcher's group
        // path will not normally hand us a Private chat — that goes
        // through the M2 binding path — but defensively classify it
        // here in case anyone reuses the classifier outside the group
        // dispatcher.
        let is_group = msg
            .conversation
            .as_ref()
            .and_then(|c| c.chat_kind)
            .map(ChatKind::is_group)
            .unwrap_or(false);
        if !is_group {
            return Attention::Invoke;
        }

        // Entity-based bot mention.
        if self.mentions_bot(msg) {
            return Attention::Invoke;
        }

        // Reply-to-bot.
        if self.replies_to_bot(msg) {
            return Attention::Invoke;
        }

        // Recognized slash command at the start of the message.
        if self.starts_with_invoke_slash_command(&msg.content) {
            return Attention::Invoke;
        }

        Attention::Buffer
    }

    /// True when [`InboundMessage::mentions`] contains either the
    /// bot's `platform_user_id` (text_mention path) or `@<handle>` /
    /// the bare `handle` (mention path).
    fn mentions_bot(&self, msg: &InboundMessage) -> bool {
        if msg.mentions.is_empty() {
            return false;
        }
        let bot_handle_at = if self.bot_handle.is_empty() {
            String::new()
        } else {
            format!("@{}", self.bot_handle)
        };
        msg.mentions.iter().any(|m| {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return false;
            }
            if !self.bot_platform_user_id.is_empty() && trimmed == self.bot_platform_user_id {
                return true;
            }
            if !self.bot_handle.is_empty()
                && (trimmed == bot_handle_at || trimmed == self.bot_handle)
            {
                return true;
            }
            false
        })
    }

    /// True when the message replies to a message authored by the bot.
    fn replies_to_bot(&self, msg: &InboundMessage) -> bool {
        if self.bot_platform_user_id.is_empty() {
            return false;
        }
        msg.reply_to
            .as_ref()
            .map(|r| r.platform_user_id == self.bot_platform_user_id)
            .unwrap_or(false)
    }

    /// True when `content` begins with one of the configured slash
    /// commands as a whole word.  "Whole word" means: after the
    /// command, the next character must be whitespace, `@` (so
    /// `/ask@AgentHarborBot foo` matches the M2 `@bot` suffix), or
    /// end-of-string.  `/asking` does NOT match `/ask`.
    fn starts_with_invoke_slash_command(&self, content: &str) -> bool {
        let trimmed = content.trim_start();
        for cmd in &self.invoke_slash_commands {
            let Some(rest) = trimmed.strip_prefix(cmd.as_str()) else {
                continue;
            };
            match rest.chars().next() {
                None => return true,
                Some('@') => return true,
                Some(c) if c.is_whitespace() => return true,
                Some(_) => continue,
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::communication::{
        ChatKind, ConversationContext, InboundMessage, MessageReplyContext,
    };

    fn classifier() -> AttentionClassifier {
        AttentionClassifier::new(
            "10".to_string(),
            "AgentHarborBot".to_string(),
            AttentionClassifier::default_slash_commands(),
        )
    }

    fn group_msg(text: &str) -> InboundMessage {
        InboundMessage {
            content: text.to_string(),
            sender: "alice".to_string(),
            platform_user_id: Some("100".to_string()),
            channel_type: "telegram".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "-100200300".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind: Some(ChatKind::Group),
            }),
            timestamp: 1700000000,
            mentions: Vec::new(),
            reply_to: None,
        }
    }

    fn private_msg(text: &str) -> InboundMessage {
        let mut m = group_msg(text);
        if let Some(c) = m.conversation.as_mut() {
            c.chat_kind = Some(ChatKind::Private);
        }
        m
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plain_group_text_buffers() {
        let c = classifier();
        let m = group_msg("just chatting about lunch");
        assert_eq!(c.classify(&m), Attention::Buffer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bot_mention_invokes() {
        let c = classifier();
        let mut m = group_msg("hey @AgentHarborBot what's up");
        m.mentions = vec!["@AgentHarborBot".to_string()];
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bot_mention_by_user_id_invokes() {
        let c = classifier();
        let mut m = group_msg("hey there");
        m.mentions = vec!["10".to_string()];
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reply_to_bot_invokes() {
        let c = classifier();
        let mut m = group_msg("yes please");
        m.reply_to = Some(MessageReplyContext {
            platform_user_id: "10".to_string(),
            message_id: "9".to_string(),
        });
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reply_to_other_user_buffers() {
        let c = classifier();
        let mut m = group_msg("yes please");
        m.reply_to = Some(MessageReplyContext {
            platform_user_id: "999".to_string(),
            message_id: "9".to_string(),
        });
        assert_eq!(c.classify(&m), Attention::Buffer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ask_slash_invokes() {
        let c = classifier();
        let m = group_msg("/ask what is going on?");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ask_slash_with_bot_suffix_invokes() {
        let c = classifier();
        let m = group_msg("/ask@AgentHarborBot what is going on?");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ask_alone_invokes() {
        let c = classifier();
        let m = group_msg("/ask");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unrelated_slash_buffers() {
        let c = classifier();
        let m = group_msg("/unrelated heya");
        assert_eq!(c.classify(&m), Attention::Buffer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn near_miss_slash_buffers() {
        let c = classifier();
        let m = group_msg("/asking is a verb");
        assert_eq!(c.classify(&m), Attention::Buffer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn dm_always_invokes() {
        let c = classifier();
        let m = private_msg("hi");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn lookalike_handle_text_buffers() {
        let c = classifier();
        // The message TEXT contains `@AgentHarborBot_lookalike` but the
        // entity list is empty — this must NOT invoke.
        let m = group_msg("hi @AgentHarborBot_lookalike what's up");
        assert_eq!(c.classify(&m), Attention::Buffer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn connect_slash_invokes() {
        let c = classifier();
        let m = group_msg("/connect");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn status_slash_invokes() {
        let c = classifier();
        let m = group_msg("/status please");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn work_slash_invokes() {
        let c = classifier();
        let m = group_msg("/work on the bug");
        assert_eq!(c.classify(&m), Attention::Invoke);
    }
}
