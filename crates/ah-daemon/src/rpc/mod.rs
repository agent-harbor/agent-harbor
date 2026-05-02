// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TaskManager RPC layered over the daemon's control socket.
//!
//! `server::serve_control_socket` reads `ControlRequest`s from a
//! per-connection `UnixStream`, dispatches each to the held
//! `Arc<dyn TaskManager>`, and writes back `ControlResponse`s. Event
//! subscriptions spawn a forwarding task that pumps the broadcast channel
//! returned by `task_events_receiver` onto the wire.
//!
//! `client::RpcTaskManager` connects to the same socket on the CLI side
//! and exposes the `TaskManager` trait. Internally a single reader task
//! routes each `ControlResponse` by `request_id`/`subscription_id`; method
//! calls funnel through an `mpsc` channel so the writer half is single-
//! consumer.

pub mod client;
pub mod server;
