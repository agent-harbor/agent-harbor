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
//! (the default template and a notice naming it), a duplicate name, the
//! widgets' priorities (SVSB-AREQ15: the defaults, a user template's own,
//! equal priorities, and the retired `tiers` and `drop-order` keys ignored),
//! and that the default templates still render the rows they rendered before
//! templates existed.
//!
//! Nothing is mocked. The stand-ins are the terminal (a `TestBackend`
//! instead of a TTY) and the contributed widget of the narrowing test,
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
/// The leader caption: the `{leader}` widget and the default template's text
/// `then` after it (SVSB-AREQ20).
const CAPTION: &str = "Ctrl+6 then";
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
        mark: ah_llm_cost::session_cost::CostMark::None,
        total: COST.to_string(),
        rate: RATE.to_string(),
    }));
    vm.set_footer_context_percent(Some(45));
    vm.set_status_row_gutter_setting(GutterSetting::Fixed(Gutter::both(1)));
    if live {
        // The live recorder's switch: left out of the row (SVSB-AREQ4).
        vm.show_switch_affordance = true;
        vm.switch_affordance_label = "Tab Switch to AH TUI".to_string();
        vm.switch_affordance_short = SWITCH_SHORT.to_string();
        vm.switch_hidden_in_row = true;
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
const LIVE_SHORTCUTS: &str = "n New conversation \u{2022} ? All shortcuts";

fn post_record_row(table: &str, width: u16) -> String {
    row(
        &mut native(SessionViewerMode::SessionReview, width, layout(table)),
        width,
    )
    .0
}

/// The default templates render the layout of SVSB-AREQ14 (M16, the
/// operator's decision of 2026-12-02): the leader caption first in the live
/// recorder, the shortcuts after it on the left (the post-record viewer's
/// switch affordance docked after All shortcuts), every built-in indicator
/// at the right gutter in the WebUI's order (spend, context, halts
/// prevented, changes recorded), nothing centred; in the post-record viewer
/// at 120 columns and the live recorder at 160. A user template with two
/// spacers, such as the previous default, still centres its middle group.
#[test]
fn the_default_templates_render_the_m16_layout_and_two_spacers_still_centre() {
    let right = [COST, RATE, CONTEXT, HALTS, CHANGES].join(DOT);
    assert_eq!(
        post_record_row("", 120),
        laid_out(120, &format!("{HELP}  {SWITCH}"), &right)
    );
    let mut live = native(
        SessionViewerMode::LiveRecording,
        160,
        StatusBarLayout::default(),
    );
    assert_eq!(
        row(&mut live, 160).0,
        laid_out(160, &format!("{CAPTION} {LIVE_SHORTCUTS}"), &right)
    );
    let previous = "template = \"{help} {spacer} {model} {cost} {cost-rate} {context} {halts} \
                    {changes} {shared} {spacer} {tools} {switch} {leader}\"";
    assert_eq!(
        post_record_row(previous, 120),
        laid_out3(120, HELP, &right, SWITCH)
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
        let right = [COST, RATE, CONTEXT, HALTS, CHANGES].join(DOT);
        assert_eq!(
            rest,
            laid_out(rest.width() as u16, &format!("{HELP}  {SWITCH}"), &right),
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
// A contributed widget on a narrow row (§ "When the row is too narrow")
// ---------------------------------------------------------------------------

/// A contributed widget's forms: 90, 23 and 3 columns.
const DEPLOY_SHORT: &str = "deploy 42: prod waiting";
fn deploy_long() -> String {
    let long = format!("deploy 42 {}", "abcdefghij".repeat(8));
    assert_eq!(long.width(), 90);
    long
}

/// The template of the narrowing test: every built-in of the post-record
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

/// At 120 columns the row first takes steps 1 to 5 (the switch's short
/// form, the compact halts and changes, the changes without their size),
/// then the contributed widget its shorter form (step 6); at 82 the same row
/// fits, and at 200 nothing gives up its space.
#[test]
fn a_contributed_widget_shortens_before_any_widget_drops() {
    let default_row = |width| {
        laid_out(
            width,
            &[HALTS_SHORT, CHANGES_SHORTEST, COST, RATE, DEPLOY_SHORT].join(DOT),
            &format!("{CONTEXT}  {SWITCH_SHORT}"),
        )
    };
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 120), default_row(120));
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 82), default_row(82));
    let full = laid_out(
        200,
        &[HALTS, CHANGES, COST, RATE, &deploy_long()].join(DOT),
        &format!("{CONTEXT}  {SWITCH}"),
    );
    assert_eq!(deploy_row(DEPLOY_TEMPLATE, 200), full);
}

// ---------------------------------------------------------------------------
// The priorities (SVSB-AREQ15)
// ---------------------------------------------------------------------------

const BELL: &str = "\u{1f514} 3";
const NEXT: &str = "Alt+] Next in inbox";
const NEW: &str = "n New conversation";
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

/// M17 (SVSB-AREQ20): text a template writes after a widget is drawn with it,
/// one space from it and one space before the next widget, and goes with it:
/// after a widget the view does not supply, after one meaningless in the
/// view (`{leader}` in the post-record viewer), after one given up by
/// priority on a narrow row, and with the leader when the last leader
/// command drops. Text shortens to `…` before any other label. A click on
/// `then` enters leader mode, as a click on the leader does. Each case also
/// shows the text while its widget is shown.
#[test]
fn m17_template_text_is_shown_and_dropped_with_its_entry() {
    // Shown with its widget, one space on either side; `{{` is a brace.
    assert_eq!(
        post_record_row(
            "template = \"{cost} so far {halts} {{beta}} {spacer} {context}\"",
            120
        ),
        laid_out(120, &format!("{COST} so far {HALTS} {{beta}}"), CONTEXT)
    );
    // A widget the view does not supply (no hub: no runway), and the leader,
    // meaningless in the post-record viewer: their text is not shown.
    assert_eq!(
        post_record_row(
            "template = \"{runway} left {leader} then {help} {spacer} {context}\"",
            120
        ),
        laid_out(120, HELP, CONTEXT)
    );
    // Narrowing: the text shortens to `…` first, then goes when its widget
    // is given up by priority.
    let table = "template = \"{halts:90} {cost:10} so far {spacer} {context:90}\"";
    assert_eq!(
        post_record_row(table, 120),
        laid_out(120, &format!("{HALTS}{DOT}{COST} so far"), CONTEXT)
    );
    assert_eq!(
        post_record_row(table, 28),
        laid_out(28, &format!("{HALTS_SHORT}{DOT}{COST} \u{2026}"), CONTEXT)
    );
    assert_eq!(
        post_record_row(table, 25),
        laid_out(25, HALTS_SHORT, CONTEXT),
        "the cost (10) is given up, and its text with it"
    );
    // The leader's text goes with the leader when the last leader command
    // drops.
    let live = |width: u16| {
        let table =
            "template-native-live = \"{leader} then {help:40} {spacer} {cost:80} {context:80}\"";
        row(
            &mut native(SessionViewerMode::LiveRecording, width, layout(table)),
            width,
        )
    };
    let right = format!("{COST}{DOT}{CONTEXT}");
    let (wide, zones) = live(120);
    assert_eq!(wide, laid_out(120, &format!("{CAPTION} {HELP}"), &right));
    assert_eq!(
        live(43).0,
        laid_out(43, &format!("Ctrl+6 \u{2026} {HELP}"), &right)
    );
    assert_eq!(
        live(40).0,
        laid_out(40, "", &right),
        "All shortcuts (40) given up: the leader and `then` go with it"
    );
    // A click on `then` enters leader mode.
    let then = u16::try_from(wide.find(" then ").expect("then") + 1).unwrap();
    assert!(
        zones.iter().any(|(action, rect)| {
            matches!(action, SessionViewerMouseAction::EnterLeader)
                && rect.x <= then
                && then < rect.x + rect.width
        }),
        "`then` is in the leader's hit zone: {zones:?}"
    );
}

/// The live recorder's default row with an inbox (§ Layout, M16) as the
/// cells show it: `caption` (none once the last leader command is gone), one
/// space before the `left` shortcuts (SVSB-AREQ20), the `right` indicators at the right gutter;
/// the bell is two columns wide, its second cell a blank symbol of its own.
fn cells2(width: u16, caption: &str, left: &[&str], right: &[&str]) -> String {
    let left = left.join(DOT);
    let left = if caption.is_empty() {
        left
    } else {
        format!("{caption} {left}")
    };
    laid_out(width, &left, &right.join(DOT)).replace('\u{1f514}', "\u{1f514} ")
}

/// The default priorities in their turn (SVSB-AREQ15): at 200 columns the
/// row is whole; at 120 the labels have shortened and New conversation (20)
/// has dropped; at 80 All shortcuts (40) has dropped too, and the caption
/// with it, the last leader command gone (the live row has no switch,
/// SVSB-AREQ4). The inbox widgets (90, 95) and every indicator stay; the
/// indicators end at the right gutter at each width (M16).
#[test]
fn the_default_priorities_drop_in_their_turn_at_80_120_and_200_columns() {
    let centre_full = [COST, RATE, CONTEXT, HALTS, CHANGES];
    let centre_compact = [COST, RATE, CONTEXT, HALTS_SHORT, CHANGES_COMPACT_NO_DISK];
    assert_eq!(
        live_row_with_inbox("", 200),
        cells2(200, CAPTION, &[NEW, HELP, BELL, NEXT], &centre_full),
        "nothing dropped"
    );
    assert_eq!(
        live_row_with_inbox("", 120),
        cells2(120, CAPTION_SHORT, &[HELP, BELL, NEXT], &centre_compact),
        "New conversation dropped"
    );
    assert_eq!(
        live_row_with_inbox("", 80),
        cells2(80, "", &[BELL, NEXT], &centre_compact),
        "All shortcuts dropped too, the caption with the last leader command"
    );
}

/// Which of the live row's labels a rendered row still shows, by the
/// widget they belong to, in the default priority order of SVSB § "When the
/// row is too narrow" (the halts and changes in any of their forms).
fn shown_widgets(row: &str) -> Vec<&'static str> {
    [
        ("new", "New conversation"),
        ("help", "All shortcuts"),
        ("cost-rate", "/h"),
        ("changes", " changes"),
        ("halts", " halts"),
        ("cost", COST),
        ("context", "% ctx"),
        ("next", "Next in inbox"),
        ("inbox", "\u{1f514}"),
    ]
    .into_iter()
    .filter(|(_, label)| row.contains(label))
    .map(|(name, _)| name)
    .collect()
}

/// M16: the default priorities reproduce the drop order the row had before
/// SVSB-AREQ15. Narrowing the live row with an inbox one column at a time,
/// the widgets give up their space in the order of the default-priority
/// table: New conversation (20), All shortcuts (40, the caption with it),
/// the spending rate (50), the changes (65), the halts (70), the cost (80),
/// `N% ctx` (85), Next in inbox (90) and the bell (95).
#[test]
fn m16_default_priorities_reproduce_the_drop_order() {
    let mut dropped: Vec<&'static str> = Vec::new();
    // Every widget is shown at 160 columns (and at 200, see
    // `the_default_priorities_drop_in_their_turn_at_80_120_and_200_columns`);
    // the scan runs down to one column, where nothing fits.
    let mut previous = shown_widgets(&live_row_with_inbox("", 160));
    assert_eq!(previous.len(), 9, "every widget is shown at 160 columns");
    for width in (1..160).rev() {
        let now = shown_widgets(&live_row_with_inbox("", width));
        for name in &previous {
            if !now.contains(name) {
                dropped.push(name);
            }
        }
        assert!(
            now.iter().all(|name| previous.contains(name)),
            "{width}: no widget returns"
        );
        previous = now;
    }
    assert_eq!(
        dropped,
        [
            "new",
            "help",
            "cost-rate",
            "changes",
            "halts",
            "cost",
            "context",
            "next",
            "inbox"
        ]
    );
}

/// M16 (SVSB-AREQ15): a user template's priorities win over the defaults.
/// `{help:99} {cost} {spacer} {context:1} {switch}` gives up `N% ctx` first,
/// then the switch affordance (35), then the cost (80), and keeps
/// `? All shortcuts` longest, where the defaults would give up the switch
/// and All shortcuts before any indicator.
#[test]
fn m16_a_user_template_overrides_the_default_priorities() {
    let table = "template = \"{help:99} {cost} {spacer} {context:1} {switch}\"";
    let full = laid_out(80, &[HELP, COST].join(DOT), &format!("{CONTEXT}  {SWITCH}"));
    assert_eq!(post_record_row(table, 80), full, "everything fits at 80");
    // Shorten the switch first (step 2), then give up whole widgets.
    let width = |left: &str, right: &str| (2 + left.width() + 2 + right.width()) as u16;
    let short = width(
        &[HELP, COST].join(DOT),
        &format!("{CONTEXT}  {SWITCH_SHORT}"),
    );
    assert_eq!(
        post_record_row(table, short),
        laid_out(
            short,
            &[HELP, COST].join(DOT),
            &format!("{CONTEXT}  {SWITCH_SHORT}")
        )
    );
    let without_context = width(&[HELP, COST].join(DOT), SWITCH_SHORT);
    assert_eq!(
        post_record_row(table, without_context),
        laid_out(without_context, &[HELP, COST].join(DOT), SWITCH_SHORT),
        "`N% ctx`, priority 1, drops first"
    );
    assert_eq!(
        post_record_row(table, without_context - 1),
        laid_out(without_context - 1, &[HELP, COST].join(DOT), ""),
        "then the switch affordance (35)"
    );
    let help_only = (2 + HELP.width()) as u16;
    assert_eq!(
        post_record_row(table, help_only),
        laid_out(help_only, HELP, ""),
        "then the cost (80); All shortcuts (99) stays"
    );
    // The defaults on the same template give up the switch and All
    // shortcuts before any indicator.
    let defaults = "template = \"{help} {cost} {spacer} {context} {switch}\"";
    assert_eq!(
        post_record_row(defaults, without_context - 1),
        laid_out(without_context - 1, COST, CONTEXT)
    );
}

/// M16 (SVSB-AREQ15): of two widgets with the same priority the rightmost
/// gives up its space first.
#[test]
fn m16_equal_priorities_drop_the_rightmost_first() {
    // Neither widget has a compact form, so no shortening step intervenes.
    let table = "template = \"{cost:50} {cost-rate:50} {spacer} {context}\"";
    let both = laid_out(60, &[COST, RATE].join(DOT), CONTEXT);
    assert_eq!(post_record_row(table, 60), both);
    let width = (2 + COST.width() + 2 + CONTEXT.width()) as u16;
    assert_eq!(
        post_record_row(table, width),
        laid_out(width, COST, CONTEXT),
        "the spending rate, right of the cost, drops first"
    );
    // Vacuity guard: with the cost lower, the cost drops instead.
    let lower = "template = \"{cost:49} {cost-rate:50} {spacer} {context}\"";
    let width = (2 + RATE.width() + 2 + CONTEXT.width()) as u16;
    assert_eq!(
        post_record_row(lower, width),
        laid_out(width, RATE, CONTEXT)
    );
}

/// M16 (SVSB-AREQ15): the retired `tiers` and `drop-order` keys are not
/// read: a user file that still has them lays the row out as the defaults
/// do (`ah config` reports them as faults).
#[test]
fn m16_the_viewer_ignores_the_retired_tiers_and_drop_order() {
    let retired = "tiers = { help = 3, new = 2 }\ndrop-order = [\"help\"]";
    for width in [80, 120, 200] {
        assert_eq!(
            live_row_with_inbox(retired, width),
            live_row_with_inbox("", width),
            "{width} columns"
        );
    }
}
