// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable daemon lifecycle helpers shared across `ah` daemonized
//! subcommands. Provides the accept-vs-idle `tokio::select!` loop, a
//! `SocketCleanup` Drop guard for the bound UDS, and a `setsid()`-based
//! detached-spawn primitive.

pub mod lifecycle;
pub mod paths;
pub mod spawn;
