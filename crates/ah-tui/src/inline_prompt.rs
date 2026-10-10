// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inline (non-alternate-screen) task prompt editor.
//!
//! This is the third task-prompt input path, alongside `--prompt`/`--prompt-file`
//! and launching `$EDITOR`. It renders *in place* below the shell prompt — like
//! `git commit` in a terminal — instead of taking over the screen, so the
//! scrollback above it stays intact and visible after the editor exits.
//!
//! # Why this works without an alternate screen
//!
//! ratatui (pinned at 0.29 in this workspace) supports this natively via
//! [`Viewport::Inline`]. Two properties of that mode are what this module relies
//! on:
//!
//! - [`Terminal::with_options`] with `Viewport::Inline(h)` reads the *live* cursor
//!   position and appends blank lines to carve an `h`-row viewport out of the
//!   bottom of the terminal, below whatever is already on screen. Nothing above
//!   the viewport is touched, so scrollback is preserved.
//! - `EnterAlternateScreen` is never emitted. Raw mode alone is enough; the
//!   editor draws into real terminal rows. (Compare ratatui's own
//!   `init_with_options`, which enables raw mode but deliberately skips the
//!   alternate screen, unlike `init`.)
//!
//! On exit, [`Terminal::clear`] for an inline viewport only clears from the
//! viewport's first row downward, so the editor's chrome is erased and the
//! cursor is left exactly where the viewport began.
//!
//! # Reuse
//!
//! This is deliberately *not* a hand-rolled line editor. It drives the exact same
//! two components the dashboard's task-entry card uses:
//!
//! - [`tui_textarea::TextArea`] for text editing, and
//! - [`InlineAutocomplete`] for completions, with the same
//!   [`Trigger`](crate::view_model::autocomplete::Trigger) set (`/`, `~`, `@`,
//!   `` ` ``), rendered by the same
//!   [`render_autocomplete`]/[`render_autocomplete_ghost`] functions.
//!
//! No autocomplete logic is reimplemented here. `InlineAutocomplete` already
//! exposed a self-contained key handler (`handle_key_event`) over
//! `(&KeyEvent, &mut TextArea, &mut bool)`, which the dashboard does not use
//! (it hand-rolls routing through its own keybinding layer). This module is the
//! first production consumer of it.
//!
//! # Known constraint: fixed viewport height
//!
//! ratatui 0.29 fixes the inline height at `Terminal` construction. There is no
//! public viewport setter, and `Terminal::resize` recomputes geometry from the
//! *stored* `Viewport::Inline(height)`. A "grows as you type" editor would
//! therefore require dropping and rebuilding the `Terminal` on every height
//! change. We instead pick a height once (see [`DEFAULT_INLINE_HEIGHT`]) and let
//! the text area scroll internally. Terminal resizes are still handled, via
//! [`Terminal::autoresize`].

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{Terminal, TerminalOptions, Viewport};
use tui_textarea::TextArea;

use crate::theme::Theme;
use crate::tui_config::TuiConfig;
use crate::view::autocomplete::{render_autocomplete, render_autocomplete_ghost};
use crate::view::hit_test::HitTestRegistry;
use crate::view_model::MouseAction;
use crate::view_model::autocomplete::{
    AutocompleteDependencies, AutocompleteKeyResult, InlineAutocomplete,
};

/// Rows the inline viewport occupies by default, including the key-hint footer.
///
/// Chosen as a compromise: tall enough that the completion dropdown usually has
/// room below the caret, short enough that it still reads as an inline prompt
/// rather than a takeover. See the module docs on the fixed-height constraint.
pub const DEFAULT_INLINE_HEIGHT: u16 = 8;

/// Smallest usable viewport: one edit row plus the footer.
const MIN_INLINE_HEIGHT: u16 = 3;

/// How long to wait for input before servicing debounced autocomplete work.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// What the user asked for when the inline editor exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlinePromptOutcome {
    /// The user accepted the buffer. The payload is the raw text, which still
    /// needs the caller's usual comment-stripping/normalization pass.
    Submitted(String),
    /// The user aborted (Ctrl+C). Callers should treat this exactly like an
    /// empty prompt, which is the documented abort path for `ah task`.
    Aborted,
}

/// Errors specific to driving the inline editor.
#[derive(Debug, thiserror::Error)]
pub enum InlinePromptError {
    /// stdin/stdout is not a terminal, so there is nothing to render into.
    #[error("Inline prompt editor requires an interactive terminal")]
    NotATerminal,
    /// Terminal setup, drawing, or teardown failed.
    #[error("Inline prompt editor terminal error: {0}")]
    Io(#[from] io::Error),
}

/// Everything the inline editor needs to run.
#[derive(Debug, Clone)]
pub struct InlinePromptRequest {
    /// Repository root, used to build the autocomplete workspace providers.
    pub repo_root: PathBuf,
    /// Plain-text lines printed into scrollback *above* the viewport before the
    /// editor starts, so they persist after it exits.
    ///
    /// Unlike the `$EDITOR` path, these are not comment-prefixed and are never
    /// part of the edited buffer, so there is nothing for the caller's
    /// comment-stripping pass to remove.
    pub header: Vec<String>,
    /// Initial editable content (e.g. the configured `task-template`).
    pub initial: Option<String>,
    /// Override the viewport height. Clamped to the terminal.
    pub height: Option<u16>,
    /// User TUI config, used for theming and autocomplete preferences.
    pub tui_config: Option<TuiConfig>,
}

impl InlinePromptRequest {
    /// Create a request rooted at `repo_root` with no header or template.
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            header: Vec::new(),
            initial: None,
            height: None,
            tui_config: None,
        }
    }

    /// Set the scrollback header lines.
    pub fn with_header(mut self, header: Vec<String>) -> Self {
        self.header = header;
        self
    }

    /// Set the initial editable content.
    pub fn with_initial(mut self, initial: Option<String>) -> Self {
        self.initial = initial;
        self
    }

    /// Set the user TUI config (theme + autocomplete preferences).
    pub fn with_tui_config(mut self, tui_config: Option<TuiConfig>) -> Self {
        self.tui_config = tui_config;
        self
    }
}

/// Restores terminal state on every exit path, including panics.
struct RawModeGuard {
    bracketed_paste: bool,
}

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        // Bracketed paste lets multi-line pastes arrive as one `Event::Paste`
        // instead of a storm of key events (which would each retrigger an
        // autocomplete search). Not fatal if the terminal refuses it.
        let bracketed_paste =
            crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste).is_ok();
        Ok(Self { bracketed_paste })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.bracketed_paste {
            let _ = crossterm::execute!(io::stdout(), crossterm::event::DisableBracketedPaste);
        }
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Decide how tall the inline viewport should be.
///
/// Always leaves at least one row of the terminal outside the viewport so the
/// shell prompt that follows has somewhere to land.
fn resolve_height(requested: Option<u16>, terminal_height: u16) -> u16 {
    let ceiling = terminal_height.saturating_sub(1).max(MIN_INLINE_HEIGHT);
    requested.unwrap_or(DEFAULT_INLINE_HEIGHT).clamp(MIN_INLINE_HEIGHT, ceiling)
}

/// Build the autocomplete engine for `repo_root`.
///
/// Falls back to a dependency-free instance when the repository cannot be
/// opened: the editor must still work for typing even if completions cannot.
fn build_autocomplete(repo_root: &Path, settings: crate::settings::Settings) -> InlineAutocomplete {
    use std::sync::Arc;

    match ah_repo::VcsRepo::new(repo_root)
        .ok()
        .and_then(|repo| AutocompleteDependencies::from_vcs_repo(repo, settings).ok())
    {
        Some(deps) => InlineAutocomplete::with_dependencies(Arc::new(deps)),
        None => {
            tracing::debug!(
                repo_root = %repo_root.display(),
                "inline prompt: no VCS repo, completions limited to filesystem paths"
            );
            InlineAutocomplete::new_for_test()
        }
    }
}

/// Run the inline task-prompt editor.
///
/// This blocks the calling thread and drives raw-mode terminal input, so async
/// callers must run it on a blocking thread (e.g. `tokio::task::spawn_blocking`).
/// Doing so also keeps the async runtime free to service the background
/// workspace file indexing that `@` completion kicks off.
pub fn read_task_prompt_inline(
    request: InlinePromptRequest,
) -> Result<InlinePromptOutcome, InlinePromptError> {
    use std::io::IsTerminal;

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(InlinePromptError::NotATerminal);
    }

    let tui_config = request.tui_config.clone().unwrap_or_default();
    let theme = Theme::from_tui_config(&tui_config).unwrap_or_else(|err| {
        tracing::warn!("inline prompt: falling back to default theme: {err}");
        Theme::default()
    });

    // The header is printed as ordinary terminal output *before* the viewport is
    // created, so `compute_inline_size` carves the viewport out below it and the
    // header survives in scrollback after the editor exits.
    {
        let mut out = io::stdout();
        for line in &request.header {
            writeln!(out, "{line}")?;
        }
        out.flush()?;
    }

    let _guard = RawModeGuard::enter()?;

    let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
    let terminal_height = crossterm::terminal::size().map(|(_, h)| h).unwrap_or(24);
    let height = resolve_height(request.height, terminal_height);

    // NOTE: `Viewport::Inline` — not `Fullscreen` — and no `EnterAlternateScreen`
    // anywhere. This is what keeps the editor inline and the scrollback intact.
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )?;

    let mut textarea = build_textarea(request.initial.as_deref());
    // Load the user's real settings, exactly as the dashboard does, so keybinding
    // and autocomplete preferences match.
    let mut settings = crate::settings::Settings::from_config().unwrap_or_else(|err| {
        tracing::warn!("inline prompt: falling back to default settings: {err}");
        crate::settings::Settings::default()
    });
    // `InlineAutocomplete::with_dependencies` starts suspended — every trigger
    // dead — unless `workspace_suggestions` is on, and that flag is `Some(false)`
    // in both `Settings::default()` and `Settings::from_config()`: nothing in
    // production ever writes it, only tests do. Completions are the whole point
    // of this editor, so opt in explicitly rather than shipping a prompt whose
    // advertised `@`/`/`/`~`/`` ` `` triggers silently do nothing.
    settings.workspace_suggestions = Some(true);
    let mut autocomplete = build_autocomplete(&request.repo_root, settings);
    let mut needs_redraw = true;

    // Seed completion state from the template content so `@`/`/` tokens already
    // present in the template behave the same as freshly typed ones.
    autocomplete.after_textarea_change(&textarea, &mut needs_redraw);

    let outcome = run_event_loop(
        &mut terminal,
        &mut textarea,
        &mut autocomplete,
        &theme,
        &mut needs_redraw,
    );

    // Erase the editor chrome. For an inline viewport this clears from the
    // viewport's top row down and leaves the cursor there, so the header above
    // stays put and subsequent output continues from where the editor began.
    let _ = terminal.clear();
    let _ = terminal.show_cursor();
    drop(terminal);
    // `_guard` restores raw mode / bracketed paste here.
    drop(_guard);
    let _ = io::stdout().flush();

    outcome
}

/// Create the text area, seeded with `initial`, styled to blend with the shell.
fn build_textarea(initial: Option<&str>) -> TextArea<'static> {
    let mut textarea = match initial {
        Some(text) if !text.is_empty() => {
            TextArea::new(text.replace("\r\n", "\n").split('\n').map(str::to_owned).collect())
        }
        _ => TextArea::default(),
    };
    // Deliberately no `Block`/border and no background fill: the editor should
    // look like terminal input continuing the scrollback, not a dialog. Leaving
    // the cursor line unstyled keeps the user's own terminal colors.
    textarea.set_cursor_line_style(Style::default());
    textarea.set_placeholder_text("Describe the task for the agent...");
    textarea
}

/// The input/redraw loop. Split out so the terminal teardown above always runs.
fn run_event_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    textarea: &mut TextArea<'static>,
    autocomplete: &mut InlineAutocomplete,
    theme: &Theme,
    needs_redraw: &mut bool,
) -> Result<InlinePromptOutcome, InlinePromptError> {
    loop {
        if *needs_redraw {
            draw(terminal, textarea, autocomplete, theme)?;
            *needs_redraw = false;
        }

        if event::poll(POLL_INTERVAL)? {
            match event::read()? {
                Event::Key(key) => {
                    // Windows and some terminals report press *and* release.
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }
                    match handle_key(key, textarea, autocomplete, needs_redraw) {
                        KeyOutcome::Continue => {}
                        KeyOutcome::Submit => {
                            return Ok(InlinePromptOutcome::Submitted(textarea.lines().join("\n")));
                        }
                        KeyOutcome::Abort => return Ok(InlinePromptOutcome::Aborted),
                    }
                }
                Event::Paste(text) => {
                    autocomplete.notify_text_input();
                    textarea.insert_str(text.replace("\r\n", "\n"));
                    autocomplete.after_textarea_change(textarea, needs_redraw);
                    *needs_redraw = true;
                }
                Event::Resize(_, _) => {
                    // Inline viewports do get recomputed on resize: `autoresize`
                    // re-derives the viewport origin from the previous cursor
                    // offset, so the editor stays anchored.
                    terminal.autoresize()?;
                    *needs_redraw = true;
                }
                _ => {}
            }
        }

        // Debounced searches (`@` file lookup, backtick command palette) and
        // background index completion both surface through `tick`.
        if autocomplete.tick() {
            *needs_redraw = true;
        }
    }
}

/// What a key press means for the loop.
enum KeyOutcome {
    Continue,
    Submit,
    Abort,
}

/// Route one key press: autocomplete first, then the editor.
fn handle_key(
    key: KeyEvent,
    textarea: &mut TextArea<'static>,
    autocomplete: &mut InlineAutocomplete,
    needs_redraw: &mut bool,
) -> KeyOutcome {
    // Ctrl+C always aborts, even with the dropdown open.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return KeyOutcome::Abort;
    }

    // Submit: Ctrl+D (EOF, as in `git commit` without an editor) or Alt+Enter.
    // Plain Enter deliberately inserts a newline — this is a multi-line prompt —
    // except that the autocomplete handler below claims Enter to commit a
    // highlighted completion, matching the dashboard.
    let is_submit = (key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char('d'))
        || (key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Enter);
    if is_submit {
        return KeyOutcome::Submit;
    }

    // Reuse the dashboard's completion key handling verbatim: Up/Down/PageUp/
    // PageDown navigate, Tab/Enter commit, Esc dismisses, and Tab accepts the
    // inline ghost suggestion when the dropdown is closed.
    match autocomplete.handle_key_event(&key, textarea, needs_redraw) {
        AutocompleteKeyResult::Consumed { text_changed } => {
            if text_changed {
                autocomplete.after_textarea_change(textarea, needs_redraw);
            }
            *needs_redraw = true;
            return KeyOutcome::Continue;
        }
        AutocompleteKeyResult::Ignored => {}
    }

    // Horizontal/line motion should hide the ghost until the user types again,
    // mirroring the dashboard's behavior.
    if matches!(
        key.code,
        KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
    ) {
        autocomplete.suppress_ghost_until_input(needs_redraw);
    }

    if is_text_input(&key) {
        autocomplete.notify_text_input();
    }

    if textarea.input(key) {
        autocomplete.after_textarea_change(textarea, needs_redraw);
        *needs_redraw = true;
    }

    KeyOutcome::Continue
}

/// Whether this key inserts or removes text (as opposed to pure navigation).
fn is_text_input(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete | KeyCode::Enter | KeyCode::Tab
    )
}

/// Render one frame into the inline viewport.
fn draw(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    textarea: &TextArea<'static>,
    autocomplete: &InlineAutocomplete,
    theme: &Theme,
) -> io::Result<()> {
    terminal.draw(|frame| {
        // For an inline viewport this is the viewport rect, and its `y` is the
        // viewport's first row on the real terminal — not 0.
        let area = frame.area();
        let [edit_area, footer_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);

        frame.render_widget(textarea, edit_area);
        frame.render_widget(footer(theme), footer_area);

        if let Some(ghost) = autocomplete.ghost_state() {
            render_autocomplete_ghost(frame, edit_area, textarea, ghost, theme);
        }

        // The dropdown is positioned from the caret and clipped to `frame.area()`,
        // so in inline mode it stays inside the viewport. With a short viewport it
        // may overlay the edit area, which is ordinary dropdown behavior.
        let mut hit_registry: HitTestRegistry<MouseAction> = HitTestRegistry::new();
        render_autocomplete(
            autocomplete.menu_state(),
            frame,
            edit_area,
            textarea,
            theme,
            theme.surface,
            &mut hit_registry,
        );

        set_cursor(frame, textarea, edit_area);
    })?;
    Ok(())
}

/// Place the real terminal cursor at the text area's caret.
fn set_cursor(frame: &mut ratatui::Frame<'_>, textarea: &TextArea<'static>, edit_area: Rect) {
    let (row, col) = textarea.cursor();
    let (top_row, left_col) = textarea.viewport_origin();
    let gutter = textarea.gutter_width();

    let visible_row = row.saturating_sub(top_row as usize) as u16;
    let visible_col = col.saturating_sub(left_col as usize) as u16;

    let x = edit_area
        .x
        .saturating_add(gutter)
        .saturating_add(visible_col)
        .min(edit_area.x.saturating_add(edit_area.width.saturating_sub(1)));
    let y = edit_area
        .y
        .saturating_add(visible_row)
        .min(edit_area.y.saturating_add(edit_area.height.saturating_sub(1)));

    frame.set_cursor_position((x, y));
}

/// One-line key hint shown at the bottom of the viewport.
fn footer(theme: &Theme) -> Paragraph<'static> {
    let key = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);
    let label = Style::default().fg(theme.muted);
    Paragraph::new(Line::from(vec![
        Span::styled("Ctrl+D", key),
        Span::styled(" submit  ", label),
        Span::styled("Ctrl+C", key),
        Span::styled(" abort  ", label),
        Span::styled("Enter", key),
        Span::styled(" newline  ", label),
        Span::styled("@ / ~ `", key),
        Span::styled(" complete  ", label),
        Span::styled("Tab", key),
        Span::styled(" accept", label),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn height_is_clamped_to_terminal_leaving_a_row_free() {
        // Plenty of room: the default is used as-is.
        assert_eq!(resolve_height(None, 40), DEFAULT_INLINE_HEIGHT);
        // Explicit request honored.
        assert_eq!(resolve_height(Some(5), 40), 5);
        // Never taller than terminal_height - 1.
        assert_eq!(resolve_height(Some(100), 12), 11);
        assert_eq!(resolve_height(None, 6), 5);
        // Never below the floor, even on an absurdly short terminal.
        assert_eq!(resolve_height(Some(1), 40), MIN_INLINE_HEIGHT);
        assert_eq!(resolve_height(None, 1), MIN_INLINE_HEIGHT);
        assert_eq!(resolve_height(None, 0), MIN_INLINE_HEIGHT);
    }

    #[test]
    fn initial_content_seeds_the_textarea_and_normalizes_crlf() {
        let textarea = build_textarea(Some("first\r\nsecond"));
        assert_eq!(
            textarea.lines(),
            &["first".to_string(), "second".to_string()]
        );

        let empty = build_textarea(None);
        assert_eq!(empty.lines(), &["".to_string()]);

        let empty_str = build_textarea(Some(""));
        assert_eq!(empty_str.lines(), &["".to_string()]);
    }

    #[test]
    fn text_input_keys_are_distinguished_from_navigation() {
        let text = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty());
        assert!(is_text_input(&text));
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
        assert!(is_text_input(&backspace));
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::empty());
        assert!(!is_text_input(&left));
    }

    #[test]
    fn ctrl_c_aborts_and_ctrl_d_submits() {
        let mut textarea = build_textarea(Some("hello"));
        let mut autocomplete = InlineAutocomplete::new_for_test();
        let mut needs_redraw = false;

        let abort = handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut textarea,
            &mut autocomplete,
            &mut needs_redraw,
        );
        assert!(matches!(abort, KeyOutcome::Abort));

        let submit = handle_key(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &mut textarea,
            &mut autocomplete,
            &mut needs_redraw,
        );
        assert!(matches!(submit, KeyOutcome::Submit));
    }

    #[test]
    fn plain_enter_inserts_a_newline_rather_than_submitting() {
        let mut textarea = build_textarea(Some("hello"));
        let mut autocomplete = InlineAutocomplete::new_for_test();
        let mut needs_redraw = false;

        let outcome = handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
            &mut textarea,
            &mut autocomplete,
            &mut needs_redraw,
        );
        assert!(matches!(outcome, KeyOutcome::Continue));
        assert_eq!(textarea.lines().len(), 2, "Enter must add a line");
    }

    #[test]
    fn alt_enter_submits() {
        let mut textarea = build_textarea(Some("hello"));
        let mut autocomplete = InlineAutocomplete::new_for_test();
        let mut needs_redraw = false;

        let outcome = handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            &mut textarea,
            &mut autocomplete,
            &mut needs_redraw,
        );
        assert!(matches!(outcome, KeyOutcome::Submit));
        assert_eq!(textarea.lines().len(), 1, "Alt+Enter must not add a line");
    }

    #[test]
    fn typing_routes_into_the_textarea() {
        let mut textarea = build_textarea(None);
        let mut autocomplete = InlineAutocomplete::new_for_test();
        let mut needs_redraw = false;

        for ch in "fix the bug".chars() {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()),
                &mut textarea,
                &mut autocomplete,
                &mut needs_redraw,
            );
        }
        assert_eq!(textarea.lines(), &["fix the bug".to_string()]);
    }
}
