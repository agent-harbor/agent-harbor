// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The picker: one view model for every single-choice selection dialog.
//!
//! The repository and branch dialogs of the task entry, the account picker and
//! the other selection dialogs are instances of this view model. An instance
//! supplies **items** and **options** and nothing else: the filter, the
//! highlight, the keys, the mouse, disabled items and the optional confirm step
//! are defined here once (TPK-AREQ1 to TPK-AREQ5 of `specs/TUI-PRD.md`,
//! section "Picker Dialog").
//!
//! The view model is pure. It performs no I/O, reads no clock and draws
//! nothing: input arrives as [`PickerInput`] values (built from a key event by
//! [`PickerInput::from_key_event`], or by the host from its own key map) and
//! the result of every input is a [`PickerOutcome`] that tells the host what
//! happened. The renderer in `crate::view::picker` draws a view model and
//! reports the mouse hit zones, so the whole dialog is testable with injected
//! events and a `ratatui` `TestBackend`
//! (`specs/TUI-Testing-Architecture.md`,
//! `specs/Testing-TUI-with-Ratatui-TestBackend.md`).
//!
//! ## Matching (TPK-AREQ2)
//!
//! [`fuzzy_match`] is the single matcher. An item matches when the filter
//! occurs in one of its **match fields** as a substring or as a subsequence,
//! case-insensitively. Substring matches rank above subsequence matches; the
//! others follow by [`MATCHED_CHAR_SCORE`] per matched character plus
//! [`CONSECUTIVE_BONUS`] per consecutive one; equal ranks keep the instance's
//! default order. Items marked `pinned` stay visible below the matches.
//!
//! ## Keys and mouse (TPK-AREQ3)
//!
//! | Input                           | Effect                                         |
//! | ------------------------------- | ---------------------------------------------- |
//! | printable characters, Backspace | edit the filter (filter focus)                 |
//! | Up / Down                       | move the highlight (wraps), in either focus    |
//! | PageUp / PageDown, Home / End   | move by a page / to the first or last item     |
//! | Tab                             | toggle focus between the filter and the list   |
//! | `j` / `k` (list focus)          | move the highlight down / up                   |
//! | `/` (list focus)                | return focus to the filter                     |
//! | Enter                           | choose the highlighted item                    |
//! | Esc                             | close without choosing (or Back, see below)    |
//! | click on an item                | highlight and choose it, as Enter does         |
//! | mouse wheel                     | scroll the list                                |
//!
//! The arrows wrap at the ends of the list because the dialogs this view model
//! replaced did (`tests/overlay_tests.rs`); TPK-AREQ3 does not say either way.
//! Shift+Tab is not in TPK-AREQ3 either; [`PickerInput::from_key_event`] keeps
//! it as "previous", as it was in the old dialogs.
//!
//! ## Disabled items (TPK-AREQ4) and the confirm step (TPK-AREQ5)
//!
//! A disabled item stays in the list, in its place, with its reason. The
//! highlight can rest on it; Enter and a click on it return
//! [`PickerOutcome::Refused`] and the dialog stays open. With
//! [`PickerOptions::confirm`] set, choosing an item enters a confirm state that
//! shows the item and the text the instance supplied for it
//! ([`PickerItem::confirm_text`]); [`PickerOutcome::Chosen`] is emitted only by
//! Confirm.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Color;

use crate::settings::SelectionDialogStyle;

/// How far PageUp and PageDown move the highlight unless the host knows better.
pub const DEFAULT_PAGE_SIZE: usize = 10;
/// Score of a substring match (TPK-AREQ2: "100 for a substring").
pub const SUBSTRING_SCORE: i32 = 100;
/// Score of each matched character of a subsequence match.
pub const MATCHED_CHAR_SCORE: i32 = 10;
/// Bonus for a matched character that directly follows the previous one.
pub const CONSECUTIVE_BONUS: i32 = 5;

/// How a filter occurs in a piece of text. `Substring` ranks above
/// `Subsequence` whatever the scores are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    /// The characters occur in order, with other characters between them.
    Subsequence,
    /// The filter occurs verbatim (ignoring case).
    Substring,
}

/// What orders matches: the kind first, then the score; greater is better.
pub type MatchRank = (MatchKind, i32);

/// The result of matching a filter against one piece of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Substring or subsequence.
    pub kind: MatchKind,
    /// [`SUBSTRING_SCORE`] for a substring, else the character score.
    pub score: i32,
    /// Matched byte ranges of the original text (half-open, on char
    /// boundaries, adjacent matched characters merged into one range).
    pub ranges: Vec<(usize, usize)>,
}

impl FuzzyMatch {
    /// The ordering key: better matches compare greater.
    pub fn rank(&self) -> MatchRank {
        (self.kind, self.score)
    }
}

/// Case folding that keeps one char per char, so positions stay aligned with
/// the original text (`to_lowercase` of e.g. `'İ'` expands to two chars).
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The one fuzzy matcher of the TUI (TPK-AREQ2).
///
/// Matching is case-insensitive. A filter that occurs in `text` as a substring
/// scores [`SUBSTRING_SCORE`] and highlights that occurrence. Otherwise, when
/// the filter's characters occur in `text` in order, the score is
/// [`MATCHED_CHAR_SCORE`] per matched character plus [`CONSECUTIVE_BONUS`] per
/// character that directly follows the previous matched one (greedy,
/// left-to-right, as both matchers this replaced did). Returns `None` when the
/// filter does not match. An empty filter matches everything with no ranges.
pub fn fuzzy_match(text: &str, filter: &str) -> Option<FuzzyMatch> {
    let query: Vec<char> = filter.chars().map(fold).collect();
    if query.is_empty() {
        return Some(FuzzyMatch {
            kind: MatchKind::Substring,
            score: 0,
            ranges: Vec::new(),
        });
    }

    // (byte offset of the char, folded char); the end offset of char `i` is the
    // start of char `i + 1`, or the text length for the last one.
    let chars: Vec<(usize, char)> = text.char_indices().map(|(i, c)| (i, fold(c))).collect();
    let end_of = |i: usize| chars.get(i + 1).map_or(text.len(), |&(offset, _)| offset);

    // Substring: the first occurrence.
    if query.len() <= chars.len() {
        for start in 0..=(chars.len() - query.len()) {
            if chars[start..start + query.len()]
                .iter()
                .map(|&(_, c)| c)
                .eq(query.iter().copied())
            {
                return Some(FuzzyMatch {
                    kind: MatchKind::Substring,
                    score: SUBSTRING_SCORE,
                    ranges: vec![(chars[start].0, end_of(start + query.len() - 1))],
                });
            }
        }
    }

    // Subsequence: greedy left-to-right.
    let mut score = 0;
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut wanted = query.iter().copied().peekable();
    let mut previous_match: Option<usize> = None;
    for (index, &(offset, c)) in chars.iter().enumerate() {
        if wanted.peek() != Some(&c) {
            continue;
        }
        wanted.next();
        score += MATCHED_CHAR_SCORE;
        if previous_match.is_some_and(|previous| previous + 1 == index) {
            score += CONSECUTIVE_BONUS;
            if let Some(last) = ranges.last_mut() {
                last.1 = end_of(index);
            }
        } else {
            ranges.push((offset, end_of(index)));
        }
        previous_match = Some(index);
    }
    wanted.peek().is_none().then_some(FuzzyMatch {
        kind: MatchKind::Subsequence,
        score,
        ranges,
    })
}

/// The colour role of a piece of an item's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTone {
    /// The theme's text colour.
    Text,
    /// The theme's muted colour (`color:muted`).
    Muted,
    /// A fixed colour, for state icons whose colour carries meaning.
    Fixed(Color),
}

/// A styled piece of text of an item's row: the leading icon or a trailing
/// annotation (a counter, a headroom, an ahead/behind count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerSegment {
    /// The text, including any separating space it wants before it.
    pub text: String,
    /// Its colour role.
    pub tone: PickerTone,
}

impl PickerSegment {
    /// A segment in the theme's muted colour.
    pub fn muted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PickerTone::Muted,
        }
    }

    /// A segment in a fixed colour.
    pub fn colored(text: impl Into<String>, color: Color) -> Self {
        Self {
            text: text.into(),
            tone: PickerTone::Fixed(color),
        }
    }
}

/// One item of a picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    /// What choosing the item returns to the host. Unique within a picker.
    pub id: String,
    /// What the row shows.
    pub label: String,
    /// The strings the filter is matched against. They default to the label;
    /// an instance may name others (repository: name, path and URL) and the
    /// label need not be one of them.
    pub match_fields: Vec<String>,
    /// The icon before the label.
    pub leading: Option<PickerSegment>,
    /// Annotations after the label, left to right.
    pub trailing: Vec<PickerSegment>,
    /// Why the item cannot be chosen, in words (TPK-AREQ4). `None`: it can.
    pub disabled_reason: Option<String>,
    /// A pinned item stays visible below the matches while a filter hides it.
    pub pinned: bool,
    /// The text of the confirm step for this item (TPK-AREQ5).
    pub confirm_text: Option<String>,
}

impl PickerItem {
    /// An enabled item matched by its label.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            id: id.into(),
            match_fields: vec![label.clone()],
            label,
            leading: None,
            trailing: Vec::new(),
            disabled_reason: None,
            pinned: false,
            confirm_text: None,
        }
    }

    /// Match the filter against these strings instead of the label.
    pub fn with_match_fields<S: Into<String>>(
        mut self,
        fields: impl IntoIterator<Item = S>,
    ) -> Self {
        self.match_fields = fields.into_iter().map(Into::into).collect();
        self
    }

    /// Set the icon before the label.
    pub fn with_leading(mut self, leading: PickerSegment) -> Self {
        self.leading = Some(leading);
        self
    }

    /// Append an annotation after the label.
    pub fn with_trailing(mut self, segment: PickerSegment) -> Self {
        self.trailing.push(segment);
        self
    }

    /// Mark the item disabled, with the reason in words.
    pub fn disabled(mut self, reason: impl Into<String>) -> Self {
        self.disabled_reason = Some(reason.into());
        self
    }

    /// Keep the item visible below the matches while a filter hides it.
    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }

    /// Set the text the confirm step shows for this item.
    pub fn with_confirm_text(mut self, text: impl Into<String>) -> Self {
        self.confirm_text = Some(text.into());
        self
    }

    /// Whether the item can be chosen.
    pub fn is_enabled(&self) -> bool {
        self.disabled_reason.is_none()
    }
}

/// The style a picker is drawn in (`tui.selection-dialog-style`, TPK-AREQ1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerStyle {
    /// A centred dialog with a shadow, over the dimmed screen.
    #[default]
    Modal,
    /// A dialog over the control that opened it.
    Inline,
}

impl PickerStyle {
    /// The style the user's `tui.selection-dialog-style` setting selects for
    /// an instance whose designers prescribe `instance_default`.
    pub fn resolve(setting: &SelectionDialogStyle, instance_default: PickerStyle) -> PickerStyle {
        match setting {
            SelectionDialogStyle::Modal => PickerStyle::Modal,
            SelectionDialogStyle::Inline => PickerStyle::Inline,
            SelectionDialogStyle::Default => instance_default,
        }
    }
}

/// What an instance configures about its picker besides the items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerOptions {
    /// The dialog's title.
    pub title: String,
    /// What the empty filter box says.
    pub placeholder: String,
    /// Shown while the items load.
    pub loading_text: String,
    /// Shown when the picker has no items at all.
    pub empty_text: String,
    /// Shown when the filter hides every item.
    pub no_match_text: String,
    /// Key hints between "Enter Select" and "Esc Cancel", as `(key, action)`.
    pub extra_hints: Vec<(String, String)>,
    /// The label of a button next to the filter box (the branch dialog's
    /// "+ New"); clicking it yields [`PickerOutcome::HeaderAction`].
    pub header_action: Option<String>,
    /// Whether choosing an item asks for confirmation first (TPK-AREQ5).
    pub confirm: bool,
    /// The style the instance prescribes when the user's setting is `default`.
    pub default_style: PickerStyle,
    /// How far PageUp and PageDown move the highlight.
    pub page_size: usize,
}

impl PickerOptions {
    /// Options with generic texts, no confirm step and the modal style.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            placeholder: "Type to search...".to_string(),
            loading_text: "Loading...".to_string(),
            empty_text: "Nothing to choose from.".to_string(),
            no_match_text: "No matches.".to_string(),
            extra_hints: Vec::new(),
            header_action: None,
            confirm: false,
            default_style: PickerStyle::Modal,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }
}

/// Where keyboard focus is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerFocus {
    /// The filter box (the state the dialog opens in).
    #[default]
    Filter,
    /// The list.
    List,
}

/// Whether the items are available.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PickerLoad {
    /// The items are in.
    #[default]
    Ready,
    /// The items are being loaded.
    Loading,
    /// Loading the items failed; the message replaces the list.
    Failed(String),
}

/// A mouse hit zone of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerHit {
    /// A visible row, by its index among [`PickerViewModel::rows`].
    Row(usize),
    /// The filter box.
    Filter,
    /// The header action button ([`PickerOptions::header_action`]).
    HeaderAction,
    /// The Confirm action of the confirm step.
    Confirm,
    /// The Back action of the confirm step.
    Back,
}

/// One input of the dialog, independent of how the host received it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerInput {
    /// A printable character.
    Char(char),
    /// Delete the last character of the filter.
    Backspace,
    /// Clear the filter.
    ClearFilter,
    /// Move the highlight up (wraps).
    Up,
    /// Move the highlight down (wraps).
    Down,
    /// Move the highlight up by a page.
    PageUp,
    /// Move the highlight down by a page.
    PageDown,
    /// Move the highlight to the first item.
    Home,
    /// Move the highlight to the last item.
    End,
    /// Move focus between the filter box and the list.
    ToggleFocus,
    /// Choose the highlighted item (or Confirm).
    Activate,
    /// Close the dialog (or Back).
    Dismiss,
    /// A click on a hit zone.
    Click(PickerHit),
    /// A mouse-wheel scroll by this many rows (positive: down).
    Scroll(i32),
}

impl PickerInput {
    /// The default key map of TPK-AREQ3. Hosts with configurable key bindings
    /// build the inputs from their own operations instead.
    pub fn from_key_event(key: &KeyEvent) -> Option<PickerInput> {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(PickerInput::ClearFilter)
            }
            KeyCode::Char(c) if plain => Some(PickerInput::Char(c)),
            KeyCode::Backspace => Some(PickerInput::Backspace),
            KeyCode::Up => Some(PickerInput::Up),
            KeyCode::Down => Some(PickerInput::Down),
            KeyCode::PageUp => Some(PickerInput::PageUp),
            KeyCode::PageDown => Some(PickerInput::PageDown),
            KeyCode::Home => Some(PickerInput::Home),
            KeyCode::End => Some(PickerInput::End),
            KeyCode::Tab => Some(PickerInput::ToggleFocus),
            // Not in TPK-AREQ3; "previous", as in the dialogs this replaced.
            KeyCode::BackTab => Some(PickerInput::Up),
            KeyCode::Enter => Some(PickerInput::Activate),
            KeyCode::Esc => Some(PickerInput::Dismiss),
            _ => None,
        }
    }
}

/// What an input did, for the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerOutcome {
    /// The picker has nothing to do with this input (an empty list for Enter, a
    /// character with list focus, a key in the confirm step). The host may
    /// handle it, for example by accepting the typed text as a free-text value.
    Ignored,
    /// The state changed (or the input was absorbed); redraw.
    Updated,
    /// The operator chose the item with this id. Nothing is emitted before
    /// that: with a confirm step this is the result of Confirm.
    Chosen(String),
    /// Enter or a click on a disabled item: nothing is chosen and the dialog
    /// stays open (TPK-AREQ4).
    Refused,
    /// The operator closed the dialog without choosing.
    Closed,
    /// The header action button was clicked.
    HeaderAction,
}

/// A visible row: an item that passes the filter, with where the filter
/// matched in its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerRow {
    /// Index into [`PickerViewModel::items`].
    pub item_index: usize,
    /// Byte ranges of the label to highlight; empty when the filter is empty
    /// or does not match the label itself.
    pub label_ranges: Vec<(usize, usize)>,
}

/// The first and one-past-last index of the rows that are drawn when
/// `height` rows are available and `highlight` must stay visible. All rows
/// are drawn when they fit; otherwise the window centres on the highlight and
/// is clamped to the list (the rule of the dialogs this view model replaced).
pub fn visible_window(total: usize, height: usize, highlight: usize) -> (usize, usize) {
    if total <= height {
        return (0, total);
    }
    let start = highlight.saturating_sub(height / 2).min(total - height);
    (start, start + height)
}

/// The picker view model. See the module documentation.
#[derive(Debug, Clone, PartialEq)]
pub struct PickerViewModel {
    options: PickerOptions,
    items: Vec<PickerItem>,
    filter: String,
    rows: Vec<PickerRow>,
    highlight: usize,
    focus: PickerFocus,
    load: PickerLoad,
    /// Id of the item whose confirm step is showing.
    confirming: Option<String>,
}

impl PickerViewModel {
    /// A picker over `items` in their default order (the order given).
    pub fn new(options: PickerOptions, items: Vec<PickerItem>) -> Self {
        let mut picker = Self {
            options,
            items,
            filter: String::new(),
            rows: Vec::new(),
            highlight: 0,
            focus: PickerFocus::Filter,
            load: PickerLoad::Ready,
            confirming: None,
        };
        picker.refilter();
        picker
    }

    // ---- accessors --------------------------------------------------------

    /// The instance's options.
    pub fn options(&self) -> &PickerOptions {
        &self.options
    }

    /// All items, in the default order.
    pub fn items(&self) -> &[PickerItem] {
        &self.items
    }

    /// The filter text.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Where keyboard focus is.
    pub fn focus(&self) -> PickerFocus {
        self.focus
    }

    /// The loading state.
    pub fn load_state(&self) -> &PickerLoad {
        &self.load
    }

    /// The visible rows, in display order.
    pub fn rows(&self) -> &[PickerRow] {
        &self.rows
    }

    /// The item shown in visible row `row`.
    pub fn row_item(&self, row: usize) -> Option<&PickerItem> {
        self.rows.get(row).map(|r| &self.items[r.item_index])
    }

    /// The visible items, in display order.
    pub fn visible_items(&self) -> impl Iterator<Item = &PickerItem> {
        self.rows.iter().map(|row| &self.items[row.item_index])
    }

    /// The highlighted row (an index among [`Self::rows`]).
    pub fn highlight(&self) -> usize {
        self.highlight
    }

    /// The highlighted item, if any row is visible.
    pub fn highlighted_item(&self) -> Option<&PickerItem> {
        self.row_item(self.highlight)
    }

    /// The reason of the highlighted item when it is disabled: what the hint
    /// line shows.
    pub fn highlighted_disabled_reason(&self) -> Option<&str> {
        self.highlighted_item().and_then(|item| item.disabled_reason.as_deref())
    }

    /// The item whose confirm step is showing.
    pub fn confirming_item(&self) -> Option<&PickerItem> {
        let id = self.confirming.as_deref()?;
        self.items.iter().find(|item| item.id == id)
    }

    /// Whether the confirm step is showing.
    pub fn is_confirming(&self) -> bool {
        self.confirming.is_some()
    }

    // ---- state changes by the host ---------------------------------------

    /// Replace the items (for example when an asynchronous load completes).
    /// The filter, the focus and the highlighted item (by id) are kept where
    /// they still apply, and the load state becomes `Ready`.
    pub fn set_items(&mut self, items: Vec<PickerItem>) {
        let highlighted = self.highlighted_item().map(|item| item.id.clone());
        self.items = items;
        self.load = PickerLoad::Ready;
        self.refilter();
        if let Some(id) = highlighted {
            self.highlight_id(&id);
        }
        if self.confirming_item().is_none() {
            self.confirming = None;
        }
    }

    /// Show or clear the loading state.
    pub fn set_loading(&mut self, loading: bool) {
        self.load = if loading {
            PickerLoad::Loading
        } else {
            PickerLoad::Ready
        };
    }

    /// Show a failed load's message in place of the list.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.load = PickerLoad::Failed(message.into());
    }

    /// Replace the filter text (for example to restore it) and refilter.
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
        self.refilter();
    }

    /// Highlight the visible item with this id. Returns whether it is visible.
    pub fn highlight_id(&mut self, id: &str) -> bool {
        match self.rows.iter().position(|row| self.items[row.item_index].id == id) {
            Some(row) => {
                self.highlight = row;
                true
            }
            None => false,
        }
    }

    /// Set how far PageUp and PageDown move (the host may set it from the
    /// number of rows it has room for).
    pub fn set_page_size(&mut self, page_size: usize) {
        self.options.page_size = page_size.max(1);
    }

    // ---- input ------------------------------------------------------------

    /// Apply one input and report what it did.
    pub fn handle(&mut self, input: PickerInput) -> PickerOutcome {
        if self.confirming.is_some() {
            return self.handle_confirming(input);
        }
        match input {
            PickerInput::Char(c) => match self.focus {
                PickerFocus::Filter => {
                    self.filter.push(c);
                    self.refilter();
                    PickerOutcome::Updated
                }
                PickerFocus::List => match c {
                    'j' => self.step(1, true),
                    'k' => self.step(-1, true),
                    '/' => {
                        self.focus = PickerFocus::Filter;
                        PickerOutcome::Updated
                    }
                    // Not text and not a list key: the list takes nothing else.
                    _ => PickerOutcome::Ignored,
                },
            },
            // Editing is the filter box's: with focus on the list Backspace
            // is not text and does nothing (TPK-AREQ3).
            PickerInput::Backspace if self.focus == PickerFocus::List => PickerOutcome::Ignored,
            PickerInput::Backspace => {
                if self.filter.pop().is_some() {
                    self.refilter();
                }
                PickerOutcome::Updated
            }
            PickerInput::ClearFilter => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.refilter();
                }
                PickerOutcome::Updated
            }
            PickerInput::Up => self.step(-1, true),
            PickerInput::Down => self.step(1, true),
            PickerInput::PageUp => self.step(-(self.options.page_size as i64), false),
            PickerInput::PageDown => self.step(self.options.page_size as i64, false),
            PickerInput::Home => self.jump(0),
            PickerInput::End => self.jump(self.rows.len().saturating_sub(1)),
            PickerInput::ToggleFocus => {
                self.focus = match self.focus {
                    PickerFocus::Filter => PickerFocus::List,
                    PickerFocus::List => PickerFocus::Filter,
                };
                PickerOutcome::Updated
            }
            PickerInput::Activate => self.activate(),
            PickerInput::Dismiss => PickerOutcome::Closed,
            PickerInput::Click(hit) => self.click(hit),
            PickerInput::Scroll(rows) => self.step(i64::from(rows), false),
        }
    }

    /// Input while the confirm step shows: Enter and Confirm complete the
    /// choice, Esc and Back return to the list with the filter and highlight as
    /// they were, and nothing else does anything.
    fn handle_confirming(&mut self, input: PickerInput) -> PickerOutcome {
        match input {
            PickerInput::Activate | PickerInput::Click(PickerHit::Confirm) => {
                match self.confirming.take() {
                    Some(id) => PickerOutcome::Chosen(id),
                    None => PickerOutcome::Ignored,
                }
            }
            PickerInput::Dismiss | PickerInput::Click(PickerHit::Back) => {
                self.confirming = None;
                PickerOutcome::Updated
            }
            _ => PickerOutcome::Ignored,
        }
    }

    fn click(&mut self, hit: PickerHit) -> PickerOutcome {
        match hit {
            PickerHit::Row(row) if row < self.rows.len() => {
                self.highlight = row;
                self.activate()
            }
            PickerHit::Row(_) => PickerOutcome::Ignored,
            PickerHit::Filter => {
                self.focus = PickerFocus::Filter;
                PickerOutcome::Updated
            }
            PickerHit::HeaderAction => PickerOutcome::HeaderAction,
            // The confirm actions exist only while confirming.
            PickerHit::Confirm | PickerHit::Back => PickerOutcome::Ignored,
        }
    }

    fn activate(&mut self) -> PickerOutcome {
        let Some(item) = self.highlighted_item() else {
            return PickerOutcome::Ignored;
        };
        if !item.is_enabled() {
            return PickerOutcome::Refused;
        }
        let id = item.id.clone();
        if self.options.confirm {
            self.confirming = Some(id);
            PickerOutcome::Updated
        } else {
            PickerOutcome::Chosen(id)
        }
    }

    /// Move the highlight by `delta` rows. `wrap` makes the arrows and `j`/`k`
    /// wrap around the ends; pages and the wheel stop at them.
    fn step(&mut self, delta: i64, wrap: bool) -> PickerOutcome {
        let count = self.rows.len();
        if count == 0 {
            return PickerOutcome::Ignored;
        }
        let target = self.highlight as i64 + delta;
        self.highlight = if wrap {
            target.rem_euclid(count as i64) as usize
        } else {
            target.clamp(0, count as i64 - 1) as usize
        };
        PickerOutcome::Updated
    }

    fn jump(&mut self, row: usize) -> PickerOutcome {
        if self.rows.is_empty() {
            return PickerOutcome::Ignored;
        }
        self.highlight = row;
        PickerOutcome::Updated
    }

    // ---- filtering ---------------------------------------------------------

    /// Recompute the visible rows from the items and the filter, and put the
    /// highlight on the first row (the best match).
    fn refilter(&mut self) {
        self.highlight = 0;
        if self.filter.is_empty() {
            self.rows = (0..self.items.len())
                .map(|item_index| PickerRow {
                    item_index,
                    label_ranges: Vec::new(),
                })
                .collect();
            return;
        }

        let mut matches: Vec<(PickerRow, MatchRank)> = Vec::new();
        let mut pinned_rest: Vec<usize> = Vec::new();
        for (item_index, item) in self.items.iter().enumerate() {
            // The item's rank is that of its best match field; the first of
            // equally good fields wins.
            let best = item
                .match_fields
                .iter()
                .filter_map(|field| fuzzy_match(field, &self.filter))
                .fold(None::<FuzzyMatch>, |best, candidate| match best {
                    Some(best) if best.rank() >= candidate.rank() => Some(best),
                    _ => Some(candidate),
                });
            match best {
                Some(best) => {
                    // The highlight is drawn on the label, so it comes from
                    // matching the label itself (which may be none of the
                    // match fields, or match worse than another field).
                    let label_ranges = fuzzy_match(&item.label, &self.filter)
                        .map(|m| m.ranges)
                        .unwrap_or_default();
                    matches.push((
                        PickerRow {
                            item_index,
                            label_ranges,
                        },
                        best.rank(),
                    ));
                }
                None if item.pinned => pinned_rest.push(item_index),
                None => {}
            }
        }
        // Stable: equal ranks keep the default order.
        matches.sort_by(|a, b| b.1.cmp(&a.1));

        self.rows = matches
            .into_iter()
            .map(|(row, _)| row)
            .chain(pinned_rest.into_iter().map(|item_index| PickerRow {
                item_index,
                label_ranges: Vec::new(),
            }))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> PickerItem {
        PickerItem::new(id, id)
    }

    #[test]
    fn substring_is_case_insensitive_and_reports_byte_ranges() {
        let m = fuzzy_match("Hello World", "WORLD").unwrap();
        assert_eq!(m.kind, MatchKind::Substring);
        assert_eq!(m.score, SUBSTRING_SCORE);
        assert_eq!(m.ranges, vec![(6, 11)]);
    }

    #[test]
    fn subsequence_scores_and_merges_consecutive_characters() {
        // In "fix/tracker" f is at 0, t at 4 and r at 5, the last two consecutive.
        let m = fuzzy_match("fix/tracker", "ftr").unwrap();
        assert_eq!(m.kind, MatchKind::Subsequence);
        assert_eq!(m.score, 10 + 10 + 10 + 5);
        assert_eq!(m.ranges, vec![(0, 1), (4, 6)]);
    }

    #[test]
    fn no_match_when_characters_are_missing_or_out_of_order() {
        assert!(fuzzy_match("hello", "xyz").is_none());
        assert!(fuzzy_match("abc", "cba").is_none());
        assert!(fuzzy_match("", "a").is_none());
    }

    #[test]
    fn empty_filter_matches_everything_without_ranges() {
        let m = fuzzy_match("anything", "").unwrap();
        assert!(m.ranges.is_empty());
    }

    #[test]
    fn ranges_stay_on_char_boundaries_for_multibyte_text() {
        let text = "café-ünï";
        for filter in ["é", "cf", "ünï", "ü", "n"] {
            let m = fuzzy_match(text, filter).unwrap();
            for (start, end) in m.ranges {
                assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
                assert!(start < end);
            }
        }
        // Case folding that changes the byte length must not shift offsets.
        let m = fuzzy_match("İstanbul", "stan").unwrap();
        assert_eq!(&"İstanbul"[m.ranges[0].0..m.ranges[0].1], "stan");
    }

    #[test]
    fn filter_longer_than_text_does_not_match_or_panic() {
        assert!(fuzzy_match("ab", "abc").is_none());
    }

    #[test]
    fn substring_ranks_above_a_higher_scoring_subsequence() {
        // A 12-character consecutive subsequence cannot occur without being a
        // substring, but a long scattered one outscores 100 by character count.
        let filter = "abcdefghijkl";
        let scattered = "a-b-c-d-e-f-g-h-i-j-k-l";
        let mut picker = PickerViewModel::new(
            PickerOptions::new("t"),
            vec![
                PickerItem::new("scattered", scattered),
                PickerItem::new("exact", filter),
            ],
        );
        picker.set_filter(filter);
        let order: Vec<&str> = picker.visible_items().map(|i| i.id.as_str()).collect();
        assert_eq!(order, vec!["exact", "scattered"]);
        assert!(fuzzy_match(scattered, filter).unwrap().score > SUBSTRING_SCORE);
    }

    #[test]
    fn equal_ranks_keep_the_default_order() {
        let mut picker = PickerViewModel::new(
            PickerOptions::new("t"),
            vec![item("b-x"), item("a-x"), item("c-x")],
        );
        picker.set_filter("x");
        let order: Vec<&str> = picker.visible_items().map(|i| i.id.as_str()).collect();
        assert_eq!(order, vec!["b-x", "a-x", "c-x"]);
    }

    #[test]
    fn pinned_items_stay_visible_below_the_matches() {
        let mut picker = PickerViewModel::new(
            PickerOptions::new("t"),
            vec![item("one"), item("two").pinned(), item("three")],
        );
        picker.set_filter("three");
        let order: Vec<&str> = picker.visible_items().map(|i| i.id.as_str()).collect();
        assert_eq!(order, vec!["three", "two"]);
    }

    #[test]
    fn visible_window_shows_everything_that_fits_and_centres_otherwise() {
        assert_eq!(visible_window(3, 5, 2), (0, 3));
        assert_eq!(visible_window(10, 4, 0), (0, 4));
        assert_eq!(visible_window(10, 4, 5), (3, 7));
        assert_eq!(visible_window(10, 4, 9), (6, 10));
        assert_eq!(visible_window(0, 4, 0), (0, 0));
    }

    #[test]
    fn set_items_keeps_the_filter_and_the_highlighted_item() {
        let mut picker = PickerViewModel::new(
            PickerOptions::new("t"),
            vec![item("ax"), item("bx"), item("cx")],
        );
        picker.set_filter("x");
        picker.handle(PickerInput::Down);
        assert_eq!(picker.highlighted_item().unwrap().id, "bx");
        picker.set_items(vec![item("zx"), item("ax"), item("bx")]);
        assert_eq!(picker.filter(), "x");
        assert_eq!(picker.highlighted_item().unwrap().id, "bx");
        assert_eq!(*picker.load_state(), PickerLoad::Ready);
    }

    #[test]
    fn ctrl_chords_are_not_text() {
        use crossterm::event::{KeyEvent, KeyModifiers};
        let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(PickerInput::from_key_event(&ctrl_n), None);
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            PickerInput::from_key_event(&ctrl_u),
            Some(PickerInput::ClearFilter)
        );
    }
}
