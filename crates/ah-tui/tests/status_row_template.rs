// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row as a user-configurable template of named widgets
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, § Configuration,
//! § Layout, § "When the row is too narrow").
//!
//! Each test configures `[tui.status-bar]` as the user file would (read
//! through `ah_tui::settings::status_bar_layout`), renders the session viewer
//! through its real renderers into a `TestBackend` and asserts the exact
//! status row: custom order, the spacer, omitted widgets, an unknown name
//! (the default template and a notice naming it), a duplicate name, a
//! drop-order override at 80 and 120 columns, and that the default templates
//! still render the rows they rendered before templates existed.
//!
//! Nothing is mocked. The stand-ins are the terminal (a `TestBackend`
//! instead of a TTY) and the contributed widget of the drop-order tests,
//! whose content is applied to the real `ContributedWidgets` model as the
//! plugin host's messages would be; the plugin host itself is exercised by
//! `status_row_contributed_widgets.rs`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_plugin_protocol::messages::{SlotForm, SlotUpsertParams};
use ah_plugin_protocol::relay::{HostPlugin, HostStatePayload};
use ah_recorder::TerminalState;
use ah_rest_api_contract::types::SessionSnapshotFootprint;
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::agent_session_view::render_agent_session;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view::status_bar::{
    Gutter, GutterSetting, StatusBarLayout, StatusView, TEMPLATE_NOTICE_DURATION,
};
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_breakdown::CostSegment;
use ah_tui::view_model::contributed_widgets::ContributedWidgets;
use ah_tui::view_model::session_viewer_model::{
    LiveStatusRow, SessionViewerMode, SessionViewerMouseAction, SessionViewerViewModel,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

const MIB: u64 = 1024 * 1024;
const HEIGHT: u16 = 12;

const HALTS: &str = "3 halts prevented";
const HALTS_SHORT: &str = "3 halts";
const CHANGES: &str = "5 changes recorded \u{00B7} 412 MB";
const CHANGES_SHORTEST: &str = "5 changes";
const COST: &str = "$3.12";
const RATE: &str = "$4.20/h";
const CONTEXT: &str = "45% ctx";
const SWITCH: &str = "F4 Switch to AH TUI";
const SWITCH_SHORT: &str = "AH TUI";
const CAPTION: &str = "Ctrl+6 then key";
const DOT: &str = " \u{2022} ";

/// The `[tui.status-bar]` table of a user file, read as the viewer reads it.
fn layout(table: &str) -> StatusBarLayout {
    let user: toml::Value = toml::from_str(&format!("[tui.status-bar]\n{table}\n")).unwrap();
    ah_tui::settings::status_bar_layout(&user)
}

/// A native view model of `mode` at `width` with 3 halts, 5 changes of 412
/// MB, `$3.12` at `$4.20/h`, `45% ctx`, a gutter of 1 and `layout`; the
/// post-record viewer's switch affordance, or the live recorder's caption.
fn native(mode: SessionViewerMode, width: u16, layout: StatusBarLayout) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let settings = ah_tui::settings::Settings::default();
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings,
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "template",
        None,
        &Theme::default(),
    );
    let terminal = TerminalState::new_with_scrollback(HEIGHT, width, 1_000);
    let live = mode == SessionViewerMode::LiveRecording;
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal)),
        width,
        HEIGHT,
        deps,
        mode,
        Theme::default(),
    );
    vm.set_halts_prevented(3);
    vm.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: 412 * MIB,
        total_reclaimable_bytes: 0,
        reclaimable_reportable: true,
    });
    vm.set_footer_cost(Some(CostSegment {
        approximate: false,
        total: COST.to_string(),
        rate: RATE.to_string(),
    }));
    vm.set_footer_context_percent(Some(45));
    vm.set_status_row_gutter_setting(GutterSetting::Fixed(Gutter::both(1)));
    if live {
        // The live recorder's switch, by its post-leader key (SVSB-AREQ1).
        vm.show_switch_affordance = true;
        vm.switch_affordance_label = LIVE_SWITCH.to_string();
        vm.switch_affordance_short = SWITCH_SHORT.to_string();
        vm.switch_after_leader = true;
        vm.live_status = Some(LiveStatusRow::default());
        vm.status_shortcuts = ah_tui::live_keys::live_status_shortcuts(
            &ah_tui::settings::Settings::default().keymap(),
            ah_tui::live_keys::LeaderForm::Plain,
            None,
        );
    } else {
        vm.show_switch_affordance = true;
        vm.switch_affordance_label = SWITCH.to_string();
        vm.switch_affordance_short = SWITCH_SHORT.to_string();
    }
    vm.set_status_bar_layout(layout);
    vm
}

/// The status row of `vm` at `width`, untrimmed, and its hit zones.
fn row(
    vm: &mut SessionViewerViewModel,
    width: u16,
) -> (
    String,
    Vec<(SessionViewerMouseAction, ratatui::layout::Rect)>,
) {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, vm, &mut hits, &Theme::default()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let y = HEIGHT - 1;
    let text = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
    let zones = hits
        .zones()
        .iter()
        .filter(|zone| zone.rect.y == y)
        .map(|zone| (zone.action.clone(), zone.rect))
        .collect();
    (text, zones)
}

/// A row of `width` columns: `left` after the gutter, `right` before it.
fn laid_out(width: u16, left: &str, right: &str) -> String {
    let fill = usize::from(width) - 2 - left.width() - right.width();
    format!(" {left}{}{right} ", " ".repeat(fill))
}

/// A row of `width` columns in three groups (SVSB-AREQ14): `left` after the
/// gutter, `right` before it, `centre` centred in the free room between them.
fn laid_out3(width: u16, left: &str, centre: &str, right: &str) -> String {
    let free = usize::from(width) - 2 - left.width() - centre.width() - right.width();
    let before = free / 2;
    format!(
        " {left}{}{centre}{}{right} ",
        " ".repeat(before),
        " ".repeat(free - before)
    )
}

/// `? All shortcuts`, the post-record viewer's global shortcut, and the live
/// recorder's New conversation and All shortcuts by their post-leader keys
/// (SVSB-AREQ14).
const HELP: &str = "? All shortcuts";
const LIVE_SHORTCUTS: &str = "Ctrl+N New conversation \u{2022} ? All shortcuts";
/// The live recorder's switch affordance by its post-leader key (SVSB-AREQ1).
const LIVE_SWITCH: &str = "t Switch to AH TUI";

fn post_record_row(table: &str, width: u16) -> String {
    row(
        &mut native(SessionViewerMode::SessionReview, width, layout(table)),
        width,
    )
    .0
}

/// The default templates render the three groups of SVSB-AREQ14: the
/// global shortcuts left, every built-in indicator centred in the WebUI's
/// order (spend, context, halts prevented, changes recorded), the
/// contextual shortcuts right, in the post-record viewer at 120 columns and
/// the live recorder at 140.
#[test]
fn the_default_templates_render_the_rows_they_always_did() {
    let centre = [COST, RATE, CONTEXT, HALTS, CHANGES].join(DOT);
    assert_eq!(
        post_record_row("", 120),
        laid_out3(120, HELP, &centre, SWITCH)
    );
    let mut live = native(
        SessionViewerMode::LiveRecording,
        160,
        StatusBarLayout::default(),
    );
    assert_eq!(
        row(&mut live, 160).0,
        laid_out3(
            160,
            LIVE_SHORTCUTS,
            &centre,
            &format!("{LIVE_SWITCH}  {CAPTION}")
        )
    );
}

/// The template's order is the row's order, on both sides of the spacer.
#[test]
fn a_template_orders_the_widgets() {
    assert_eq!(
        post_record_row(
            "template = \"{cost-rate} {cost} {halts} {spacer} {switch} {context}\"",
            120
        ),
        laid_out(
            120,
            &[RATE, COST, HALTS].join(DOT),
            &format!("{SWITCH}  {CONTEXT}")
        )
    );
}

/// Widgets before `{spacer}` are the left group, those after it are
/// right-aligned; without a spacer every widget is in the left group, and a
/// leading spacer right-aligns them all.
#[test]
fn the_spacer_splits_the_groups() {
    assert_eq!(
        post_record_row("template = \"{halts} {cost} {context}\"", 120),
        laid_out(120, &[HALTS, COST, CONTEXT].join(DOT), "")
    );
    assert_eq!(
        post_record_row("template = \"{spacer} {halts} {cost} {context}\"", 120),
        laid_out(120, "", &[HALTS, COST, CONTEXT].join(DOT))
    );
}

/// A template shows only the widgets it names: `{cost} {spacer} {context}`
/// renders exactly those two (the spec's observation), and a widget that
/// means nothing in the view (`leader` outside the live recorder) is shown
/// nowhere and is not an error.
#[test]
fn a_template_omits_the_widgets_it_does_not_name() {
    assert_eq!(
        post_record_row("template = \"{cost} {spacer} {context}\"", 120),
        laid_out(120, COST, CONTEXT)
    );
    assert_eq!(
        post_record_row(
            "template = \"{cost} {leader} {runway} {spacer} {context}\"",
            120
        ),
        laid_out(120, COST, CONTEXT)
    );
}

/// A widget named twice is shown once, at its first place.
#[test]
fn a_widget_named_twice_is_shown_once_at_its_first_place() {
    assert_eq!(
        post_record_row(
            "template = \"{cost} {halts} {cost} {spacer} {context} {halts}\"",
            120
        ),
        laid_out(120, &[COST, HALTS].join(DOT), CONTEXT)
    );
}

/// The per-view key wins over `template`, in its view only.
#[test]
fn the_per_view_template_wins_over_the_shared_one() {
    let table = "template = \"{halts} {spacer} {context}\"\n\
                 template-post-record = \"{cost} {spacer} {switch}\"";
    assert_eq!(post_record_row(table, 120), laid_out(120, COST, SWITCH));
    let mut live = native(SessionViewerMode::LiveRecording, 120, layout(table));
    assert_eq!(row(&mut live, 120).0, laid_out(120, HALTS, CONTEXT));
}

/// Negative control: a template naming an unknown widget renders the
/// view's default template, and the notice in the relay notice's place
/// names the key and the widget. A contributed name no enabled plugin
/// declares is unknown too (no plugin host here).
#[test]
fn an_unknown_widget_rejects_the_template_and_names_it() {
    for (table, notice) in [
        (
            "template = \"{cost} {bogus} {spacer} {context}\"",
            "tui.status-bar.template rejected: unknown widget `{bogus}`",
        ),
        (
            "template-post-record = \"{cost} {repo-stats.ci} {spacer} {context}\"",
            "tui.status-bar.template-post-record rejected: unknown widget `{repo-stats.ci}`",
        ),
    ] {
        let row = post_record_row(table, 200);
        let prefix = format!(" \u{26a0} {notice}");
        assert!(row.starts_with(&prefix), "{row:?}");
        // The rest of the row is the default template's, laid out in the
        // room the notice leaves (each side keeps its gutter).
        let rest = &row[prefix.len()..];
        let centre = [COST, RATE, CONTEXT, HALTS, CHANGES].join(DOT);
        assert_eq!(
            rest,
            laid_out3(rest.width() as u16, HELP, &centre, SWITCH),
            "{row:?}"
        );
    }
}

/// The rejection is said once: the notice lasts its duration and is not
/// repeated for the same template, while a different rejection is said
/// again.
#[test]
fn a_rejected_template_is_said_once() {
    let vm = native(
        SessionViewerMode::SessionReview,
        120,
        layout("template = \"{bogus}\""),
    );
    let none = ContributedWidgets::default();
    let t0 = Instant::now();
    let state = vm.status_template();
    assert!(state.resolve(StatusView::PostRecord, &none, t0).1.is_some());
    let later = t0 + TEMPLATE_NOTICE_DURATION - Duration::from_millis(1);
    assert!(state.resolve(StatusView::PostRecord, &none, later).1.is_some());
    let expired = t0 + TEMPLATE_NOTICE_DURATION;
    let (template, notice) = state.resolve(StatusView::PostRecord, &none, expired);
    assert_eq!(notice, None, "said once");
    assert_eq!(
        template,
        ah_tui::view::status_bar::StatusTemplate::default_for(StatusView::PostRecord)
    );
    // The live recorder's template is another rejection (another key).
    assert!(
        native(
            SessionViewerMode::SessionReview,
            120,
            layout("template = \"{bogus}\"\ntemplate-native-live = \"{zap}\""),
        )
        .status_template()
        .resolve(StatusView::NativeLive, &none, expired)
        .1
        .is_some()
    );
}

/// The Agent Activity view takes its own key too.
#[test]
fn the_activity_view_lays_out_its_template() {
    let settings = ah_tui::settings::Settings::default();
    let mut vm =
        AgentSessionViewModel::new("template", Vec::new(), 20, settings, None, Theme::default());
    vm.set_show_switch_affordance(true);
    vm.set_switch_affordance_label(SWITCH);
    vm.set_switch_affordance_short(SWITCH_SHORT);
    vm.set_halts_prevented(3);
    vm.set_status_bar_layout(layout(
        "template = \"{halts} {spacer} {switch}\"\ntemplate-activity = \"{switch} {spacer} {halts}\"",
    ));
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|f| render_agent_session(f, &vm, &Theme::default(), None))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = (0..100).map(|x| buffer[(x, 19)].symbol()).collect();
    assert_eq!(text, laid_out(100, SWITCH, HALTS));
}

// ---------------------------------------------------------------------------
// The drop order (§ "When the row is too narrow", `tui.status-bar.drop-order`)
// ---------------------------------------------------------------------------

/// A contributed widget's forms: 90, 23 and 3 columns.
const DEPLOY_SHORT: &str = "deploy 42: prod waiting";
fn deploy_long() -> String {
    let long = format!("deploy 42 {}", "abcdefghij".repeat(8));
    assert_eq!(long.width(), 90);
    long
}

/// The template of the drop-order tests: every built-in of the post-record
/// viewer and a contributed widget.
const DEPLOY_TEMPLATE: &str =
    "template = \"{halts} {changes} {cost} {cost-rate} {ops.deploy} {spacer} {context} {switch}\"";

fn with_deploy_widget(vm: &mut SessionViewerViewModel) {
    let mut widgets = ContributedWidgets::connected();
    widgets.apply_host_state(&HostStatePayload {
        up: true,
        plugins: vec![HostPlugin {
            id: "ops".to_string(),
            status_bar_widgets: vec!["deploy".to_string()],
            panel_titles: Default::default(),
        }],
    });
    let form = |text: &str| SlotForm {
        text: text.to_string(),
        style: None,
        extra: Default::default(),
    };
    assert!(widgets.apply_upsert(
        &SlotUpsertParams {
            contribution_id: "ops:deploy".to_string(),
            viewer: None,
            visible: true,
            forms: vec![form(&deploy_long()), form(DEPLOY_SHORT), form("d42")],
            action: None,
            extra: Default::default(),
        },
        Instant::now(),
    ));
    vm.set_contributed_widgets(widgets);
}

fn deploy_row(table: &str, width: u16) -> String {
    let mut vm = native(SessionViewerMode::SessionReview, width, layout(table));
    with_deploy_widget(&mut vm);
    row(&mut vm, width).0
}

/// Without a drop order, at 120 columns the row first takes steps 1 to 5
/// (the switch's short form, the compact halts and changes, the changes
/// without their size), then the contributed widget its shorter form
/// (step 6); at 82 the same row fits. With `drop-order = ["cost-rate",
/// "ops.deploy", "cost"]` the widgets it does not list go first, in the
/// default order (SVSB-AREQ14: the shortcuts by tier, then the indicators):
/// at 120 the switch affordance, the changes and the halts drop and the
/// widget keeps its full form; at 80 `N% ctx` and the spending rate (the
/// first listed) drop too, then the widget shortens.
#[test]
fn a_drop_order_override_at_80_and_120_columns() {
    let default_row = |width| {
        laid_out(
            width,
            &[HALTS_SHORT, CHANGES_SHORTEST, COST, RATE, DEPLOY_SHORT].join(DOT),
            &format!("{CONTEXT}  {SWITCH_SHORT}"),
        )
    };
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 120), default_row(120));
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 82), default_row(82));

    let table =
        format!("{DEPLOY_TEMPLATE}\ndrop-order = [\"cost-rate\", \"ops.deploy\", \"cost\"]");
    assert_eq!(
        deploy_row(&table, 120),
        laid_out(120, &[COST, RATE, &deploy_long()].join(DOT), CONTEXT),
        "the switch, the changes and the halts, unlisted, drop first; the widget keeps its form"
    );
    assert_eq!(
        deploy_row(&table, 80),
        laid_out(80, &[COST, DEPLOY_SHORT].join(DOT), ""),
        "then `N% ctx` and the spending rate, the first listed; then the widget shortens"
    );
    // At the full width nothing gives up its space, with or without it.
    let full = laid_out(
        200,
        &[HALTS, CHANGES, COST, RATE, &deploy_long()].join(DOT),
        &format!("{CONTEXT}  {SWITCH}"),
    );
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 200), full);
    assert_eq!(deploy_row(&table, 200), full);
}

// ---------------------------------------------------------------------------
// The tiers (SVSB-AREQ14, `tui.status-bar.tiers`)
// ---------------------------------------------------------------------------

const BELL: &str = "\u{1f514} 3";
const NEXT: &str = "Alt+] Next in inbox";
const NEW: &str = "Ctrl+N New conversation";
const CAPTION_SHORT: &str = "Ctrl+6 \u{2026}";
const CHANGES_COMPACT_NO_DISK: &str = "5 changes";

/// The live recorder's row at `width` with an inbox of 3 and `table`, as the
/// cells show it: the bell's second cell is a blank.
fn live_row_with_inbox(table: &str, width: u16) -> String {
    let mut vm = native(SessionViewerMode::LiveRecording, width, layout(table));
    vm.status_shortcuts = ah_tui::live_keys::live_status_shortcuts(
        &ah_tui::settings::Settings::default().keymap(),
        ah_tui::live_keys::LeaderForm::Plain,
        Some(3),
    );
    row(&mut vm, width).0
}

/// [`laid_out3`] as the cells show it: the bell is two columns wide, its
/// second cell a blank symbol of its own.
fn cells3(width: u16, left: &[&str], centre: &[&str], right: &str) -> String {
    laid_out3(width, &left.join(DOT), &centre.join(DOT), right).replace('\u{1f514}', "\u{1f514} ")
}

/// Each tier in its turn, the default tiers (SVSB-AREQ14): at 200 columns
/// the three groups are whole; at 120 the labels have shortened and New
/// conversation (tier 3) has dropped; at 80 the switch and All shortcuts
/// (tier 2, contextual first) have dropped too, and the caption with them,
/// the last leader command gone. The
/// tier-1 shortcuts (the bell, Next in inbox) and every indicator stay; the
/// indicators are centred in the free room at each width.
#[test]
fn each_tier_drops_in_its_turn_at_80_120_and_200_columns() {
    let centre_full = [COST, RATE, CONTEXT, HALTS, CHANGES];
    let centre_compact = [COST, RATE, CONTEXT, HALTS_SHORT, CHANGES_COMPACT_NO_DISK];
    assert_eq!(
        live_row_with_inbox("", 200),
        cells3(
            200,
            &[BELL, NEXT, NEW, HELP],
            &centre_full,
            &format!("{LIVE_SWITCH}  {CAPTION}")
        ),
        "tiers 1, 2 and 3"
    );
    assert_eq!(
        live_row_with_inbox("", 120),
        cells3(
            120,
            &[BELL, NEXT, HELP],
            &centre_compact,
            &format!("AH TUI  {CAPTION_SHORT}")
        ),
        "tier 3 dropped"
    );
    assert_eq!(
        live_row_with_inbox("", 80),
        cells3(80, &[BELL, NEXT], &centre_compact, ""),
        "tiers 3 and 2 dropped, the caption with the last leader command"
    );
}

/// `tiers = { help = 3, new = 2 }` swaps the two: at 120 All shortcuts
/// drops (then the switch, tier 2 contextual) and New conversation stays; at
/// 80 both are gone as by default, and at 200 nothing drops.
#[test]
fn a_tier_override_changes_which_shortcut_drops_first() {
    let table = "tiers = { help = 3, new = 2 }";
    let centre_compact = [COST, RATE, CONTEXT, HALTS_SHORT, CHANGES_COMPACT_NO_DISK];
    assert_eq!(
        live_row_with_inbox(table, 200),
        cells3(
            200,
            &[BELL, NEXT, NEW, HELP],
            &[COST, RATE, CONTEXT, HALTS, CHANGES],
            &format!("{LIVE_SWITCH}  {CAPTION}")
        )
    );
    assert_eq!(
        live_row_with_inbox(table, 120),
        cells3(120, &[BELL, NEXT, NEW], &centre_compact, CAPTION_SHORT),
        "All shortcuts, now tier 3, drops before New conversation"
    );
    assert_eq!(
        live_row_with_inbox(table, 80),
        cells3(80, &[BELL, NEXT], &centre_compact, "")
    );
}

/// `drop-order` wins over the tiers for the widgets it lists: with
/// `drop-order = ["help"]` All shortcuts drops after every unlisted widget,
/// so at 80 columns the spending rate, the changes and the halts go before
/// it, and the caption stays with it.
#[test]
fn the_drop_order_wins_over_the_tiers() {
    let table = "tiers = { help = 3 }\ndrop-order = [\"help\"]";
    assert_eq!(
        live_row_with_inbox(table, 80),
        cells3(80, &[BELL, NEXT, HELP], &[COST, CONTEXT], CAPTION_SHORT)
    );
}

/// The tiers are read from the user file; an entry that names no shortcut
/// widget or is not 1 to 3 is left out (`ah config` reports it).
#[test]
fn the_tiers_are_read_from_the_user_file() {
    let layout = layout("tiers = { tools = 2, help = 3, cost = 1, next = 7, \"ops.deploy\" = 3 }");
    let tiers = layout.tiers.expect("tiers");
    assert_eq!(
        tiers.into_iter().collect::<Vec<_>>(),
        [
            ("help".to_string(), 3),
            ("ops.deploy".to_string(), 3),
            ("tools".to_string(), 2)
        ]
    );
}
