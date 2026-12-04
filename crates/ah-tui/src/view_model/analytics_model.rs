// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Analytics screen ViewModel (Session-Analytics **M5**).
//!
//! Holds the derived [`AnalyticsView`] for each of the three aggregation tiers
//! (session / project / global) plus the currently-selected scope, and exposes
//! the render-ready state the Analytics [`crate::view::analytics_view`] draws.
//!
//! The views are derived from **rolled-up** data via
//! [`ah_analytics::build_view`], so this ViewModel and its WebUI twin
//! (`webui/shared/src/viewmodel/analytics-view-vm.ts`) compute the same
//! series/heatmap buckets. Reachable from the dashboard header (per
//! `specs/TUI-PRD.md`) and as the destination of the SA-M3
//! `SessionViewerNavIntent::OpenAnalyticsForSession` deep-link.

use ah_analytics::{AnalyticsStore, AnalyticsView, Scope, SnapshotFootprintInput, build_view};

/// The aggregation tier the Analytics screen is currently showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsScopeTier {
    /// A single session.
    Session,
    /// All sessions in a project.
    Project,
    /// Installation-wide.
    Global,
}

impl AnalyticsScopeTier {
    /// The stable discriminator string.
    pub fn as_str(self) -> &'static str {
        match self {
            AnalyticsScopeTier::Session => "session",
            AnalyticsScopeTier::Project => "project",
            AnalyticsScopeTier::Global => "global",
        }
    }

    /// The human-facing tab label.
    pub fn label(self) -> &'static str {
        match self {
            AnalyticsScopeTier::Session => "Session",
            AnalyticsScopeTier::Project => "Project",
            AnalyticsScopeTier::Global => "Global",
        }
    }
}

/// One selectable scope tab and its derived view.
#[derive(Debug, Clone)]
struct ScopeEntry {
    tier: AnalyticsScopeTier,
    view: AnalyticsView,
}

/// The Analytics screen ViewModel.
#[derive(Debug, Clone)]
pub struct AnalyticsViewModel {
    scopes: Vec<ScopeEntry>,
    selected: usize,
    /// The focused session id (from the deep-link), for the title/header.
    session_id: Option<String>,
    /// The experimental Plugin Framework surface (X7c): the live panel container
    /// composited into the screen's plugin `Rect` plus a status-bar slot.
    /// Present **only** when `experimental.plugins` is on; `None` on the default
    /// product so the Analytics screen renders exactly as today with the flag off.
    plugin_surface: Option<crate::view::plugin_panel::AnalyticsPluginSurface>,
}

impl AnalyticsViewModel {
    /// Build the ViewModel from a **rolled-up** store, deriving a view for each
    /// available tier. `session_id` / `project_id` scope the session and project
    /// tabs; a tab is only added when its scope key is provided (the global tab
    /// is always present).
    pub fn from_rollup(
        store: &AnalyticsStore,
        session_id: Option<String>,
        project_id: Option<String>,
        footprint: SnapshotFootprintInput,
    ) -> Self {
        let mut scopes = Vec::new();
        if let Some(sid) = &session_id {
            scopes.push(ScopeEntry {
                tier: AnalyticsScopeTier::Session,
                view: build_view(store, &Scope::Session(sid.clone()), footprint),
            });
        }
        if let Some(pid) = &project_id {
            scopes.push(ScopeEntry {
                tier: AnalyticsScopeTier::Project,
                // Project footprint is the aggregate across sessions; the caller
                // passes the session-tier footprint for the session tab and the
                // rolled-up store carries the project counters/samples.
                view: build_view(store, &Scope::Project(pid.clone()), footprint),
            });
        }
        scopes.push(ScopeEntry {
            tier: AnalyticsScopeTier::Global,
            view: build_view(store, &Scope::Global, footprint),
        });
        Self {
            scopes,
            selected: 0,
            session_id,
            plugin_surface: None,
        }
    }

    /// The focused session id (from the deep-link), if any.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Attach the experimental Plugin Framework surface (X7c). Call sites do this
    /// **only** behind `experimental.plugins`; the default product never attaches
    /// a surface, so the flag-off screen is unchanged.
    pub fn attach_plugin_surface(
        &mut self,
        surface: crate::view::plugin_panel::AnalyticsPluginSurface,
    ) {
        self.plugin_surface = Some(surface);
    }

    /// The attached plugin surface, if `experimental.plugins` is on.
    pub fn plugin_surface(&self) -> Option<&crate::view::plugin_panel::AnalyticsPluginSurface> {
        self.plugin_surface.as_ref()
    }

    /// Mutable access to the attached plugin surface (render-time reposition +
    /// live-frame updates).
    pub fn plugin_surface_mut(
        &mut self,
    ) -> Option<&mut crate::view::plugin_panel::AnalyticsPluginSurface> {
        self.plugin_surface.as_mut()
    }

    /// Whether the experimental plugin panel container is active on this screen.
    pub fn plugins_enabled(&self) -> bool {
        self.plugin_surface.is_some()
    }

    /// The tiers available as tabs, in display order.
    pub fn tiers(&self) -> Vec<AnalyticsScopeTier> {
        self.scopes.iter().map(|s| s.tier).collect()
    }

    /// The currently-selected tier.
    pub fn selected_tier(&self) -> AnalyticsScopeTier {
        self.scopes
            .get(self.selected)
            .map(|s| s.tier)
            .unwrap_or(AnalyticsScopeTier::Global)
    }

    /// Index of the selected tab (for tab-strip rendering).
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// The derived view for the selected tier.
    pub fn current_view(&self) -> &AnalyticsView {
        // `scopes` always contains at least the global tier, so index 0 (the
        // clamp target) is always valid.
        let idx = self.selected.min(self.scopes.len().saturating_sub(1));
        &self.scopes[idx].view
    }

    /// The view for a specific tier, if that tab exists.
    pub fn view_for(&self, tier: AnalyticsScopeTier) -> Option<&AnalyticsView> {
        self.scopes.iter().find(|s| s.tier == tier).map(|s| &s.view)
    }

    /// Select a tier directly (no-op if the tab is absent).
    pub fn select_tier(&mut self, tier: AnalyticsScopeTier) {
        if let Some(idx) = self.scopes.iter().position(|s| s.tier == tier) {
            self.selected = idx;
        }
    }

    /// Advance the selection to the next tab (wraps).
    pub fn select_next(&mut self) {
        if !self.scopes.is_empty() {
            self.selected = (self.selected + 1) % self.scopes.len();
        }
    }

    /// Move the selection to the previous tab (wraps).
    pub fn select_prev(&mut self) {
        if !self.scopes.is_empty() {
            self.selected = (self.selected + self.scopes.len() - 1) % self.scopes.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_analytics::rollup::{ProjectMembership, roll_up};
    use ah_analytics::{Metric, SamplePoint};

    fn membership() -> ProjectMembership {
        let mut m = ProjectMembership::new();
        m.insert("s1".into(), Some("proj-a".into()));
        m.insert("s2".into(), Some("proj-a".into()));
        m
    }

    fn occupancy(store: &mut AnalyticsStore, session: &str, role: &str, ts: u64, occ: f64) {
        store.add_sample(SamplePoint {
            scope: Scope::Session(session.into()),
            metric: Metric::ContextOccupancy,
            bucket: format!("role={role};project=proj-a"),
            timestamp: ts,
            value: occ,
        });
    }

    fn seeded_rollup() -> AnalyticsStore {
        let mut store = AnalyticsStore::new();
        let s1 = Scope::Session("s1".into());
        store.add_counter(
            s1.clone(),
            Metric::PreventedHalt,
            "leaf=proxy.rate_limit",
            2,
        );
        store.add_counter(s1.clone(), Metric::Tokens, "input", 500);
        store.add_counter(Scope::Session("s2".into()), Metric::Tokens, "input", 300);
        occupancy(&mut store, "s1", "implementation", 10, 0.2);
        occupancy(&mut store, "s2", "research", 10, 0.6);
        occupancy(&mut store, "s2", "research", 350, 0.8);
        roll_up(&store, &membership())
    }

    #[test]
    fn test_analytics_views_viewmodel_session_project_global() {
        let store = seeded_rollup();
        let footprint = SnapshotFootprintInput {
            snapshot_count: 4,
            total_nominal_bytes: 4096,
            total_reclaimable_bytes: 1024,
        };
        let mut vm = AnalyticsViewModel::from_rollup(
            &store,
            Some("s1".into()),
            Some("proj-a".into()),
            footprint,
        );

        // All three tabs available; session tab selected first.
        assert_eq!(
            vm.tiers(),
            vec![
                AnalyticsScopeTier::Session,
                AnalyticsScopeTier::Project,
                AnalyticsScopeTier::Global,
            ]
        );
        assert_eq!(vm.selected_tier(), AnalyticsScopeTier::Session);

        // Session view: derived counters for s1 only.
        let session_view = vm.current_view();
        assert_eq!(session_view.prevented_halts.total, 2);
        assert_eq!(session_view.tokens.input, 500);
        assert_eq!(session_view.snapshots.snapshot_count, 4);

        // Project view: rolled-up tokens (s1 + s2) and the role × time heatmap.
        vm.select_tier(AnalyticsScopeTier::Project);
        let project_view = vm.current_view();
        assert_eq!(project_view.tokens.input, 800);
        assert_eq!(
            project_view.context_heatmap.roles,
            vec!["implementation".to_string(), "research".to_string()]
        );
        // research has two time buckets (ts 10 & 350) at the 300s default width.
        let research_cells: Vec<_> =
            project_view.context_heatmap.cells_for_role("research").collect();
        assert_eq!(research_cells.len(), 2);

        // Global view: installation-wide token sum.
        vm.select_tier(AnalyticsScopeTier::Global);
        assert_eq!(vm.current_view().tokens.input, 800);

        // Tab cycling wraps.
        vm.select_next();
        assert_eq!(vm.selected_tier(), AnalyticsScopeTier::Session);
        vm.select_prev();
        assert_eq!(vm.selected_tier(), AnalyticsScopeTier::Global);
    }

    #[test]
    fn global_only_when_no_scope_ids() {
        let store = seeded_rollup();
        let vm =
            AnalyticsViewModel::from_rollup(&store, None, None, SnapshotFootprintInput::default());
        assert_eq!(vm.tiers(), vec![AnalyticsScopeTier::Global]);
        assert_eq!(vm.selected_tier(), AnalyticsScopeTier::Global);
    }
}
