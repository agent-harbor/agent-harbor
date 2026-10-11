// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel symmetry wire types.
//!
//! A feedback request goes back on the channel the task arrived on
//! (`specs/Communication-Channels.md` § "Channel Symmetry"). These types carry
//! that rule across the wire:
//!
//! - [`ChannelOrigin`] names the channel a task arrived on. It is recorded on
//!   the task when the task is created and copied onto every feedback request
//!   the task raises, so the origin is a stored fact rather than something
//!   reconstructed at delivery time.
//! - [`ChannelCapability`] is the vocabulary in which a request states what it
//!   needs from a surface and a channel states what it can do.
//! - [`FeedbackChannelDelivery`] records how a request was delivered on its
//!   origin channel: served in full, or announced with a link to a surface
//!   that can serve it, never silently flattened.
//!
//! The channel model that decides deliverability lives in
//! `ah_core::communication`; this module is only the shared wire vocabulary.

use crate::types::{FeedbackAttachment, FeedbackAttachmentType, FeedbackOption, FeedbackType};
use serde::{Deserialize, Serialize};

/// Maximum length of a channel identifier.
pub const MAX_CHANNEL_ID_CHARS: usize = 64;
/// Maximum length of a conversation or thread reference on an origin.
pub const MAX_CHANNEL_REFERENCE_CHARS: usize = 256;

/// Channel identifiers of Agent Harbor's own surfaces.
///
/// Third-party channels (`telegram`, `slack`, `email`, ...) use the
/// `channel_type()` of their `CommunicationChannel` implementation.
pub mod builtin_channel {
    /// The terminal / TUI interface.
    pub const CLI: &str = "cli";
    /// The WebUI, including the WebUI hosted inside the Agent Harbor app.
    pub const WEBUI: &str = "webui";
    /// Programmatic clients of the REST API.
    pub const REST_API: &str = "rest_api";
    /// The keyboard-shortcut prompt box (`specs/Slint-Tier1-Launcher-PRD.md`).
    pub const LAUNCHER: &str = "launcher";
    /// The system-tray icon of the Agent Harbor app.
    pub const TRAY: &str = "tray";
}

/// The channel a task arrived on.
///
/// `channel` is the channel identifier (one of [`builtin_channel`] or a
/// third-party `channel_type()`); `conversationId` / `threadId` locate the
/// conversation on a chat channel so the request returns to the same chat and
/// thread rather than to the channel at large.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ChannelOrigin {
    /// Channel identifier, e.g. `launcher`, `webui`, `telegram`.
    pub channel: String,
    /// Platform conversation the task arrived in (a Telegram chat id, a Slack
    /// channel id, ...). Absent for Agent Harbor's own surfaces.
    #[serde(
        rename = "conversationId",
        alias = "conversation_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub conversation_id: Option<String>,
    /// Platform thread or message the task arrived on, so the request is
    /// threaded under it.
    #[serde(
        rename = "threadId",
        alias = "thread_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_id: Option<String>,
}

impl ChannelOrigin {
    /// An origin on one of Agent Harbor's own surfaces (no conversation).
    pub fn surface(channel: &str) -> Self {
        Self {
            channel: channel.to_string(),
            conversation_id: None,
            thread_id: None,
        }
    }

    /// Validate the origin.
    ///
    /// The channel identifier is a lowercase ASCII token (`[a-z0-9_-]`, at
    /// most [`MAX_CHANNEL_ID_CHARS`]) so it can be matched against registered
    /// channel types without normalization; references are bounded and must
    /// not be blank.
    pub fn validate(&self) -> Result<(), String> {
        let channel = self.channel.as_str();
        if channel.is_empty() {
            return Err("origin channel cannot be empty".to_string());
        }
        if channel.chars().count() > MAX_CHANNEL_ID_CHARS {
            return Err(format!(
                "origin channel exceeds {MAX_CHANNEL_ID_CHARS} characters"
            ));
        }
        if !channel
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-'))
        {
            return Err(format!(
                "origin channel '{channel}' must be a lowercase identifier ([a-z0-9_-])"
            ));
        }
        for (name, value) in [
            ("conversationId", &self.conversation_id),
            ("threadId", &self.thread_id),
        ] {
            if let Some(value) = value {
                if value.trim().is_empty() {
                    return Err(format!("origin {name} cannot be blank"));
                }
                if value.chars().count() > MAX_CHANNEL_REFERENCE_CHARS {
                    return Err(format!(
                        "origin {name} exceeds {MAX_CHANNEL_REFERENCE_CHARS} characters"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// One thing a surface can do for a feedback request.
///
/// A channel declares the capabilities it has; a request needs some of them.
/// A request is served in full on a channel only when the channel has every
/// capability the request needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChannelCapability {
    /// Renders formatted content (Markdown or HTML).
    RichContent,
    /// Shows images, videos and links inline.
    Attachments,
    /// Lets the user draw on an attachment and anchor comments to a location
    /// (`specs/Agent-Feedback.md` § "Annotations").
    Annotation,
    /// Hosts agent-authored interactive HTML in the sandboxed iframe of
    /// `specs/Agent-Feedback.md` § "Iframe rendering".
    InteractiveHtml,
    /// Shows several candidate designs side by side, each annotatable on its
    /// own, with one expressed preference.
    VariantComparison,
    /// Lets the user answer the request where it appears.
    InlineReply,
}

impl ChannelCapability {
    /// Every capability, in canonical order.
    pub const ALL: [ChannelCapability; 6] = [
        ChannelCapability::RichContent,
        ChannelCapability::Attachments,
        ChannelCapability::Annotation,
        ChannelCapability::InteractiveHtml,
        ChannelCapability::VariantComparison,
        ChannelCapability::InlineReply,
    ];

    /// The wire name (`snake_case`).
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelCapability::RichContent => "rich_content",
            ChannelCapability::Attachments => "attachments",
            ChannelCapability::Annotation => "annotation",
            ChannelCapability::InteractiveHtml => "interactive_html",
            ChannelCapability::VariantComparison => "variant_comparison",
            ChannelCapability::InlineReply => "inline_reply",
        }
    }

    /// A phrase for user-facing announcement text.
    pub fn describe(self) -> &'static str {
        match self {
            ChannelCapability::RichContent => "formatted content",
            ChannelCapability::Attachments => "attached images or pages",
            ChannelCapability::Annotation => "drawing on the design",
            ChannelCapability::InteractiveHtml => "an interactive page",
            ChannelCapability::VariantComparison => "comparing variants side by side",
            ChannelCapability::InlineReply => "answering in place",
        }
    }
}

/// What a feedback request needs from the surface that serves it.
///
/// - every request needs [`ChannelCapability::InlineReply`], since it asks the
///   user for an answer;
/// - any attachment needs [`ChannelCapability::Attachments`];
/// - an annotatable attachment (image or rendered HTML) makes the request an
///   *annotated request* and needs [`ChannelCapability::Annotation`]: the
///   WebUI offers a drawing surface over every such attachment, and a surface
///   that shows the picture without it has flattened the request;
/// - a `custom_form`, a content directory or a `url` attachment needs
///   [`ChannelCapability::InteractiveHtml`];
/// - an `options` request with two or more candidates that carry attachments
///   is a variant comparison and needs
///   [`ChannelCapability::VariantComparison`].
///
/// The result is sorted in canonical order and free of duplicates.
pub fn feedback_surface_needs(
    feedback_type: FeedbackType,
    attachments: Option<&[FeedbackAttachment]>,
    options: Option<&[FeedbackOption]>,
    content_dir: Option<&str>,
) -> Vec<ChannelCapability> {
    let mut needs = vec![ChannelCapability::InlineReply];
    let option_attachments = options
        .unwrap_or_default()
        .iter()
        .flat_map(|option| option.attachments.as_deref().unwrap_or_default());
    let all: Vec<&FeedbackAttachment> =
        attachments.unwrap_or_default().iter().chain(option_attachments).collect();

    if !all.is_empty() {
        needs.push(ChannelCapability::Attachments);
    }
    if all.iter().any(|attachment| attachment.is_annotatable()) {
        needs.push(ChannelCapability::Annotation);
    }
    let has_url = all
        .iter()
        .any(|attachment| attachment.attachment_type == FeedbackAttachmentType::Url);
    if matches!(feedback_type, FeedbackType::CustomForm) || content_dir.is_some() || has_url {
        needs.push(ChannelCapability::InteractiveHtml);
    }
    let candidates_with_media = options
        .unwrap_or_default()
        .iter()
        .filter(|option| option.attachments.as_deref().is_some_and(|items| !items.is_empty()))
        .count();
    if matches!(feedback_type, FeedbackType::Options) && candidates_with_media >= 2 {
        needs.push(ChannelCapability::VariantComparison);
    }
    needs.sort();
    needs.dedup();
    needs
}

/// How a request was put in front of the user on its origin channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FeedbackDeliveryMode {
    /// The channel has every capability the request needs and serves it in
    /// full.
    Request,
    /// The channel lacks something the request needs. It carries an
    /// announcement naming what is missing and linking to a surface that can
    /// serve the request; the request itself is not flattened to fit.
    Announcement,
}

/// Lifecycle of a delivery on its channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FeedbackDeliveryState {
    /// The request or its announcement is on the channel.
    Delivered,
    /// The request was withdrawn and its delivery retracted from the channel.
    Retracted,
    /// The channel could not carry the delivery (`error` says why). The
    /// request stays pending and reachable through `link`.
    Failed,
}

/// How a retraction removed a delivery from its channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FeedbackRetraction {
    /// The platform message was deleted.
    Deleted,
    /// The platform cannot delete messages; a notice saying the request was
    /// withdrawn was posted in the same conversation and thread.
    Notice,
    /// An Agent Harbor surface: the delivery left the channel's feed, which
    /// reports it as retracted until the surface has observed that.
    Feed,
}

/// The record of a feedback request's delivery on its origin channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackChannelDelivery {
    /// The channel that carried the delivery (always the origin channel).
    pub channel: String,
    /// Served in full, or announced with a link.
    pub mode: FeedbackDeliveryMode,
    /// What the request needs from a surface (see [`feedback_surface_needs`]).
    pub needs: Vec<ChannelCapability>,
    /// The subset of `needs` the channel lacks. Empty exactly when `mode` is
    /// `request`.
    pub unmet: Vec<ChannelCapability>,
    /// A surface that serves the request in full (the Agent Harbor app /
    /// WebUI task page, focused on this request).
    pub link: String,
    /// Delivery lifecycle state.
    pub state: FeedbackDeliveryState,
    /// Platform message id of the delivery, when the channel reports one;
    /// this is what a retraction deletes.
    #[serde(
        rename = "platformMessageId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub platform_message_id: Option<String>,
    /// When the delivery was made (ISO 8601).
    #[serde(rename = "deliveredAt")]
    pub delivered_at: String,
    /// When the delivery was retracted (ISO 8601).
    #[serde(
        rename = "retractedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub retracted_at: Option<String>,
    /// How the retraction removed the delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retraction: Option<FeedbackRetraction>,
    /// Why delivery (or retraction) failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `true` when whether the message reached the channel is unknown: its
    /// send was interrupted, or the channel answered with a temporary
    /// failure (a timeout, a 5xx) that does not say whether it posted the
    /// message first. Such a delivery is `failed` and is not sent again, but
    /// unlike a delivery that definitely failed, withdrawing the request
    /// posts a withdrawal notice for it (and the flag stays once that
    /// delivery is `retracted`). Omitted when `false`.
    #[serde(
        rename = "outcomeUnknown",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub outcome_unknown: bool,
    /// How many attempts to retract this delivery failed for a reason that
    /// may pass (the channel was unreachable). While the request is
    /// withdrawn and the delivery not yet `retracted`, the server keeps
    /// retrying with a growing delay, up to a limit, after which `error`
    /// says it gave up. Omitted when zero.
    #[serde(
        rename = "retractionAttempts",
        default,
        skip_serializing_if = "is_zero"
    )]
    pub retraction_attempts: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// One entry of a channel's feedback feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackDeliveryFeedItem {
    /// Feedback request id.
    #[serde(rename = "feedbackId")]
    pub feedback_id: String,
    /// Task that raised the request.
    #[serde(rename = "taskId")]
    pub task_id: String,
    /// Request type.
    #[serde(rename = "type")]
    pub feedback_type: FeedbackType,
    /// The question, as the agent wrote it.
    pub question: String,
    /// Current request status.
    pub status: crate::types::FeedbackStatus,
    /// The delivery on this channel.
    pub delivery: FeedbackChannelDelivery,
    /// Present when the request shows a mockup derived from the user's own
    /// product (Design-First M4): a surface that lists the request — the
    /// tray, which cannot show the mockup itself — shows this disclaimer with
    /// it, so the user meets the mockup already knowing what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived: Option<crate::types::DerivedMockup>,
}

/// `GET /api/v1/feedback-deliveries?channel=...` response: what one of Agent
/// Harbor's own surfaces (launcher, tray, WebUI, CLI) has to show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackDeliveryFeed {
    /// The channel the feed belongs to.
    pub channel: String,
    /// Deliveries that are live (`delivered` or `failed` on a pending
    /// request) or `retracted`, newest first.
    pub items: Vec<FeedbackDeliveryFeedItem>,
}

/// Query for `GET /api/v1/feedback-deliveries`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackDeliveryFeedQuery {
    /// Channel identifier (required).
    pub channel: Option<String>,
    /// Maximum number of items (default 100, at most 500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_validation_accepts_identifiers_and_refuses_malformed_channels() {
        assert!(ChannelOrigin::surface(builtin_channel::LAUNCHER).validate().is_ok());
        let chat = ChannelOrigin {
            channel: "telegram".to_string(),
            conversation_id: Some("-1001".to_string()),
            thread_id: Some("42".to_string()),
        };
        assert!(chat.validate().is_ok());
        for bad in ["", "Launcher", "web ui", "a/b"] {
            assert!(
                ChannelOrigin::surface(bad).validate().is_err(),
                "{bad:?} must be refused"
            );
        }
        let blank_thread = ChannelOrigin {
            thread_id: Some("  ".to_string()),
            ..chat
        };
        assert!(blank_thread.validate().is_err());
    }

    #[test]
    fn origin_refuses_unknown_fields() {
        let parsed: Result<ChannelOrigin, _> =
            serde_json::from_str(r#"{"channel":"webui","surface":"richest"}"#);
        assert!(parsed.is_err());
    }
}
