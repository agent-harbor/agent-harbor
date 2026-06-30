// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session event architecture types
//!
//! This module defines the core traits for the unified event bus architecture
//! that allows different agent types (ACP, JSON-output, text-output) to be
//! abstracted behind a common interface. All consumers (TUI, access point,
//! REST API, recorders) work identically regardless of agent type.
//!
//! ## Architecture Overview
//!
//! The session event architecture consists of:
//! - **Event Producers**: Implement `AgentActivitySource` to produce events
//!   from different agent types (ACP protocol, JSON output, text parsing)
//! - **Event Consumers**: Implement `AgentActivitySink` to consume events
//!   for different purposes (TUI display, network broadcast, persistence)
//!
//! ## Consumption Modes
//!
//! Event sources support two consumption modes:
//!
//! 1. **Pull mode**: Call `wait_for_events()` to await until events are available,
//!    then call `poll_event()` repeatedly to consume buffered events.
//!
//! 2. **Push mode**: Attach one or more `AgentActivitySink`s via `attach_sink()`.
//!    Events are forwarded to sinks immediately and are not buffered.
//!
//! ## Example Usage
//!
//! ```rust,ignore
//! // Pull mode
//! loop {
//!     if !session.wait_for_events().await {
//!         break; // Session ended
//!     }
//!     while let Some(event) = session.poll_event() {
//!         process_event(event);
//!     }
//! }
//!
//! // Push mode
//! session.attach_sink(Box::new(my_sink));
//! session.run_until_ended().await;
//! ```

use std::future::Future;

use serde::{Deserialize, Serialize};

/// Authoritative liveness / restore state of a [`Session`](crate) per
/// `specs/Public/Session-Lifecycle.md`.
///
/// A Session is the durable identity of a unit of agent work that is *aware of
/// whether a live agent process currently backs it*. This is **authoritative
/// state**, not a probe: the daemon records it, the REST surface exposes it,
/// and message delivery branches on it.
///
/// ```text
///                  deliver() / start
///    Dormant ───────────────────────────▶ Resuming ───────────▶ Live
///       ▲                                                          │
///       │  agent exits / process lost / explicit park              │
///       └──────────────────────────────────────────────────────────┘
///                           (history is always durable)
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum SessionLiveness {
    /// An agent process currently backs the session (`RunningAgent` present
    /// and running).
    Live,
    /// No live process. The session's history is persisted and complete; it
    /// can be resumed at any time. A session is `Dormant` after the agent
    /// exits, after it parks awaiting input, or after a controlled stop.
    #[default]
    Dormant,
    /// A live process is being materialized from durable state (snapshot
    /// restore + session-file regeneration + agent launch). Transient.
    Resuming,
}

impl From<crate::task::TaskState> for SessionLiveness {
    /// Project a persisted execution status onto the authoritative liveness
    /// state. `Running` means a process backs the session (`Live`);
    /// `Provisioning` / `Resuming` mean a process is being materialized
    /// (`Resuming`); every other status means no live process backs the
    /// session yet or any longer (`Dormant`).
    fn from(state: crate::task::TaskState) -> Self {
        use crate::task::TaskState;
        match state {
            TaskState::Running => SessionLiveness::Live,
            TaskState::Provisioning | TaskState::Resuming => SessionLiveness::Resuming,
            TaskState::Draft
            | TaskState::Queued
            | TaskState::Pausing
            | TaskState::Paused
            | TaskState::Stopping
            | TaskState::Stopped
            | TaskState::Completed
            | TaskState::Failed
            | TaskState::Cancelled
            | TaskState::Merged => SessionLiveness::Dormant,
        }
    }
}

/// Session lifecycle states.
///
/// Tracks the current state of an agent session from creation through completion.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum SessionState {
    /// Session object created but not yet started.
    Created,
    /// Initializing (ACP handshake, agent subprocess startup, etc.).
    Initializing,
    /// Agent is active and processing tasks.
    Active,
    /// Waiting for user input (permission request, prompt, etc.).
    WaitingForInput,
    /// Session completed successfully.
    Completed,
    /// Session failed due to error or agent crash.
    Failed,
}

/// Trait for producing agent activity events.
///
/// Implementors wrap different agent types (ACP, JSON-output, text-output)
/// and expose a unified interface for event consumption. This abstraction
/// allows all consumers to work identically regardless of the underlying
/// agent implementation.
///
/// The source supports two consumption modes:
///
/// 1. **Pull mode**: Call `wait_for_events()` to await until events are available,
///    then call `poll_event()` repeatedly to consume buffered events.
///
/// 2. **Push mode**: Attach one or more `AgentActivitySink`s via `attach_sink()`.
///    Events are forwarded to sinks immediately and are not buffered.
///
/// # Type Parameters
///
/// - `Event`: The event type (typically `SessionEvent` from `ah-core`). This is
///   generic to avoid circular dependencies between crates.
pub trait AgentActivitySource<Event> {
    /// Get the session ID for this source.
    ///
    /// The session ID uniquely identifies this agent session and is used
    /// by consumers to correlate events.
    fn session_id(&self) -> &str;

    /// Get current session state.
    ///
    /// Returns the current lifecycle state of the session, which can be
    /// used to determine if the session is ready for input, has completed, etc.
    fn state(&self) -> SessionState;

    /// Wait until one or more events are available for consumption.
    ///
    /// This async method blocks until events are available in the buffer,
    /// or returns immediately if events are already buffered. Returns `false`
    /// if the source has ended and no more events will be produced.
    ///
    /// # Returns
    ///
    /// - `true`: Events are available, call `poll_event()` to consume them
    /// - `false`: Source has ended, no more events will be produced
    ///
    /// # Usage
    ///
    /// This method is the async portion of the await + poll pattern:
    ///
    /// ```rust,ignore
    /// while source.wait_for_events().await {
    ///     while let Some(event) = source.poll_event() {
    ///         // Process event
    ///     }
    /// }
    /// ```
    fn wait_for_events(&self) -> impl Future<Output = bool> + Send;

    /// Poll for the next buffered event (non-blocking).
    ///
    /// Returns `None` when no buffered events remain. Use `wait_for_events()`
    /// first to ensure events are available.
    ///
    /// # Note
    ///
    /// When sinks are attached via `attach_sink()`, events are forwarded to
    /// them immediately and are not buffered, so this method will always
    /// return `None` in push mode.
    fn poll_event(&mut self) -> Option<Event>;

    /// Attach a sink to receive events immediately (push mode).
    ///
    /// When sinks are attached, events are forwarded to them as they arrive
    /// and are not buffered. Multiple sinks can be attached; events are sent
    /// to all of them.
    ///
    /// # Note
    ///
    /// Once sinks are attached, `poll_event()` will no longer return events
    /// as they are being forwarded to the sinks instead.
    fn attach_sink(&mut self, sink: Box<dyn AgentActivitySink<Event>>);

    /// Detach all sinks, returning to pull mode with buffering.
    ///
    /// After calling this method, events will be buffered again and can
    /// be consumed via `poll_event()`.
    fn detach_sinks(&mut self);

    /// Check if the source has ended (agent process exited).
    ///
    /// Returns `true` if the agent session has completed and no more events
    /// will be produced. This can be used to determine when to stop polling.
    fn is_ended(&self) -> bool;
}

/// Trait for consuming agent activity events.
///
/// Implementors receive events from agent sessions and process them according
/// to their specific needs (TUI display, network broadcast, persistence, etc.).
///
/// Sinks can be attached to an `AgentActivitySource` for immediate event
/// forwarding (push mode), or events can be polled manually (pull mode).
///
/// # Type Parameters
///
/// - `Event`: The event type (typically `SessionEvent` from `ah-core`). This is
///   generic to avoid circular dependencies between crates.
///
/// # Thread Safety
///
/// Sinks must be `Send` to allow them to be transferred between threads.
/// The trait does not require `Sync` as sinks are typically owned by a single
/// consumer and not shared.
pub trait AgentActivitySink<Event>: Send {
    /// Process an agent activity event.
    ///
    /// The session_id identifies which agent session produced the event.
    /// This method is called for each event as it is produced by the source.
    ///
    /// # Parameters
    ///
    /// - `session_id`: The ID of the session that produced the event
    /// - `event`: The event to process (passed by reference to allow multiple sinks)
    ///
    /// # Returns
    ///
    /// - `true`: Continue receiving events
    /// - `false`: Detach this sink (no longer interested in events)
    fn on_event(&mut self, session_id: &str, event: &Event) -> bool;

    /// Called when a session ends (agent process exited).
    ///
    /// This provides notification that the session has completed, either
    /// successfully or due to an error. Sinks can use this to perform
    /// cleanup or final processing.
    ///
    /// # Parameters
    ///
    /// - `session_id`: The ID of the session that ended
    /// - `exit_code`: The exit code of the agent process, if available.
    ///   `None` indicates the process was killed by a signal or the exit
    ///   code could not be determined.
    fn on_session_ended(&mut self, session_id: &str, exit_code: Option<i32>);
}
