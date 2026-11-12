// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The picker (TPK-AREQ1 to TPK-AREQ5 of `specs/TUI-PRD.md`, "Picker Dialog"),
//! as a view model and as rendered rows.
//!
//! Method: `specs/TUI-Testing-Architecture.md` and
//! `specs/Testing-TUI-with-Ratatui-TestBackend.md`. Injected key events (through
//! the picker's own key map, `PickerInput::from_key_event`) and mouse events (a
//! click on the hit zone the renderer reported, a wheel step) drive the state
//! machine; a `ratatui` `TestBackend` draws it and the rows are compared with
//! literals written here.
//!
//! No mock, stub or fake is used: the view model, the matcher and the renderer
//! are the production ones and the only boundary, the terminal, is `ratatui`'s
//! own in-memory backend.
//!
//! The fixture (`fixture()`) is built so the cases cannot pass vacuously: it
//! holds an item that matches only as a subsequence (`feature/new-ui`,
//! `fix/tracker`, `frozen-tree`), an item whose match field differs from its
//! label (`Production`, found by `live-ftr-env`), a disabled item that matches
//! the filter (`frozen-tree`) and items that match not at all (`main`, `zzz`).
//! The expected rows, order and highlighted ranges are literals.
//!
//! Negative controls, each verified by breaking the code and watching the named
//! test fail (the breakage was then reverted):
//! - reinstating the substring-only matcher fails
//!   `ftr_ranks_substring_above_subsequence_and_highlights_f_t_r` and
//!   `modal_rows_at_80_and_120_columns`;
//! - a picker that moves on `j` while the filter has focus fails
//!   `j_is_text_in_the_filter_and_a_key_on_the_list`;
//! - a confirm step that emits on choosing fails
//!   `confirm_step_emits_nothing_before_confirm`.

mod common;

use std::io::Write;

use ah_tui::settings::SelectionDialogStyle;
use ah_tui::theme::Theme;
use ah_tui::view::picker::{PickerLayout, PickerPlacement, render_picker};
use ah_tui::view_model::{
    PickerFocus, PickerHit, PickerInput, PickerItem, PickerLoad, PickerOptions, PickerOutcome,
    PickerSegment, PickerStyle, PickerViewModel,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

// ---------------------------------------------------------------------------
// Fixture and helpers
// ---------------------------------------------------------------------------

/// The items, in the instance's default order.
fn fixture() -> Vec<PickerItem> {
    vec![
        PickerItem::new("main", "main")
            .with_leading(PickerSegment::colored("*", Color::Green))
            .with_trailing(PickerSegment::muted(" +0 -0")),
        PickerItem::new("feature/new-ui", "feature/new-ui"),
        PickerItem::new("fix/tracker", "fix/tracker")
            .with_leading(PickerSegment::colored("o", Color::Cyan))
            .with_trailing(PickerSegment::muted(" +5 -0")),
        PickerItem::new("ftr-config", "ftr-config"),
        PickerItem::new("frozen-tree", "frozen-tree").disabled("locked by policy"),
        // The label is not what is matched: the filter finds it by `live-ftr-env`.
        PickerItem::new("prod", "Production").with_match_fields(["Production", "live-ftr-env"]),
        PickerItem::new("zzz", "zzz"),
    ]
}

fn options() -> PickerOptions {
    PickerOptions {
        placeholder: "Type to search branches...".to_string(),
        ..PickerOptions::new("Select Branch")
    }
}

fn picker() -> PickerViewModel {
    PickerViewModel::new(options(), fixture())
}

fn typed(picker: &mut PickerViewModel, text: &str) {
    for c in text.chars() {
        assert_eq!(
            picker.handle(PickerInput::Char(c)),
            PickerOutcome::Updated,
            "typing {c:?} into the filter"
        );
    }
}

/// Inject a key through the picker's key map.
fn press(picker: &mut PickerViewModel, code: KeyCode) -> PickerOutcome {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    let input = PickerInput::from_key_event(&key).expect("the key is in the picker's key map");
    picker.handle(input)
}

fn ids(picker: &PickerViewModel) -> Vec<String> {
    picker.visible_items().map(|item| item.id.clone()).collect()
}

fn draw(
    picker: &PickerViewModel,
    width: u16,
    height: u16,
    placement: PickerPlacement,
) -> (Buffer, PickerLayout) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut layout = PickerLayout::default();
    terminal
        .draw(|frame| {
            let area = frame.area();
            layout = render_picker(frame, picker, area, placement, &Theme::default());
        })
        .expect("draw");
    (terminal.backend().buffer().clone(), layout)
}

/// The text of the cells of `area` row by row.
fn rows_of(buffer: &Buffer, area: Rect) -> Vec<String> {
    (area.y..area.y + area.height)
        .map(|y| {
            (area.x..area.x + area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

/// The characters of row `y` whose cell satisfies `predicate`.
fn chars_where(
    buffer: &Buffer,
    area: Rect,
    y: u16,
    predicate: impl Fn(&ratatui::buffer::Cell) -> bool,
) -> String {
    (area.x..area.x + area.width)
        .filter(|&x| predicate(&buffer[(x, y)]))
        .map(|x| buffer[(x, y)].symbol().to_string())
        .collect()
}

fn log_rows(name: &str, rows: &[String]) -> (std::fs::File, std::path::PathBuf) {
    let (mut log, path) = common::create_test_log(name);
    for row in rows {
        let _ = writeln!(log, "{row}");
    }
    (log, path)
}

// Frame of the 70 x 20 modal: the picker's dialog has a 1-column border and
// 1 column of padding on each side, so 66 columns of content.

const INNER: usize = 66;

fn top(title: &str) -> String {
    let title = format!("┤ {title} ├");
    format!("╭{title}{}╮", "─".repeat(70 - 2 - title.chars().count()))
}

fn bottom() -> String {
    format!("╰{}╯", "─".repeat(68))
}

fn framed(content: &str) -> String {
    format!("│ {content:<INNER$} │")
}

fn separator() -> String {
    format!("│ {} │", "─".repeat(INNER))
}

fn centered(content: &str) -> String {
    // `ratatui`'s `Alignment::Center` puts the odd column of an odd remainder
    // on the left.
    let pad = (INNER - content.chars().count()).div_ceil(2);
    framed(&format!("{}{content}", " ".repeat(pad)))
}

const HINTS: &str = "↑/↓ Navigate  Enter Select  Esc Cancel";

// ---------------------------------------------------------------------------
// The view model: filter and ranking (TPK-AREQ2)
// ---------------------------------------------------------------------------

#[test]
fn ftr_ranks_substring_above_subsequence_and_highlights_f_t_r() {
    let (mut log, path) = common::create_test_log("picker_ftr");
    let mut picker = picker();

    // Vacuity guard: with an empty filter every item is listed in the default order.
    assert_eq!(
        ids(&picker),
        [
            "main",
            "feature/new-ui",
            "fix/tracker",
            "ftr-config",
            "frozen-tree",
            "prod",
            "zzz"
        ]
    );
    assert!(picker.rows().iter().all(|row| row.label_ranges.is_empty()));

    typed(&mut picker, "ftr");
    let hint = common::format_log_hint(&path, &mut log);

    // Substring matches first, in the default order (`ftr-config`, then
    // `Production`, found through `live-ftr-env`); then the subsequence matches
    // by score (35, 35, 30), equal scores in the default order.
    assert_eq!(
        ids(&picker),
        [
            "ftr-config",
            "prod",
            "fix/tracker",
            "frozen-tree",
            "feature/new-ui"
        ],
        "order for `ftr` (log: {hint})"
    );

    // f, t and r are the highlighted characters, as byte ranges of the label.
    let ranges: Vec<Vec<(usize, usize)>> =
        picker.rows().iter().map(|row| row.label_ranges.clone()).collect();
    assert_eq!(
        ranges,
        vec![
            vec![(0, 3)],                 // ftr-config: the substring
            vec![],                       // Production: its label does not match
            vec![(0, 1), (4, 6)],         // fix/tracker: f, then the consecutive t r
            vec![(0, 1), (7, 9)],         // frozen-tree: f, then the consecutive t r
            vec![(0, 1), (3, 4), (5, 6)], // feature/new-ui: f, t, r
        ],
        "highlighted ranges (log: {hint})"
    );

    // A disabled item still matches the filter.
    assert!(picker.items().iter().any(|i| i.id == "frozen-tree" && !i.is_enabled()));
    assert!(ids(&picker).contains(&"frozen-tree".to_string()));
    // Items that match nothing are hidden.
    assert!(!ids(&picker).contains(&"main".to_string()));
    assert!(!ids(&picker).contains(&"zzz".to_string()));
}

#[test]
fn matching_is_case_insensitive_and_a_longer_filter_narrows() {
    let mut picker = picker();
    typed(&mut picker, "FIX/T");
    assert_eq!(ids(&picker), ["fix/tracker"]);
    typed(&mut picker, "x");
    assert!(picker.rows().is_empty(), "no item matches `FIX/Tx`");
    // Backspace widens it again.
    assert_eq!(
        press(&mut picker, KeyCode::Backspace),
        PickerOutcome::Updated
    );
    assert_eq!(ids(&picker), ["fix/tracker"]);
}

#[test]
fn pinned_items_stay_below_the_matches() {
    let mut items = fixture();
    items[6] = PickerItem::new("zzz", "zzz").pinned();
    let mut picker = PickerViewModel::new(options(), items);
    typed(&mut picker, "ftr");
    assert_eq!(
        ids(&picker),
        [
            "ftr-config",
            "prod",
            "fix/tracker",
            "frozen-tree",
            "feature/new-ui",
            "zzz"
        ]
    );
}

// ---------------------------------------------------------------------------
// The view model: focus and keys (TPK-AREQ3)
// ---------------------------------------------------------------------------

#[test]
fn j_is_text_in_the_filter_and_a_key_on_the_list() {
    let mut picker = picker();
    assert_eq!(
        picker.focus(),
        PickerFocus::Filter,
        "the filter has focus on opening"
    );

    // With focus on the filter `j` and `k` are text.
    typed(&mut picker, "j");
    assert_eq!(picker.filter(), "j", "j is text with focus on the filter");
    assert_eq!(picker.highlight(), 0);
    typed(&mut picker, "k");
    assert_eq!(picker.filter(), "jk");
    press(&mut picker, KeyCode::Backspace);
    press(&mut picker, KeyCode::Backspace);
    assert_eq!(picker.filter(), "");

    // Tab moves focus to the list: j and k move the highlight and are not text.
    assert_eq!(press(&mut picker, KeyCode::Tab), PickerOutcome::Updated);
    assert_eq!(picker.focus(), PickerFocus::List);
    assert_eq!(
        press(&mut picker, KeyCode::Char('j')),
        PickerOutcome::Updated
    );
    assert_eq!(picker.highlight(), 1);
    assert_eq!(
        press(&mut picker, KeyCode::Char('j')),
        PickerOutcome::Updated
    );
    assert_eq!(picker.highlight(), 2);
    assert_eq!(
        press(&mut picker, KeyCode::Char('k')),
        PickerOutcome::Updated
    );
    assert_eq!(picker.highlight(), 1);
    assert_eq!(picker.filter(), "", "j and k did not reach the filter");

    // Other characters, and Backspace, are not text either with focus on the list.
    assert_eq!(
        press(&mut picker, KeyCode::Char('x')),
        PickerOutcome::Ignored
    );
    assert_eq!(
        press(&mut picker, KeyCode::Backspace),
        PickerOutcome::Ignored
    );
    assert_eq!(picker.filter(), "");

    // `/` returns focus to the filter, where j is text again.
    assert_eq!(
        press(&mut picker, KeyCode::Char('/')),
        PickerOutcome::Updated
    );
    assert_eq!(picker.focus(), PickerFocus::Filter);
    assert_eq!(picker.filter(), "", "/ is a key on the list, not text");
    typed(&mut picker, "j");
    assert_eq!(picker.filter(), "j");

    // Tab toggles back and forth.
    press(&mut picker, KeyCode::Tab);
    assert_eq!(picker.focus(), PickerFocus::List);
    press(&mut picker, KeyCode::Tab);
    assert_eq!(picker.focus(), PickerFocus::Filter);
}

#[test]
fn arrows_move_in_either_focus_and_home_end_pages_move_the_highlight() {
    let items: Vec<PickerItem> =
        (0..25).map(|i| PickerItem::new(format!("b{i}"), format!("b{i}"))).collect();
    let mut picker = PickerViewModel::new(options(), items);
    picker.set_page_size(10);

    // Arrows work with focus on the filter ...
    press(&mut picker, KeyCode::Down);
    press(&mut picker, KeyCode::Down);
    assert_eq!(picker.highlight(), 2);
    press(&mut picker, KeyCode::Up);
    assert_eq!(picker.highlight(), 1);
    // ... and on the list.
    press(&mut picker, KeyCode::Tab);
    press(&mut picker, KeyCode::Down);
    assert_eq!(picker.highlight(), 2);

    // Home, End and the pages (the pages and the ends stop at the ends).
    press(&mut picker, KeyCode::End);
    assert_eq!(picker.highlight(), 24);
    press(&mut picker, KeyCode::PageDown);
    assert_eq!(picker.highlight(), 24, "PageDown stops at the last item");
    press(&mut picker, KeyCode::Home);
    assert_eq!(picker.highlight(), 0);
    press(&mut picker, KeyCode::PageDown);
    assert_eq!(picker.highlight(), 10);
    press(&mut picker, KeyCode::PageDown);
    press(&mut picker, KeyCode::PageDown);
    assert_eq!(picker.highlight(), 24);
    press(&mut picker, KeyCode::PageUp);
    assert_eq!(picker.highlight(), 14);

    // The arrows wrap around the ends, as the dialogs this replaced did.
    press(&mut picker, KeyCode::Home);
    press(&mut picker, KeyCode::Up);
    assert_eq!(picker.highlight(), 24);
    press(&mut picker, KeyCode::Down);
    assert_eq!(picker.highlight(), 0);

    // The wheel scrolls the list and stops at the ends.
    assert_eq!(
        picker.handle(PickerInput::Scroll(3)),
        PickerOutcome::Updated
    );
    assert_eq!(picker.highlight(), 3);
    picker.handle(PickerInput::Scroll(-100));
    assert_eq!(picker.highlight(), 0);
}

#[test]
fn movement_on_an_empty_list_is_left_to_the_host() {
    let mut picker = picker();
    typed(&mut picker, "qqq");
    assert!(picker.rows().is_empty());
    for key in [
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Enter,
    ] {
        assert_eq!(
            press(&mut picker, key),
            PickerOutcome::Ignored,
            "{key:?} with nothing to move over or choose"
        );
    }
}

// ---------------------------------------------------------------------------
// The view model: choosing and closing (TPK-AREQ3), disabled items (TPK-AREQ4)
// ---------------------------------------------------------------------------

#[test]
fn enter_chooses_the_highlighted_item_and_esc_closes_without_a_choice() {
    let mut picker = picker();
    typed(&mut picker, "ftr");
    press(&mut picker, KeyCode::Down); // Production
    press(&mut picker, KeyCode::Down); // fix/tracker
    assert_eq!(
        press(&mut picker, KeyCode::Enter),
        PickerOutcome::Chosen("fix/tracker".to_string())
    );

    let mut picker = self::picker();
    typed(&mut picker, "ftr");
    assert_eq!(press(&mut picker, KeyCode::Esc), PickerOutcome::Closed);
}

#[test]
fn a_click_on_an_item_highlights_and_chooses_it() {
    let mut picker = picker();
    typed(&mut picker, "ftr");
    let (_, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);

    // The third row.
    let (rect, row) = layout.rows[2];
    assert_eq!(row, 2);
    let hit = layout.hit_at(rect.x + 3, rect.y).expect("a hit zone under the third row");
    assert_eq!(hit, PickerHit::Row(2));
    assert_eq!(
        picker.handle(PickerInput::Click(hit)),
        PickerOutcome::Chosen("fix/tracker".to_string())
    );
    assert_eq!(picker.highlight(), 2, "the click highlighted the row");
}

#[test]
fn a_disabled_item_rests_the_highlight_but_enter_and_a_click_choose_nothing() {
    let mut picker = picker();
    typed(&mut picker, "ftr");

    // The highlight can rest on the disabled item (`frozen-tree`, fourth row) ...
    for _ in 0..3 {
        press(&mut picker, KeyCode::Down);
    }
    let highlighted = picker.highlighted_item().expect("a highlighted item");
    assert_eq!(highlighted.id, "frozen-tree");
    assert_eq!(
        picker.highlighted_disabled_reason(),
        Some("locked by policy")
    );

    // ... but Enter chooses nothing and the dialog stays open ...
    assert_eq!(press(&mut picker, KeyCode::Enter), PickerOutcome::Refused);
    assert_eq!(picker.highlighted_item().unwrap().id, "frozen-tree");
    assert_eq!(picker.filter(), "ftr");
    assert!(!picker.is_confirming());

    // ... and so does a click on it.
    let (_, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let (rect, row) = layout.rows[3];
    let hit = layout.hit_at(rect.x, rect.y).expect("a hit zone under the row");
    assert_eq!(hit, PickerHit::Row(row));
    assert_eq!(
        picker.handle(PickerInput::Click(hit)),
        PickerOutcome::Refused
    );

    // An enabled neighbour is still chosen as before.
    press(&mut picker, KeyCode::Down);
    assert_eq!(
        press(&mut picker, KeyCode::Enter),
        PickerOutcome::Chosen("feature/new-ui".to_string())
    );
}

// ---------------------------------------------------------------------------
// The view model: the confirm step (TPK-AREQ5)
// ---------------------------------------------------------------------------

fn confirming_picker() -> PickerViewModel {
    let items = vec![
        PickerItem::new("work", "work@example.com")
            .with_confirm_text("Switching costs about 120k cached tokens."),
        PickerItem::new("home", "home@example.com").with_confirm_text("Switching is free."),
        PickerItem::new("limited", "limited@example.com").disabled("5-hour limit, resets in 1h12m"),
    ];
    PickerViewModel::new(
        PickerOptions {
            confirm: true,
            ..PickerOptions::new("Switch Account")
        },
        items,
    )
}

#[test]
fn confirm_step_emits_nothing_before_confirm() {
    let mut picker = confirming_picker();
    typed(&mut picker, "e");
    press(&mut picker, KeyCode::Down);
    let highlight_before = picker.highlight();
    let filter_before = picker.filter().to_string();
    assert_eq!(picker.highlighted_item().unwrap().id, "home");

    // Choosing does not emit: the dialog shows the item and waits.
    assert_eq!(press(&mut picker, KeyCode::Enter), PickerOutcome::Updated);
    assert!(picker.is_confirming());
    assert_eq!(picker.confirming_item().unwrap().id, "home");

    // Keys other than Enter and Esc do nothing while confirming.
    for key in [
        KeyCode::Down,
        KeyCode::Char('x'),
        KeyCode::Tab,
        KeyCode::Backspace,
    ] {
        assert_eq!(
            press(&mut picker, key),
            PickerOutcome::Ignored,
            "{key:?} while confirming"
        );
    }
    assert_eq!(picker.confirming_item().unwrap().id, "home");

    // Esc is Back: the list again, with the filter and the highlight as they were.
    assert_eq!(press(&mut picker, KeyCode::Esc), PickerOutcome::Updated);
    assert!(!picker.is_confirming());
    assert_eq!(picker.filter(), filter_before);
    assert_eq!(picker.highlight(), highlight_before);

    // A second Esc closes the dialog.
    assert_eq!(press(&mut picker, KeyCode::Esc), PickerOutcome::Closed);

    // Enter on the confirm step completes the choice: the only emission.
    press(&mut picker, KeyCode::Enter);
    assert!(picker.is_confirming());
    assert_eq!(
        press(&mut picker, KeyCode::Enter),
        PickerOutcome::Chosen("home".to_string())
    );
}

#[test]
fn a_disabled_item_cannot_reach_the_confirm_step() {
    let mut picker = confirming_picker();
    press(&mut picker, KeyCode::End);
    assert_eq!(picker.highlighted_item().unwrap().id, "limited");
    assert_eq!(press(&mut picker, KeyCode::Enter), PickerOutcome::Refused);
    assert!(!picker.is_confirming());
}

// ---------------------------------------------------------------------------
// The view model: loading, errors, items that arrive later (TPK-AREQ2)
// ---------------------------------------------------------------------------

#[test]
fn items_that_arrive_later_keep_the_filter_and_the_highlighted_item() {
    let mut picker = PickerViewModel::new(options(), Vec::new());
    picker.set_loading(true);
    assert_eq!(*picker.load_state(), PickerLoad::Loading);
    // Typing while loading is kept.
    typed(&mut picker, "ftr");

    picker.set_items(fixture());
    assert_eq!(*picker.load_state(), PickerLoad::Ready);
    assert_eq!(picker.filter(), "ftr");
    assert_eq!(ids(&picker)[0], "ftr-config");

    press(&mut picker, KeyCode::Down);
    assert_eq!(picker.highlighted_item().unwrap().id, "prod");
    // A refresh keeps the highlight on the same item even if it moves.
    let mut reordered = fixture();
    reordered.reverse();
    picker.set_items(reordered);
    assert_eq!(picker.highlighted_item().unwrap().id, "prod");

    picker.set_error("could not load accounts");
    assert_eq!(
        *picker.load_state(),
        PickerLoad::Failed("could not load accounts".to_string())
    );
}

// ---------------------------------------------------------------------------
// The renderer: exact rows
// ---------------------------------------------------------------------------

/// The modal dialog's rows for the `ftr` filter, as literals. Row 0 of the
/// list is highlighted. Expected rows are the same at every terminal size; the
/// dialog's position is what differs.
fn expected_modal_rows_for_ftr() -> Vec<String> {
    let mut rows = vec![
        top("Select Branch"),
        framed(""),
        framed("ftr"),
        separator(),
        framed("ftr-config"),
        framed("Production"),
        framed("o fix/tracker +5 -0"),
        framed("frozen-tree  locked by policy"),
        framed("feature/new-ui"),
    ];
    rows.extend(std::iter::repeat_n(framed(""), 8));
    rows.push(framed("")); // the footer's first row
    rows.push(centered(HINTS));
    rows.push(bottom());
    rows
}

#[test]
fn modal_rows_at_80_and_120_columns() {
    // (terminal width, height, where the 70 x 20 dialog lies)
    for (width, height, x, y) in [(80u16, 24u16, 5u16, 2u16), (120, 32, 25, 6)] {
        let mut picker = picker();
        typed(&mut picker, "ftr");
        let (buffer, layout) = draw(&picker, width, height, PickerPlacement::Modal);
        let dialog = Rect {
            x,
            y,
            width: 70,
            height: 20,
        };
        let rows = rows_of(&buffer, dialog);
        let (mut log, path) = log_rows(&format!("picker_modal_{width}"), &rows);
        let hint = common::format_log_hint(&path, &mut log);

        assert_eq!(
            layout.dialog, dialog,
            "dialog placement at {width}x{height} (log: {hint})"
        );
        assert_eq!(
            rows,
            expected_modal_rows_for_ftr(),
            "rows at {width}x{height} (log: {hint})"
        );
        // The filter box is the third dialog row, the first list row the fifth.
        assert_eq!(layout.filter.y, y + 2);
        assert_eq!(layout.rows.len(), 5);
        assert_eq!(layout.rows[0].0.y, y + 4);
        assert_eq!(layout.rows[0].0.x, x + 2);
        assert_eq!(layout.rows[0].0.width, 66);
        // The cursor is in the filter box, after the text.
        assert_eq!(buffer[(x + 2, y + 2)].symbol(), "f");
    }
}

#[test]
fn modal_with_an_empty_filter_lists_every_item_in_the_default_order() {
    let picker = picker();
    let (buffer, _) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let rows = rows_of(
        &buffer,
        Rect {
            x: 5,
            y: 2,
            width: 70,
            height: 20,
        },
    );
    let mut expected = vec![
        top("Select Branch"),
        framed(""),
        framed("Type to search branches..."),
        separator(),
        framed("* main +0 -0"),
        framed("feature/new-ui"),
        framed("o fix/tracker +5 -0"),
        framed("ftr-config"),
        framed("frozen-tree  locked by policy"),
        framed("Production"),
        framed("zzz"),
    ];
    expected.extend(std::iter::repeat_n(framed(""), 6));
    expected.push(framed(""));
    expected.push(centered(HINTS));
    expected.push(bottom());
    assert_eq!(rows, expected);
}

#[test]
fn inline_rows_at_80_and_120_columns() {
    // The control that opened the dialog, and where its value is: the dialog
    // is placed so that its filter box lies exactly over the control.
    for (width, height, anchor_x) in [(80u16, 24u16, 10u16), (120, 32, 60)] {
        let mut picker = picker();
        typed(&mut picker, "ftr");
        let anchor = Rect {
            x: anchor_x,
            y: 5,
            width: 40,
            height: 1,
        };
        let (buffer, layout) = draw(&picker, width, height, PickerPlacement::Inline { anchor });

        // 44 wide (the control and its frame), 10 high: border, filter box,
        // separator, five rows, hints, border.
        let dialog = Rect {
            x: anchor_x - 2,
            y: 4,
            width: 44,
            height: 10,
        };
        let rows = rows_of(&buffer, dialog);
        let (mut log, path) = log_rows(&format!("picker_inline_{width}"), &rows);
        let hint = common::format_log_hint(&path, &mut log);
        let inner = 40;
        let framed_inline = |content: &str| format!("│ {content:<inner$} │");
        let centered_inline = |content: &str| {
            framed_inline(&format!(
                "{}{content}",
                " ".repeat((inner - content.chars().count()).div_ceil(2))
            ))
        };
        let expected = vec![
            format!("╭{}╮", "─".repeat(42)),
            framed_inline("ftr"),
            format!("│ {} │", "─".repeat(inner)),
            framed_inline("ftr-config"),
            framed_inline("Production"),
            framed_inline("o fix/tracker +5 -0"),
            framed_inline("frozen-tree  locked by policy"),
            framed_inline("feature/new-ui"),
            centered_inline(HINTS),
            format!("╰{}╯", "─".repeat(42)),
        ];
        assert_eq!(
            layout.dialog, dialog,
            "placement at {width}x{height} (log: {hint})"
        );
        assert_eq!(
            rows, expected,
            "inline rows at {width}x{height} (log: {hint})"
        );

        // The control's value falls exactly where the filter box's text starts.
        assert_eq!(layout.filter.x, anchor.x);
        assert_eq!(layout.filter.y, anchor.y);
        assert_eq!(buffer[(anchor.x, anchor.y)].symbol(), "f");
    }
}

#[test]
fn inline_dialog_stays_on_screen_next_to_the_edges() {
    let mut picker = picker();
    typed(&mut picker, "ftr");
    // A control near the right and the bottom edge: the dialog is moved in.
    let anchor = Rect {
        x: 100,
        y: 30,
        width: 40,
        height: 1,
    };
    let (_, layout) = draw(&picker, 120, 32, PickerPlacement::Inline { anchor });
    assert!(
        layout.dialog.x + layout.dialog.width <= 120,
        "{:?}",
        layout.dialog
    );
    assert!(
        layout.dialog.y + layout.dialog.height <= 32,
        "{:?}",
        layout.dialog
    );
    assert_eq!(layout.dialog.width, 44);
}

// ---------------------------------------------------------------------------
// The renderer: highlights, muted rows, hints, states
// ---------------------------------------------------------------------------

#[test]
fn matched_characters_are_drawn_highlighted() {
    let mut picker = picker();
    typed(&mut picker, "ftr");
    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let dialog = layout.dialog;
    let yellow_bold = |cell: &ratatui::buffer::Cell| {
        cell.fg == Color::Yellow && cell.modifier.contains(Modifier::BOLD)
    };
    let underlined = |cell: &ratatui::buffer::Cell| cell.modifier.contains(Modifier::UNDERLINED);

    let row_y = |index: usize| layout.rows[index].0.y;
    // The highlighted row (`ftr-config`) keeps its inverted colours and underlines the match.
    assert_eq!(chars_where(&buffer, dialog, row_y(0), underlined), "ftr");
    // The others show the matched characters in yellow bold: f, t, r.
    assert_eq!(
        chars_where(&buffer, dialog, row_y(2), yellow_bold),
        "ftr",
        "fix/tracker"
    );
    assert_eq!(
        chars_where(&buffer, dialog, row_y(3), yellow_bold),
        "ftr",
        "frozen-tree"
    );
    assert_eq!(
        chars_where(&buffer, dialog, row_y(4), yellow_bold),
        "ftr",
        "feature/new-ui"
    );
    // `Production` matches through another field: its label has no highlight.
    assert_eq!(chars_where(&buffer, dialog, row_y(1), yellow_bold), "");
    assert_eq!(chars_where(&buffer, dialog, row_y(1), underlined), "");

    // The empty filter highlights nothing.
    let (buffer, layout) = draw(&self::picker(), 80, 24, PickerPlacement::Modal);
    for (rect, _) in &layout.rows {
        assert_eq!(chars_where(&buffer, layout.dialog, rect.y, yellow_bold), "");
    }
}

#[test]
fn a_disabled_row_is_muted_with_its_reason_and_the_hint_line_shows_the_whole_reason() {
    let theme = Theme::default();
    let mut picker = picker();
    typed(&mut picker, "ftr");
    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let disabled_y = layout.rows[3].0.y;
    let enabled_y = layout.rows[2].0.y;

    // Not highlighted: the label's other characters and the reason are muted ...
    let muted = |cell: &ratatui::buffer::Cell| cell.fg == theme.muted;
    let muted_text = chars_where(&buffer, layout.dialog, disabled_y, muted);
    assert!(
        muted_text.contains("rozen-"),
        "label drawn muted: {muted_text:?}"
    );
    assert!(
        muted_text.contains("locked by policy"),
        "reason drawn muted: {muted_text:?}"
    );
    // ... unlike an enabled row.
    assert!(!chars_where(&buffer, layout.dialog, enabled_y, muted).contains("racker"));
    // The hint line is the key hints while the highlight is on an enabled item.
    let rows = rows_of(&buffer, layout.dialog);
    assert_eq!(rows[18], centered(HINTS));

    // The highlight rests on the disabled row: the hint line is its reason.
    for _ in 0..3 {
        press(&mut picker, KeyCode::Down);
    }
    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let rows = rows_of(&buffer, layout.dialog);
    assert_eq!(rows[18], centered("locked by policy"));
    assert_eq!(rows[17], framed(""));
    assert!(
        rows[7].contains("frozen-tree  locked by policy"),
        "the row is still listed in place"
    );
    // The highlighted disabled row is dimmed, not drawn like an enabled one.
    let highlighted = buffer[(layout.rows[3].0.x, layout.rows[3].0.y)].clone();
    assert!(
        highlighted.modifier.contains(Modifier::DIM),
        "{highlighted:?}"
    );
    assert!(
        !highlighted.modifier.contains(Modifier::BOLD),
        "{highlighted:?}"
    );
}

#[test]
fn a_long_reason_wraps_over_the_hint_lines() {
    let items = vec![PickerItem::new("a", "alice@example.com").disabled(
        "5-hour limit reached, resets in 1h12m; the weekly window is at 94% of its allowance",
    )];
    let picker = PickerViewModel::new(options(), items);
    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let rows = rows_of(&buffer, layout.dialog);
    // Both footer rows carry the reason, whole.
    assert_eq!(
        rows[17],
        centered("5-hour limit reached, resets in 1h12m; the weekly window is at 94%")
    );
    assert_eq!(rows[18], centered("of its allowance"));
}

#[test]
fn loading_error_and_no_match_states_replace_the_list() {
    let draw_rows = |picker: &PickerViewModel| {
        let (buffer, layout) = draw(picker, 80, 24, PickerPlacement::Modal);
        rows_of(&buffer, layout.dialog)
    };
    // The list area is dialog rows 4..17; the message is on its middle row.
    let message_row = 4 + 13 / 2;

    let mut picker = PickerViewModel::new(
        PickerOptions {
            loading_text: "Loading branches...".to_string(),
            empty_text: "No branches found.".to_string(),
            no_match_text: "No branches match your search.".to_string(),
            ..PickerOptions::new("Select Branch")
        },
        Vec::new(),
    );
    assert_eq!(
        draw_rows(&picker)[message_row],
        centered("No branches found.")
    );

    picker.set_loading(true);
    assert_eq!(
        draw_rows(&picker)[message_row],
        centered("Loading branches...")
    );

    picker.set_error("git failed");
    assert_eq!(draw_rows(&picker)[message_row], centered("git failed"));

    picker.set_items(fixture());
    typed(&mut picker, "qqq");
    assert_eq!(
        draw_rows(&picker)[message_row],
        centered("No branches match your search.")
    );
}

#[test]
fn the_header_action_is_drawn_and_clickable() {
    let mut picker = PickerViewModel::new(
        PickerOptions {
            header_action: Some(" + New ".to_string()),
            extra_hints: vec![("Ctrl+N".to_string(), "New".to_string())],
            ..options()
        },
        fixture(),
    );
    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let rows = rows_of(&buffer, layout.dialog);
    // The button sits at the right end of the filter row; the hints name Ctrl+N.
    assert_eq!(
        rows[2],
        format!("│ {:<58} + New   │", "Type to search branches...")
    );
    assert_eq!(
        rows[18],
        centered("↑/↓ Navigate  Enter Select  Ctrl+N New  Esc Cancel")
    );

    let button = layout.header_action.expect("a header action zone");
    assert_eq!(
        layout.hit_at(button.x, button.y),
        Some(PickerHit::HeaderAction)
    );
    assert_eq!(
        picker.handle(PickerInput::Click(PickerHit::HeaderAction)),
        PickerOutcome::HeaderAction
    );
    // The filter box is a hit zone of its own and takes focus back.
    press(&mut picker, KeyCode::Tab);
    let filter = layout.filter;
    assert_eq!(layout.hit_at(filter.x, filter.y), Some(PickerHit::Filter));
    assert_eq!(
        picker.handle(PickerInput::Click(PickerHit::Filter)),
        PickerOutcome::Updated
    );
    assert_eq!(picker.focus(), PickerFocus::Filter);
}

#[test]
fn the_confirm_step_rows_and_its_buttons() {
    let mut picker = confirming_picker();
    press(&mut picker, KeyCode::Down);
    press(&mut picker, KeyCode::Enter);
    assert!(picker.is_confirming());

    let (buffer, layout) = draw(&picker, 80, 24, PickerPlacement::Modal);
    let rows = rows_of(&buffer, layout.dialog);
    let (mut log, path) = log_rows("picker_confirm", &rows);
    let hint = common::format_log_hint(&path, &mut log);

    let mut expected = vec![
        top("Switch Account"),
        framed(""),
        framed("Type to search..."),
        separator(),
        framed("home@example.com"),
        framed(""),
        framed("Switching is free."),
    ];
    expected.extend(std::iter::repeat_n(framed(""), 9));
    expected.push(framed(" Confirm    Back "));
    expected.push(framed(""));
    expected.push(centered("Enter Confirm  Esc Back"));
    expected.push(bottom());
    assert_eq!(rows, expected, "confirm step rows (log: {hint})");

    // Clicking Back returns to the list; clicking Confirm completes the choice.
    let back = layout.back.expect("a Back zone");
    let confirm = layout.confirm.expect("a Confirm zone");
    assert_eq!(layout.hit_at(back.x, back.y), Some(PickerHit::Back));
    assert_eq!(
        layout.hit_at(confirm.x, confirm.y),
        Some(PickerHit::Confirm)
    );
    assert!(
        layout.rows.is_empty(),
        "the list is not drawn while confirming"
    );

    assert_eq!(
        picker.handle(PickerInput::Click(PickerHit::Back)),
        PickerOutcome::Updated
    );
    assert!(!picker.is_confirming());
    press(&mut picker, KeyCode::Enter);
    assert_eq!(
        picker.handle(PickerInput::Click(PickerHit::Confirm)),
        PickerOutcome::Chosen("home".to_string())
    );
}

#[test]
fn an_area_too_small_for_a_dialog_draws_nothing_and_does_not_panic() {
    let mut picker = picker();
    typed(&mut picker, "ftr");
    for (width, height) in [(0u16, 0u16), (3, 3), (10, 6), (14, 9)] {
        let (_, layout) = draw(&picker, width, height, PickerPlacement::Modal);
        assert!(layout.rows.len() <= 5);
        let anchor = Rect {
            x: 1,
            y: 1,
            width: 5,
            height: 1,
        };
        let _ = draw(&picker, width, height, PickerPlacement::Inline { anchor });
    }
}

#[test]
fn the_selection_dialog_style_setting_picks_the_style() {
    // `modal`/`inline` override the instance; `default` takes the designers' choice.
    assert_eq!(
        PickerStyle::resolve(&SelectionDialogStyle::Modal, PickerStyle::Inline),
        PickerStyle::Modal
    );
    assert_eq!(
        PickerStyle::resolve(&SelectionDialogStyle::Inline, PickerStyle::Modal),
        PickerStyle::Inline
    );
    assert_eq!(
        PickerStyle::resolve(&SelectionDialogStyle::Default, PickerStyle::Inline),
        PickerStyle::Inline
    );
    assert_eq!(
        PickerStyle::resolve(&SelectionDialogStyle::Default, PickerStyle::Modal),
        PickerStyle::Modal
    );
    // An inline style needs a control to cover; without one it is a modal.
    let anchor = Rect {
        x: 1,
        y: 1,
        width: 5,
        height: 1,
    };
    assert_eq!(
        PickerPlacement::for_style(PickerStyle::Inline, Some(anchor)),
        PickerPlacement::Inline { anchor }
    );
    assert_eq!(
        PickerPlacement::for_style(PickerStyle::Inline, None),
        PickerPlacement::Modal
    );
    assert_eq!(
        PickerPlacement::for_style(PickerStyle::Modal, Some(anchor)),
        PickerPlacement::Modal
    );
}
