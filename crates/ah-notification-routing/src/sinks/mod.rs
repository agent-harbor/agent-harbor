// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in [`Sink`](crate::sink::Sink) implementations.
//!
//! Through A.7 the crate ships:
//!   * [`WebUiInboxSink`] (A.2) — default sink, writes to the
//!     notifications inbox.
//!   * [`AgentSessionSink`] (Agent-Notification-Channel M1) — appends one
//!     typed event to a coding agent session's queue via the
//!     [`AgentSessionDispatch`] trait.  The only sink with a default-deny
//!     admission policy, because an agent pays for every delivered line.
//!   * [`ChatSessionSink`] (A.4) — injects an inbound message into the
//!     recipient's active manager-agent chat session via the
//!     [`ChatSessionDispatch`] trait.
//!   * [`EmailSink`] (A.5) — sends an outbound email through the
//!     Email-Channel adapter via the [`EmailSendDispatch`] trait.
//!   * [`WebhookSink`] (A.7) — HMAC-SHA256-signed HTTP POST to a
//!     per-route URL.
//!   * [`SmsSink`] (A.7) — SMS through a pluggable [`SmsProvider`]
//!     (Twilio is the reference impl; tests use [`TestSmsProvider`]).

pub mod agent_session;
pub mod agent_session_dispatch;
pub mod agent_session_test_dispatch;
pub mod chat_session;
pub mod chat_session_dispatch;
pub mod chat_session_test_dispatch;
pub mod email;
pub mod email_dispatch;
pub mod email_test_dispatch;
pub mod push;
pub mod screen;
pub mod sms;
pub mod webhook;
pub mod webui_inbox;

pub use agent_session::{AGENT_SESSION_SINK_ID, AgentSessionSink, event_kind_for};
pub use agent_session_dispatch::{
    AgentSessionDispatch, AttachedMonitor, ProductionAgentSessionDispatch,
};
pub use agent_session_test_dispatch::TestAgentSessionDispatch;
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
pub use sms::{
    SMS_SINK_ID, SmsProvider, SmsProviderError, SmsReceipt, SmsSink, TestSmsProvider,
    TwilioProvider, compose_sms_body,
};
pub use webhook::{
    SIGNATURE_HEADER, WEBHOOK_SINK_ID, WebhookBackoff, WebhookRetryPolicy, WebhookSecretResolver,
    WebhookSecretSource, WebhookSink, WebhookSinkConfig, compute_signature,
};
pub use webui_inbox::{WEBUI_INBOX_SINK_ID, WebUiInboxSink};
