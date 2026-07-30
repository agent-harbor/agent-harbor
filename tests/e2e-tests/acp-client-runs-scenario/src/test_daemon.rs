// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ownership-safe cleanup for daemons incidentally auto-started by tests.

pub use ah_daemon::test_support::{ScopedTestDaemonEnvironment, TestDaemonEnvironment};
