// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot (ratatui `TestBackend`) for the Analytics screen
//! (Session-Analytics M5). Verifies that the Analytics screen renders the
//! session / project / global metric views — prevented halts, agent wait time,
//! CPU/IO ratio, models, tokens, snapshots + disk footprint, session activity,
//! and the context-size heatmap bucketed by agent role.

use ah_analytics::rollup::{ProjectMembership, roll_up};
use ah_analytics::{AnalyticsStore, Metric, SamplePoint, Scope, SnapshotFootprintInput};
use ah_tui::theme::Theme;
use ah_tui::view::analytics_view::render_analytics_screen;
use ah_tui::view_model::analytics_model::{AnalyticsScopeTier, AnalyticsViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 40;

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

fn rolled_store() -> AnalyticsStore {
    let mut store = AnalyticsStore::new();
    let s1 = Scope::Session("s1".into());
    store.add_counter(
        s1.clone(),
        Metric::PreventedHalt,
        "leaf=proxy.rate_limit",
        2,
    );
    store.add_counter(
        s1.clone(),
        Metric::PreventedHalt,
        "leaf=manager.continue",
        1,
    );
    store.add_counter(s1.clone(), Metric::Tokens, "input", 500);
    store.add_counter(s1.clone(), Metric::Tokens, "output", 120);
    store.add_counter(s1.clone(), Metric::ModelRequests, "model=claude-opus", 3);
    store.add_counter(s1.clone(), Metric::NonIdleMs, "", 20_000);
    store.add_sample(SamplePoint {
        scope: s1.clone(),
        metric: Metric::AgentWaitMs,
        bucket: "category=model".into(),
        timestamp: 1,
        value: 1500.0,
    });
    store.add_sample(SamplePoint {
        scope: s1.clone(),
        metric: Metric::CpuTimeUs,
        bucket: "command=agent".into(),
        timestamp: 1,
        value: 4000.0,
    });
    store.add_sample(SamplePoint {
        scope: s1.clone(),
        metric: Metric::IoBytes,
        bucket: "command=agent".into(),
        timestamp: 1,
        value: 2000.0,
    });
    store.add_sample(SamplePoint {
        scope: s1,
        metric: Metric::TurnMs,
        bucket: String::new(),
        timestamp: 1,
        value: 3000.0,
    });
    store.add_counter(Scope::Session("s2".into()), Metric::Tokens, "input", 300);
    occupancy(&mut store, "s1", "implementation", 10, 0.2);
    occupancy(&mut store, "s1", "implementation", 350, 0.5);
    occupancy(&mut store, "s2", "research", 10, 0.6);
    occupancy(&mut store, "s2", "research", 350, 0.8);
    roll_up(&store, &membership())
}

fn view_model() -> AnalyticsViewModel {
    AnalyticsViewModel::from_rollup(
        &rolled_store(),
        Some("s1".into()),
        Some("proj-a".into()),
        SnapshotFootprintInput {
            snapshot_count: 5,
            total_nominal_bytes: 412 * 1024 * 1024,
            total_reclaimable_bytes: 268 * 1024 * 1024,
        },
    )
}

fn render(vm: &mut AnalyticsViewModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    let area = ratatui::layout::Rect::new(0, 0, WIDTH, HEIGHT);
    terminal
        .draw(|f| render_analytics_screen(f, vm, area, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..HEIGHT {
        let mut line = String::new();
        for x in 0..WIDTH {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn snapshot_tui_analytics_screen_session() {
    let mut vm = view_model();
    assert_eq!(vm.selected_tier(), AnalyticsScopeTier::Session);
    insta::assert_snapshot!("analytics_screen_session", buffer_text(&render(&mut vm)));
}

#[test]
fn snapshot_tui_analytics_screen_project() {
    let mut vm = view_model();
    vm.select_tier(AnalyticsScopeTier::Project);
    insta::assert_snapshot!("analytics_screen_project", buffer_text(&render(&mut vm)));
}

#[test]
fn snapshot_tui_analytics_screen_global() {
    let mut vm = view_model();
    vm.select_tier(AnalyticsScopeTier::Global);
    insta::assert_snapshot!("analytics_screen_global", buffer_text(&render(&mut vm)));
}
