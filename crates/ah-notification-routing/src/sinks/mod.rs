// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in [`Sink`](crate::sink::Sink) implementations.
//!
//! Through A.5 the crate ships:
//!   * [`WebUiInboxSink`] (A.2) — default sink, writes to the
//!     notifications inbox.
//!   * [`ChatSessionSink`] (A.4) — injects an inbound message into the
//!     recipient's active manager-agent chat session via the
//!     [`ChatSessionDispatch`] trait.
//!   * [`EmailSink`] (A.5) — sends an outbound email through the
//!     Email-Channel adapter via the [`EmailSendDispatch`] trait.
//!
//! The webhook and SMS sinks land in A.7.

pub mod chat_session;
pub mod chat_session_dispatch;
pub mod chat_session_test_dispatch;
pub mod email;
pub mod email_dispatch;
pub mod email_test_dispatch;
pub mod webui_inbox;

pub use chat_session::{CHAT_SESSION_SINK_ID, ChatSessionSink};
pub use chat_session_dispatch::{
    ActiveSession, ChatSessionDispatch, DispatchError, InjectedMessage, MessageRef,
    ProductionChatSessionDispatch,
};
pub use chat_session_test_dispatch::TestChatSessionDispatch;
pub use email::{EMAIL_SINK_ID, EmailSink};
pub use email_dispatch::{
    EmailDispatchError, EmailSendDispatch, EmailSendReceipt, OutboundEmailMessage,
    ProductionEmailDispatch,
};
pub use email_test_dispatch::TestEmailDispatch;
pub use webui_inbox::{WEBUI_INBOX_SINK_ID, WebUiInboxSink};
