// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The autocomplete dependencies the status-row tests give their session
//! viewers and Agent Activity models (M16b of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! They are the ones `ah session view` gives a viewer outside any
//! repository: [`AutocompleteDependencies::without_repository`], with no
//! workspace files behind the task entry. The status row reads nothing from
//! the workspace. Without them, each viewer and each Activity model indexes
//! the test's working directory, the agent-harbor checkout (about 25,000
//! tracked files on 2026-12-13): a viewer through the enumerator a fixture
//! gave it, an Activity model given none through
//! `viewer::default_autocomplete_dependencies`. In a debug build that costs
//! tens of seconds per model, which took four of these tests past
//! nextest's 60-second limit: the drop-order scan builds about 160
//! sessions, the narrowing test about 400.
//!
//! In `status_row_layout.rs`, `the_status_row_fixtures_do_not_index_the_checkout`
//! checks these dependencies, and
//! `twenty_live_status_row_sessions_take_seconds_not_minutes` checks the
//! cost of a whole live session.

use std::sync::Arc;

use ah_tui::settings::Settings;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;

/// The autocomplete dependencies of one status-row test viewer or Agent
/// Activity model, with `settings`.
pub fn viewer_dependencies(settings: Settings) -> Arc<AutocompleteDependencies> {
    Arc::new(AutocompleteDependencies::without_repository(settings))
}
