// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process event loop harness for dashboard integration tests.
//!
//! [`DashboardTestHarness`] replicates the `dashboard_loop.rs` lifecycle in a
//! deterministic, single-threaded test context:
//!
//! 1. **Render** the [`ViewModel`] into a [`PersistentTerminal`] (exercises
//!    ratatui's buffer diff mechanism across frames).
//! 2. **Collect** interactive zones into a [`HitTestRegistry`] during render.
//! 3. **Resolve** mouse clicks/scrolls against the hit registry from the
//!    *previous* frame — exactly as the real event loop does.
//! 4. **Process pending events** and **update footer** after each message, just
//!    like the 16 ms tick path in `dashboard_loop.rs`.
//!
//! This covers 95% of the event loop without process spawning, enabling fast,
//! parallelizable tests that still exercise the render→hit-test→click cycle.

use ah_tui::theme::Theme;
use ah_tui::view::hit_test::HitTestRegistry;
use ah_tui::view::{ViewCache, modals, render};
use ah_tui::view_model::task_execution::TaskExecutionViewModel;
use ah_tui::view_model::{DashboardFocusState, MouseAction, Msg, ViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::{Arc, Mutex};

/// In-process harness that replicates the `dashboard_loop.rs` lifecycle for
/// deterministic integration testing.
///
/// # Lifecycle per interaction
///
/// ```text
/// send_key / send_mouse_click / tick
///   → vm.update(Msg::...)
///   → vm.process_pending_task_events()
///   → vm.update_footer()
///   → terminal.draw(render + register hit zones)
///   → buffer available for assertions
/// ```
///
/// The hit registry is rebuilt on every render and used for the *next* mouse
/// interaction, matching the real event loop's one-frame-behind behavior.
pub struct DashboardTestHarness {
    /// The dashboard view model being exercised.
    pub vm: ViewModel,

    /// Persistent terminal that exercises ratatui's buffer diff path.
    terminal: Terminal<TestBackend>,

    /// Rendering cache (image protocols, separator strings, cursor state).
    cache: ViewCache,

    /// Interactive zones registered during the most recent render.
    /// Used by `send_mouse_click` to resolve screen coordinates to actions.
    hit_registry: HitTestRegistry<MouseAction>,

    /// Visual theme used for rendering.
    theme: Theme,
}

// Not all methods are used by the current test suite, but they are part of
// the public harness API for future tests.
#[allow(dead_code)]
impl DashboardTestHarness {
    // ── Constructor ──────────────────────────────────────────────────

    /// Create a harness wrapping a pre-constructed [`ViewModel`].
    ///
    /// Callers use helpers from `common.rs` (e.g. `build_view_model()`,
    /// `build_view_model_with_repos()`) to build the ViewModel, then hand it
    /// off here.  This avoids a dependency on `crate::common` from the shared
    /// support module.
    pub fn from_vm(vm: ViewModel, width: u16, height: u16) -> Self {
        let terminal =
            Terminal::new(TestBackend::new(width, height)).expect("TestBackend terminal");
        Self {
            vm,
            terminal,
            cache: ViewCache::default(),
            hit_registry: HitTestRegistry::new(),
            theme: Theme::default(),
        }
    }

    // ── Input injection ──────────────────────────────────────────────

    /// Send a key event to the ViewModel and re-render.
    ///
    /// This mirrors the `Event::Key → vm.update(Msg::Key) → refresh_ui()`
    /// path in `dashboard_loop.rs`.
    pub fn send_key(&mut self, key: KeyEvent) {
        let _ = self.vm.update(Msg::Key(key));
        self.post_update();
    }

    /// Send a simple key code (no modifiers) and re-render.
    pub fn send_key_code(&mut self, code: KeyCode) {
        self.send_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Send a sequence of key events and re-render after each.
    pub fn send_keys(&mut self, keys: &[KeyEvent]) {
        for key in keys {
            self.send_key(*key);
        }
    }

    /// Resolve (col, row) against the hit registry from the previous render,
    /// then send the resolved `MouseAction` as a `Msg::MouseClick`.
    ///
    /// Returns `true` if a hit zone was found at the coordinates, `false` if
    /// the click landed on empty space (no message sent).
    ///
    /// This matches `dashboard_loop.rs` line ~280: the hit registry is built
    /// during render and consumed on the next mouse-down event.
    pub fn send_mouse_click(&mut self, col: u16, row: u16) -> bool {
        if let Some(hit) = self.hit_registry.hit_test(col, row) {
            let action = hit.action;
            let bounds = hit.rect;
            let _ = self.vm.update(Msg::MouseClick {
                action,
                column: col,
                row,
                bounds,
            });
            self.post_update();
            true
        } else {
            false
        }
    }

    /// Send a mouse scroll event at the given coordinates.
    ///
    /// `direction` follows the ViewModel convention:
    /// - `ScrollUp` → `Msg::MouseScrollUp`
    /// - `ScrollDown` → `Msg::MouseScrollDown`
    pub fn send_mouse_scroll_up(&mut self, col: u16, row: u16) {
        let _ = self.vm.update(Msg::MouseScrollUp { column: col, row });
        self.post_update();
    }

    /// Send a mouse scroll-down event.
    pub fn send_mouse_scroll_down(&mut self, col: u16, row: u16) {
        let _ = self.vm.update(Msg::MouseScrollDown { column: col, row });
        self.post_update();
    }

    /// Simulate the 16 ms timer tick.
    pub fn tick(&mut self) {
        let _ = self.vm.update(Msg::Tick);
        self.post_update();
    }

    /// Send N ticks (simulates N × 16 ms of wall time).
    pub fn tick_n(&mut self, n: usize) {
        for _ in 0..n {
            self.tick();
        }
    }

    // ── Rendering ────────────────────────────────────────────────────

    /// Perform the full post-update rendering cycle:
    /// 1. Process pending task events (sync + async dirty flags)
    /// 2. Update footer
    /// 3. Render into terminal buffer and rebuild hit registry
    fn post_update(&mut self) {
        self.vm.process_pending_task_events();
        self.vm.update_footer();
        self.render();
    }

    /// Render the current ViewModel state into the terminal buffer.
    ///
    /// Rebuilds the hit registry for the next mouse interaction.
    /// Called automatically by `post_update()`; can also be called directly
    /// for an initial render before any interaction.
    pub fn render(&mut self) {
        self.hit_registry.clear();
        let cache = &mut self.cache;
        let hits = &mut self.hit_registry;
        let theme = &self.theme;
        self.terminal
            .draw(|f| {
                let size = f.area();
                render(f, &mut self.vm, cache, hits, theme);
                // Render modal overlays on top of the base dashboard, matching
                // the production draw sequence in dashboard_loop.rs.
                modals::render_modals(f, &self.vm, size, theme, hits);
            })
            .expect("render");
    }

    /// Perform an initial render without any preceding update.
    ///
    /// Use this to capture the first-frame state before any user interaction.
    /// Returns the buffer text for convenience.
    pub fn initial_render(&mut self) -> String {
        self.vm.process_pending_task_events();
        self.vm.update_footer();
        self.render();
        self.screen_text()
    }

    // ── State inspection ─────────────────────────────────────────────

    /// Return the current terminal buffer as plain text.
    ///
    /// Each row is separated by `\n`.  Wide characters (emoji, CJK) occupy
    /// their full width in the output.
    pub fn screen_text(&self) -> String {
        let buf = self.terminal.backend().buffer();
        let w = buf.area().width as usize;
        let h = buf.area().height as usize;
        let mut text = String::with_capacity(w * h + h);
        for y in 0..h {
            if y > 0 {
                text.push('\n');
            }
            for x in 0..w {
                let cell = buf.cell((x as u16, y as u16)).expect("cell");
                text.push(cell.symbol().chars().next().unwrap_or(' '));
            }
        }
        text
    }

    /// Return the raw ratatui buffer for style and cell-level assertions.
    pub fn buffer(&self) -> Buffer {
        self.terminal.backend().buffer().clone()
    }

    /// Return the hit registry from the most recent render.
    pub fn hit_registry(&self) -> &HitTestRegistry<MouseAction> {
        &self.hit_registry
    }

    /// Check whether a text substring is visible on screen.
    pub fn screen_contains(&self, text: &str) -> bool {
        self.screen_text().contains(text)
    }

    /// Find the first (col, row) position of `needle` in the buffer.
    pub fn find_text(&self, needle: &str) -> Option<(u16, u16)> {
        let buf = self.terminal.backend().buffer();
        for y in 0..buf.area().height {
            let mut line = String::with_capacity(buf.area().width as usize);
            for x in 0..buf.area().width {
                let symbol = buf.cell((x, y)).unwrap().symbol();
                line.push(symbol.chars().next().unwrap_or(' '));
            }
            if let Some(idx) = line.find(needle) {
                return Some((idx as u16, y));
            }
        }
        None
    }

    /// Return the current focus state.
    pub fn focus(&self) -> &DashboardFocusState {
        &self.vm.focus_element
    }

    /// Return the viewport width.
    pub fn width(&self) -> u16 {
        self.terminal.size().expect("size").width
    }

    /// Return the viewport height.
    pub fn height(&self) -> u16 {
        self.terminal.size().expect("size").height
    }

    // ── Task card injection ──────────────────────────────────────────

    /// Add pre-built task cards to the ViewModel.
    pub fn inject_task_cards(&mut self, cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>) {
        self.vm.task_cards.extend(cards);
        self.vm.refresh_task_cards();
    }

    /// Set the visual theme (and clear the terminal for a full redraw).
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.terminal.clear().expect("clear");
    }

    /// Resize the viewport and trigger a full redraw.
    ///
    /// Creates a new terminal with the given dimensions and re-renders.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.terminal =
            Terminal::new(TestBackend::new(width, height)).expect("TestBackend terminal");
        self.vm.needs_full_clear = true;
        self.post_update();
    }

    // ── Convenience key factories ────────────────────────────────────

    /// Create a KeyEvent for the given code with no modifiers.
    pub fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Create a KeyEvent with modifiers.
    pub fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    /// Convenience: send Down arrow.
    pub fn arrow_down(&mut self) {
        self.send_key_code(KeyCode::Down);
    }

    /// Convenience: send Up arrow.
    pub fn arrow_up(&mut self) {
        self.send_key_code(KeyCode::Up);
    }

    /// Navigate from the default DraftTask focus to the first ExistingTask.
    ///
    /// The navigation hierarchy goes:
    /// `DraftTask(0)` → Down → `FilterBarLine` → Down → `ExistingTask(0)`.
    /// This helper sends two Down arrows to reach the first task card.
    pub fn navigate_to_first_task(&mut self) {
        self.arrow_down(); // DraftTask → FilterBarLine
        self.arrow_down(); // FilterBarLine → ExistingTask(0)
    }

    /// Convenience: send Enter.
    pub fn enter(&mut self) {
        self.send_key_code(KeyCode::Enter);
    }

    /// Convenience: send Escape.
    pub fn escape(&mut self) {
        self.send_key_code(KeyCode::Esc);
    }

    /// Convenience: send Tab.
    pub fn tab(&mut self) {
        self.send_key_code(KeyCode::Tab);
    }

    /// Convenience: type a string character by character.
    pub fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send_key_code(KeyCode::Char(ch));
        }
    }

    /// Convenience: send Ctrl+character (e.g., Ctrl+O for settings).
    pub fn send_ctrl_key(&mut self, ch: char) {
        self.send_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));
    }

    /// Open the settings dialog via Ctrl+O shortcut.
    pub fn open_settings(&mut self) {
        self.send_ctrl_key('o');
    }

    /// Open the repository selector modal via direct mouse action.
    pub fn open_repo_modal(&mut self) {
        let _ = self.vm.update(Msg::MouseClick {
            action: MouseAction::ActivateRepositoryModal,
            column: 10,
            row: 5,
            bounds: ratatui::layout::Rect::new(0, 0, self.width(), self.height()),
        });
        self.post_update();
    }

    /// Open the branch selector modal via direct mouse action.
    pub fn open_branch_modal(&mut self) {
        let _ = self.vm.update(Msg::MouseClick {
            action: MouseAction::ActivateBranchModal,
            column: 10,
            row: 5,
            bounds: ratatui::layout::Rect::new(0, 0, self.width(), self.height()),
        });
        self.post_update();
    }

    /// Open the model selector modal via direct mouse action.
    pub fn open_model_modal(&mut self) {
        let _ = self.vm.update(Msg::MouseClick {
            action: MouseAction::ActivateModelModal,
            column: 10,
            row: 5,
            bounds: ratatui::layout::Rect::new(0, 0, self.width(), self.height()),
        });
        self.post_update();
    }

    /// Count hit zones matching a predicate.
    pub fn count_hit_zones(&self, matcher: impl Fn(&MouseAction) -> bool) -> usize {
        self.hit_registry.zones().iter().filter(|z| matcher(&z.action)).count()
    }
}
