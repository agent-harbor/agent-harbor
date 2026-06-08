// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in [`Sink`](crate::sink::Sink) implementations.
//!
//! A.2 ships only [`WebUiInboxSink`]; the chat-session, email, webhook,
//! and SMS sinks land in subsequent milestones (A.4 – A.7).

pub mod webui_inbox;

pub use webui_inbox::{WEBUI_INBOX_SINK_ID, WebUiInboxSink};
