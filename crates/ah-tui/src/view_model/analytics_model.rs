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

use ah_analytics::{
    AnalyticsStore, AnalyticsView, LabeledCount, PreventedHaltsSection, Scope,
    SnapshotFootprintInput, build_view,
};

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
    /// Whether the snapshot footprint's reclaimable bytes are known. A host
    /// that draws the session view itself ([`Self::for_session`]) does not
    /// ask the snapshot store, so the screen says `reclaimable unknown`
    /// rather than a made-up `0 MB`.
    reclaimable_known: bool,
    /// Drawn in place of the metric sections when the host has nothing to
    /// show them from ([`Self::without_session_events`]).
    notice: Option<&'static str>,
}

/// The line a session host's Analytics screen shows when the host is given
/// none of the session's events (`specs/Session-Viewer-Status-Bar.md`
/// § "Open analytics in the recorder and the viewers").
pub const NO_SESSION_EVENTS_NOTICE: &str =
    "This viewer is not given the session's events, so it has no analytics to show.";

/// What a key did to an Analytics screen a session host draws over its view
/// ([`AnalyticsViewModel::handle_overlay_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsOverlayKey {
    /// `Esc`: the host closes the screen and draws its view again.
    Close,
    /// Any other key: the screen took it (a tab switch, or nothing), and it
    /// reaches nothing under the screen.
    Taken,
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
            reclaimable_known: true,
            notice: None,
        }
    }

    /// The Session Analytics session view of a host that holds one session and
    /// no daemon: the live recorder, the post-record viewer and the `.ahr`
    /// replay viewer (`specs/Session-Viewer-Status-Bar.md` § "Open analytics in
    /// the recorder and the viewers").
    ///
    /// `fold` has observed the session's recorded events in order with the
    /// derivations `GET /api/v1/analytics` replays each session through
    /// ([`ah_analytics::SessionAnalyticsFold`]), so the two agree. The screen
    /// has the Session tab only: the host knows no other session, and a
    /// "global" tier would only repeat this one. `footprint` is what the
    /// host's changes segment shows; its reclaimable bytes are not known.
    pub fn for_session(
        fold: &ah_analytics::SessionAnalyticsFold,
        footprint: SnapshotFootprintInput,
    ) -> Self {
        let session_id = fold.session_id().to_string();
        let view = build_view(
            &fold.store(),
            &Scope::Session(session_id.clone()),
            footprint,
        );
        Self {
            scopes: vec![ScopeEntry {
                tier: AnalyticsScopeTier::Session,
                view,
            }],
            selected: 0,
            session_id: Some(session_id),
            plugin_surface: None,
            reclaimable_known: false,
            notice: None,
        }
    }

    /// The session view of a host given none of the session's events (a
    /// joined shared session, a follower of a recorder): the Session tab with
    /// [`NO_SESSION_EVENTS_NOTICE`] instead of zeros it cannot vouch for.
    pub fn without_session_events() -> Self {
        Self {
            scopes: vec![ScopeEntry {
                tier: AnalyticsScopeTier::Session,
                view: AnalyticsView::default(),
            }],
            selected: 0,
            session_id: None,
            plugin_surface: None,
            reclaimable_known: false,
            notice: Some(NO_SESSION_EVENTS_NOTICE),
        }
    }

    /// The line drawn in place of the metric sections, if any.
    pub fn notice(&self) -> Option<&'static str> {
        self.notice
    }

    /// Whether the snapshot footprint's reclaimable bytes are known (see
    /// [`Self::for_session`]).
    pub fn reclaimable_known(&self) -> bool {
        self.reclaimable_known
    }

    /// A key pressed while a session host draws this screen over its view:
    /// `Esc` closes it; Left/Right/Tab/BackTab switch tabs, as on the
    /// dashboard; every other key is taken and does nothing.
    pub fn handle_overlay_key(
        &mut self,
        code: ratatui::crossterm::event::KeyCode,
    ) -> AnalyticsOverlayKey {
        use ratatui::crossterm::event::KeyCode;
        match code {
            KeyCode::Esc => return AnalyticsOverlayKey::Close,
            KeyCode::Right | KeyCode::Tab => self.select_next(),
            KeyCode::Left | KeyCode::BackTab => self.select_prev(),
            _ => {}
        }
        AnalyticsOverlayKey::Taken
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

/// The "Halts prevented" breakdown rows the Analytics screen draws.
///
/// `specs/Prevented-Halts-Metric.md` § "Leaf counters and their names": every
/// surface shows a leaf under its one name from the leaf table in code
/// ([`ah_analytics::prevented_halts::leaf`]), so the rows list the table's
/// leaves in the table's order, by name. A key the table does not hold — a
/// legacy `kind=` row recorded before the counter was keyed by leaf, or a leaf
/// from a newer producer — follows them under its raw key, in key order (the
/// order [`PreventedHaltsSection::by_leaf`] already has). These are the rules
/// of the WebUI twin, `webui/shared/src/viewmodel/analytics-view-vm.ts`.
pub fn prevented_halt_rows(section: &PreventedHaltsSection) -> Vec<LabeledCount> {
    use ah_analytics::prevented_halts::leaf;

    let mut rows: Vec<&LabeledCount> = section.by_leaf.iter().collect();
    // A stable sort keeps the unknown keys (all ranked last) in key order.
    rows.sort_by_key(|row| leaf::order_of(&row.label).unwrap_or(usize::MAX));
    rows.into_iter()
        .map(|row| LabeledCount {
            label: leaf::name_of(&row.label).unwrap_or(&row.label).to_string(),
            value: row.value,
        })
        .collect()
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

    /// `specs/Prevented-Halts-Metric.md` § "Leaf counters and their names":
    /// the analytics view lists each leaf under its one name from
    /// `ah_analytics::prevented_halts::leaf`, in the table's order; a key the
    /// table does not hold (a legacy `kind=` row, a newer producer's leaf)
    /// follows under its raw key, sorted by key — the rules the WebUI twin
    /// (`webui/shared/src/viewmodel/analytics-view-vm.ts`) applies.
    #[test]
    fn prevented_halt_rows_show_leaf_names_in_table_order() {
        use ah_analytics::prevented_halts::leaf;

        let mut store = AnalyticsStore::new();
        let s1 = Scope::Session("s1".into());
        for (bucket, value) in [
            ("leaf=manager.continue", 1),
            ("leaf=zz.future_leaf", 5),
            ("kind=anti_halting", 4),
            ("leaf=proxy.rate_limit", 2),
            ("leaf=loop.dispatcher_restart", 3),
        ] {
            store.add_counter(s1.clone(), Metric::PreventedHalt, bucket, value);
        }
        let vm = AnalyticsViewModel::from_rollup(
            &store,
            Some("s1".into()),
            None,
            SnapshotFootprintInput::default(),
        );
        let rows = prevented_halt_rows(&vm.current_view().prevented_halts);

        let named = |key: &str, value: u64| LabeledCount {
            label: leaf::name_of(key).expect("a leaf of the table").to_string(),
            value,
        };
        let raw = |key: &str, value: u64| LabeledCount {
            label: key.to_string(),
            value,
        };
        assert_eq!(
            rows,
            vec![
                named(leaf::PROXY_RATE_LIMIT, 2),
                named(leaf::LOOP_DISPATCHER_RESTART, 3),
                named(leaf::MANAGER_CONTINUE, 1),
                raw("anti_halting", 4),
                raw("zz.future_leaf", 5),
            ]
        );
    }
}
