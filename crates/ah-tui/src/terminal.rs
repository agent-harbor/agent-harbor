// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal Management - Shared terminal setup and cleanup procedures
//!
//! This module provides shared functionality for setting up and cleaning up
//! the terminal for TUI applications, including raw mode, alternate screen,
//! keyboard enhancements, mouse capture, and signal handlers.

use crossterm::{
    ExecutableCommand,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self},
    panic,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

// External dependencies
use ctrlc;

// Global flag to ensure cleanup only happens once
static CLEANUP_DONE: AtomicBool = AtomicBool::new(false);

// Track what we modified so we can restore properly
static RAW_MODE_ENABLED: AtomicBool = AtomicBool::new(false);
static ALTERNATE_SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static KB_FLAGS_PUSHED: AtomicBool = AtomicBool::new(false);
static MOUSE_CAPTURE_ENABLED: AtomicBool = AtomicBool::new(false);
/// Whether this TUI selected a cursor shape (DECSCUSR): [`setup_terminal`] does,
/// and the live viewer mirrors the agent's (`specs/ah-agent-record.md` §6.0.6).
/// Cleanup restores the terminal's default shape then.
static CURSOR_SHAPE_SET: AtomicBool = AtomicBool::new(false);
static BRACKETED_PASTE_ENABLED: AtomicBool = AtomicBool::new(false);
/// Terminal focus reporting (xterm `CSI ? 1004 h`), which the client
/// attention reporter reads (UI-Broker § Client Attention Reports).
static FOCUS_CHANGE_ENABLED: AtomicBool = AtomicBool::new(false);
/// The DEC private mouse modes the live recorder enabled on the terminal to
/// mirror its agent's tracking ([`write_mouse_mirror`]); `cleanup_terminal`
/// disables each one still listed.
static MIRRORED_MOUSE_MODES: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Terminal setup configuration
#[derive(Debug, Clone)]
pub struct TerminalConfig {
    /// Enable raw mode
    pub raw_mode: bool,
    /// Enter alternate screen
    pub alternate_screen: bool,
    /// Enable enhanced keyboard support
    pub keyboard_enhancement: bool,
    /// Enable mouse capture
    pub mouse_capture: bool,
    /// Enable bracketed paste mode for proper handling of pasted text.
    /// When enabled, the terminal emits `Event::Paste` instead of individual key events
    /// for pasted content, preventing paste-triggered command execution and allowing
    /// efficient bulk text insertion.
    pub bracketed_paste: bool,
    /// Install signal handlers for graceful shutdown
    pub install_signal_handlers: bool,
    /// Running flag to control application lifecycle (used by signal handlers)
    pub running_flag: Option<Arc<AtomicBool>>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            raw_mode: true,
            alternate_screen: true,
            keyboard_enhancement: true,
            mouse_capture: true,
            bracketed_paste: true,
            install_signal_handlers: true,
            running_flag: None,
        }
    }
}

impl TerminalConfig {
    /// Configuration for minimal terminal setup (raw mode + alternate screen only)
    pub fn minimal() -> Self {
        Self {
            raw_mode: true,
            alternate_screen: true,
            keyboard_enhancement: false,
            mouse_capture: false,
            bracketed_paste: false,
            install_signal_handlers: false,
            running_flag: None,
        }
    }

    /// Set the running flag for signal handlers
    pub fn with_running_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.running_flag = Some(flag);
        self
    }

    /// Disable signal handler installation
    pub fn without_signal_handlers(mut self) -> Self {
        self.install_signal_handlers = false;
        self
    }
}

/// Fallback TERM value used when the environment has none or when the
/// configured TERM lacks a terminfo entry on this host.
const TERM_FALLBACK: &str = "xterm-256color";

/// Ensure `TERM` is set to a value with a valid terminfo entry.
///
/// Handles two distinct failure modes:
///
/// 1. **TERM absent** — common on fresh SSH sessions or stripped-down
///    containers. crossterm/ratatui need it for capability detection.
/// 2. **TERM set but terminfo missing** — e.g. `xterm-ghostty` is set
///    by Ghostty but the host may not have the corresponding terminfo
///    entry installed, causing tmux and curses-based tools to reject it
///    as "unsuitable or missing terminal".
///
/// In both cases we fall back to `xterm-256color` which is ubiquitous
/// and supports the features we need (alternate screen, mouse, 256
/// colors).
pub fn ensure_term_is_set() {
    match std::env::var("TERM") {
        Err(_) => {
            tracing::warn!("TERM not set — defaulting to {TERM_FALLBACK}");
            #[allow(clippy::disallowed_methods)]
            {
                std::env::set_var("TERM", TERM_FALLBACK);
            }
        }
        Ok(term) if !term_has_terminfo(&term) => {
            tracing::warn!(
                "TERM={term} has no terminfo entry on this host — \
                 falling back to {TERM_FALLBACK}"
            );
            #[allow(clippy::disallowed_methods)]
            {
                std::env::set_var("TERM", TERM_FALLBACK);
            }
        }
        Ok(_) => { /* TERM is set and has a valid terminfo entry */ }
    }
}

/// Check whether a terminfo entry exists for the given terminal name.
///
/// Searches the standard terminfo directory hierarchy:
/// - `$TERMINFO` (user override)
/// - `$HOME/.terminfo` (user-local)
/// - Each directory in `$TERMINFO_DIRS` (colon-separated)
/// - `/usr/share/terminfo` (Debian/Ubuntu, NixOS)
/// - `/usr/lib/terminfo` (Arch, older distros)
/// - `/etc/terminfo` (fallback)
/// - `/lib/terminfo` (some embedded/minimal distros)
///
/// Each directory is probed with both letter-prefix (`x/xterm-256color`)
/// and hex-prefix (`78/xterm-256color`) layouts since both conventions
/// are in use across platforms.
///
/// References:
/// - terminfo(5): <https://man7.org/linux/man-pages/man5/terminfo.5.html>
/// - ncurses source `lib_setup.c` for search order
fn term_has_terminfo(term: &str) -> bool {
    if term.is_empty() {
        return false;
    }

    let first_char = &term[..1];
    // Some systems (notably macOS / ncurses compiled with --with-hashed-db)
    // use a hex-encoded first character as the subdirectory name.
    let hex_first = format!("{:02x}", term.as_bytes()[0]);

    // Build search path in priority order (matches ncurses resolution).
    let mut dirs: Vec<String> = Vec::new();

    if let Ok(ti) = std::env::var("TERMINFO") {
        dirs.push(ti);
    }
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(format!("{home}/.terminfo"));
    }
    if let Ok(ti_dirs) = std::env::var("TERMINFO_DIRS") {
        for d in ti_dirs.split(':') {
            if !d.is_empty() {
                dirs.push(d.to_string());
            }
        }
    }
    dirs.extend([
        "/usr/share/terminfo".to_string(),
        "/usr/lib/terminfo".to_string(),
        "/etc/terminfo".to_string(),
        "/lib/terminfo".to_string(),
    ]);

    for dir in &dirs {
        for prefix in [first_char, hex_first.as_str()] {
            let path = format!("{dir}/{prefix}/{term}");
            if std::path::Path::new(&path).exists() {
                return true;
            }
        }
    }

    false
}

/// Setup terminal for TUI with the specified configuration
pub fn setup_terminal(config: TerminalConfig) -> Result<(), Box<dyn std::error::Error>> {
    // Ensure TERM is present before any crossterm/ratatui call that
    // queries terminal capabilities (e.g. `Terminal::new()`).
    ensure_term_is_set();

    let mut stdout = io::stdout();

    // Reset cleanup flag so cleanup can run for this new session.
    // This is necessary because the cleanup flags are global statics that persist
    // across multiple TUI invocations within the same process.
    CLEANUP_DONE.store(false, Ordering::SeqCst);

    if config.raw_mode {
        crossterm::terminal::enable_raw_mode()?;
        RAW_MODE_ENABLED.store(true, Ordering::SeqCst);
    }

    if config.alternate_screen {
        stdout.execute(EnterAlternateScreen)?;
        ALTERNATE_SCREEN_ACTIVE.store(true, Ordering::SeqCst);
    }

    // Set initial cursor style to bar (for insert mode)
    stdout.execute(crossterm::cursor::SetCursorStyle::SteadyBar)?;
    CURSOR_SHAPE_SET.store(true, Ordering::SeqCst);

    if config.keyboard_enhancement {
        // Setup enhanced keyboard support for better input handling
        stdout.execute(PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS,
        ))?;
        KB_FLAGS_PUSHED.store(true, Ordering::SeqCst);
    }

    if config.mouse_capture {
        stdout.execute(EnableMouseCapture)?;
        MOUSE_CAPTURE_ENABLED.store(true, Ordering::SeqCst);
    }

    if config.bracketed_paste {
        stdout.execute(EnableBracketedPaste)?;
        BRACKETED_PASTE_ENABLED.store(true, Ordering::SeqCst);
        // The full dashboard also asks for focus events, so the attention
        // reporter knows whether the user is at this terminal. A terminal
        // that does not support them ignores the request.
        if stdout.execute(EnableFocusChange).is_ok() {
            FOCUS_CHANGE_ENABLED.store(true, Ordering::SeqCst);
        }
    }

    // Install signal handlers if requested
    if config.install_signal_handlers {
        // Install signal handler for graceful shutdown
        if let Some(running_flag) = &config.running_flag {
            let r = running_flag.clone();
            ctrlc::set_handler(move || {
                cleanup_terminal();
                r.store(false, Ordering::SeqCst);
            })
            .expect("Error setting Ctrl-C handler");
        } else {
            ctrlc::set_handler(|| {
                cleanup_terminal();
            })
            .expect("Error setting Ctrl-C handler");
        }

        // Install panic hook for cleanup on panic
        let default_panic = panic::take_hook();
        panic::set_hook(Box::new(move |panic_info| {
            cleanup_terminal();
            default_panic(panic_info);
        }));
    }

    Ok(())
}

/// Cleanup terminal after TUI
pub fn cleanup_terminal() {
    if CLEANUP_DONE.swap(true, Ordering::SeqCst) {
        return; // Already cleaned up
    }

    let mut stdout = io::stdout();

    // Pop keyboard enhancement flags first (must be done while still in raw mode/alternate screen)
    if KB_FLAGS_PUSHED.load(Ordering::SeqCst) {
        let _ = stdout.execute(PopKeyboardEnhancementFlags);
        KB_FLAGS_PUSHED.store(false, Ordering::SeqCst);
    }

    if BRACKETED_PASTE_ENABLED.load(Ordering::SeqCst) {
        let _ = stdout.execute(DisableBracketedPaste);
        BRACKETED_PASTE_ENABLED.store(false, Ordering::SeqCst);
    }

    if FOCUS_CHANGE_ENABLED.load(Ordering::SeqCst) {
        let _ = stdout.execute(DisableFocusChange);
        FOCUS_CHANGE_ENABLED.store(false, Ordering::SeqCst);
    }

    if MOUSE_CAPTURE_ENABLED.load(Ordering::SeqCst) {
        let _ = stdout.execute(DisableMouseCapture);
        MOUSE_CAPTURE_ENABLED.store(false, Ordering::SeqCst);
    }

    if CURSOR_SHAPE_SET.swap(false, Ordering::SeqCst) {
        let _ = stdout.execute(crossterm::cursor::SetCursorStyle::DefaultUserShape);
    }

    release_mirrored_mouse_modes();

    // Disable raw mode next
    if RAW_MODE_ENABLED.load(Ordering::SeqCst) {
        let _ = crossterm::terminal::disable_raw_mode();
        RAW_MODE_ENABLED.store(false, Ordering::SeqCst);
    }

    // Leave alternate screen last
    if ALTERNATE_SCREEN_ACTIVE.load(Ordering::SeqCst) {
        let _ = stdout.execute(LeaveAlternateScreen);
        ALTERNATE_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Clear the alternate screen tracking flag so the next `cleanup_terminal()`
/// call will NOT send `LeaveAlternateScreen`. This preserves the current
/// screen content in tmux dead panes (`remain-on-exit on`) where the frozen
/// TUI frame is more useful than an empty primary screen.
///
/// Safety: the signal handler path (Ctrl+C) calls `cleanup_terminal()` directly
/// with `ALTERNATE_SCREEN_ACTIVE` still set, so user-initiated exits still
/// restore the terminal properly. The `CLEANUP_DONE` guard ensures only one
/// cleanup runs.
pub fn preserve_alternate_screen_on_cleanup() {
    ALTERNATE_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
}

/// Handle the outer terminal's resize event (`Event::Resize`): adopt the
/// terminal's current size, clear the screen and make the next frame draw
/// every cell, whatever the size is now.
///
/// `Terminal::autoresize` alone is not enough. It clears only when the size
/// differs from the one the last frame was drawn at, and the frame after it
/// is a diff that writes only the cells ratatui believes changed. A
/// multiplexer changes the pane's contents on a resize, even one that ends at
/// the size it started from: tmux 3.6 deletes the rows below the cursor when
/// a pane on the primary screen gets shorter and adds blank ones when it
/// grows back, and on the alternate screen it moves the remaining rows up. A
/// pane that bounces A -> B -> A before the loop reads the event (or while it
/// is stalled) therefore reports size A, the size ratatui already has, over a
/// screen that no longer shows ratatui's last frame. One clear per resize
/// event costs a full redraw, never more (`specs/ah-agent-record.md` §6,
/// "Every resize repaints the whole screen").
///
/// For a fullscreen viewport (every caller's): [`ratatui::Terminal::resize`]
/// sets the size and clears unconditionally, so a changed size is cleared
/// once, not twice.
pub fn redraw_in_full_after_resize<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
) -> io::Result<()> {
    let size = terminal.size()?;
    terminal.resize(ratatui::layout::Rect::new(0, 0, size.width, size.height))
}

/// Quick setup for minimal terminal configuration (raw mode + alternate screen)
pub fn setup_terminal_minimal() -> Result<(), Box<dyn std::error::Error>> {
    setup_terminal(TerminalConfig::minimal())
}

/// Quick cleanup for terminal
pub fn cleanup_terminal_now() {
    cleanup_terminal();
}

/// Enable or disable mouse capture at runtime.
///
/// This is primarily used to temporarily relinquish mouse events back to tmux so users can
/// scroll/enter copy-mode and select text without the dashboard intercepting mouse input.
pub fn set_mouse_capture_enabled(enabled: bool) -> Result<(), Box<dyn std::error::Error>> {
    set_mouse_capture_enabled_on(&mut io::stdout(), enabled)
}

/// [`set_mouse_capture_enabled`], writing the mode change to `out` instead of
/// stdout: the live recorder's queued terminal output (`crate::live_relay`),
/// so the change stays in order with the frames around it.
pub fn set_mouse_capture_enabled_on(
    out: &mut impl io::Write,
    enabled: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if enabled {
        out.execute(EnableMouseCapture)?;
        MOUSE_CAPTURE_ENABLED.store(true, Ordering::SeqCst);
    } else {
        out.execute(DisableMouseCapture)?;
        MOUSE_CAPTURE_ENABLED.store(false, Ordering::SeqCst);
    }

    Ok(())
}

pub fn mouse_capture_enabled() -> bool {
    MOUSE_CAPTURE_ENABLED.load(Ordering::SeqCst)
}

/// Enter or leave the alternate screen at runtime, keeping the global
/// bookkeeping (`ALTERNATE_SCREEN_ACTIVE`) in sync so `cleanup_terminal` still
/// restores the primary screen exactly once. Used by the runtime UI switch
/// (Session-Viewer-UI-Extensions M2) when the two UIs need different
/// `TerminalConfig` alternate-screen settings.
pub fn set_alternate_screen_enabled(enabled: bool) -> Result<(), Box<dyn std::error::Error>> {
    set_alternate_screen_enabled_on(&mut io::stdout(), enabled)
}

/// [`set_alternate_screen_enabled`], writing the mode change to `out` (see
/// [`set_mouse_capture_enabled_on`]).
pub fn set_alternate_screen_enabled_on(
    out: &mut impl io::Write,
    enabled: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if enabled {
        out.execute(EnterAlternateScreen)?;
        ALTERNATE_SCREEN_ACTIVE.store(true, Ordering::SeqCst);
    } else {
        out.execute(LeaveAlternateScreen)?;
        ALTERNATE_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
    }
    Ok(())
}

pub fn alternate_screen_active() -> bool {
    ALTERNATE_SCREEN_ACTIVE.load(Ordering::SeqCst)
}

/// Enable or disable bracketed paste at runtime, keeping the global bookkeeping
/// (`BRACKETED_PASTE_ENABLED`) in sync for clean teardown (M2 runtime switch).
pub fn set_bracketed_paste_enabled(enabled: bool) -> Result<(), Box<dyn std::error::Error>> {
    set_bracketed_paste_enabled_on(&mut io::stdout(), enabled)
}

/// [`set_bracketed_paste_enabled`], writing the mode change to `out` (see
/// [`set_mouse_capture_enabled_on`]).
pub fn set_bracketed_paste_enabled_on(
    out: &mut impl io::Write,
    enabled: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if enabled {
        out.execute(EnableBracketedPaste)?;
        BRACKETED_PASTE_ENABLED.store(true, Ordering::SeqCst);
    } else {
        out.execute(DisableBracketedPaste)?;
        BRACKETED_PASTE_ENABLED.store(false, Ordering::SeqCst);
    }
    Ok(())
}

pub fn bracketed_paste_enabled() -> bool {
    BRACKETED_PASTE_ENABLED.load(Ordering::SeqCst)
}

/// Write the mode changes of a [`crate::live_mouse::MouseMirror`] to the
/// terminal and record `now_enabled` (its `enabled_modes()` after the change),
/// so [`cleanup_terminal`] and [`release_mirrored_mouse_modes`] disable
/// whatever is still on, on every exit path
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8).
pub fn write_mouse_mirror(bytes: &[u8], now_enabled: &[u16]) -> io::Result<()> {
    write_mouse_mirror_on(&mut io::stdout(), bytes, now_enabled)?;
    // stdout wrote synchronously: the terminal has exactly `now_enabled`.
    set_mirrored_mouse_modes(|modes| *modes = now_enabled.to_vec());
    Ok(())
}

/// [`write_mouse_mirror`] into `out`, which may only queue the bytes (the
/// live relay's terminal output while the live viewer runs). A queue can be
/// abandoned at exit with a disable still in it, so until cleanup every mode
/// enabled through `out` may still be on: this only ever adds to the
/// bookkeeping, and cleanup disables them all (disabling a mode that is
/// already off changes nothing).
pub fn write_mouse_mirror_on(
    out: &mut impl io::Write,
    bytes: &[u8],
    now_enabled: &[u16],
) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    // Until the write is known to have landed, both the old and the new modes
    // may be on: cleanup must disable all of them.
    set_mirrored_mouse_modes(|modes| {
        for mode in now_enabled {
            if !modes.contains(mode) {
                modes.push(*mode);
            }
        }
    });
    out.write_all(bytes)?;
    out.flush()
}

/// Update the mirrored-mode bookkeeping, recovering it if a panic poisoned it
/// (cleanup must still run then).
fn set_mirrored_mouse_modes(update: impl FnOnce(&mut Vec<u16>)) {
    let mut modes = MIRRORED_MOUSE_MODES.lock().unwrap_or_else(|p| p.into_inner());
    update(&mut modes);
}

/// Disable every mouse mode [`write_mouse_mirror`] left enabled. Idempotent;
/// errors are ignored (stdout may already be gone when a pane is killed).
pub fn release_mirrored_mouse_modes() {
    use std::io::Write as _;
    let mut modes = Vec::new();
    set_mirrored_mouse_modes(|recorded| modes = std::mem::take(recorded));
    if modes.is_empty() {
        return;
    }
    let mut stdout = io::stdout();
    for mode in modes {
        let _ = write!(stdout, "\x1b[?{mode}l");
    }
    let _ = stdout.flush();
}

pub fn key_event_to_bytes(key: &crossterm::event::KeyEvent) -> Option<Vec<u8>> {
    key_event_to_bytes_with_features(key, false)
}

pub fn key_event_to_bytes_with_features(
    key: &crossterm::event::KeyEvent,
    app_cursor_mode: bool,
) -> Option<Vec<u8>> {
    use crossterm::event::{KeyCode, KeyModifiers};

    // xterm modifier encoding: ;2=Shift ;3=Alt ;4=Shift+Alt ;5=Ctrl ;6=Shift+Ctrl ;7=Alt+Ctrl ;8=Shift+Alt+Ctrl
    fn mod_suffix(mods: KeyModifiers) -> &'static str {
        let shift = mods.contains(KeyModifiers::SHIFT);
        let alt = mods.contains(KeyModifiers::ALT);
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        match (shift, alt, ctrl) {
            (false, false, false) => "",
            (true, false, false) => ";2",
            (false, true, false) => ";3",
            (true, true, false) => ";4",
            (false, false, true) => ";5",
            (true, false, true) => ";6",
            (false, true, true) => ";7",
            (true, true, true) => ";8",
        }
    }

    // Helper to maybe prefix ESC for Alt/meta
    fn maybe_meta(bytes: Vec<u8>, mods: KeyModifiers) -> Vec<u8> {
        if mods.contains(KeyModifiers::ALT) {
            let mut v = Vec::with_capacity(1 + bytes.len());
            v.push(0x1B); // ESC
            v.extend(bytes);
            v
        } else {
            bytes
        }
    }

    // Ctrl mappings for printable keys
    fn ctrl_for_char(c: char) -> Option<u8> {
        match c {
            'a'..='z' => Some((c as u8 - b'a') + 1), // ^A..^Z = 1..26
            'A'..='Z' => Some((c as u8 - b'A') + 1),
            ' ' => Some(0), // ^@ / Ctrl-Space
            '@' => Some(0),
            '[' => Some(27),  // ESC
            '\\' => Some(28), // FS
            ']' => Some(29),  // GS
            '^' => Some(30),  // RS
            '_' => Some(31),  // US
            '?' => Some(127), // DEL
            // The VT220/xterm digit aliases of the C0 controls above
            // (`Ctrl+2` = NUL ... `Ctrl+8` = DEL). crossterm decodes
            // 0x1C..=0x1F as `Ctrl+4`..`Ctrl+7`, so a key read as `Ctrl+6`
            // (0x1E, the live recorder's default leader, `specs/ah-agent-record.md`
            // §6.0.5 LRK-AREQ3) is written back as the same byte.
            '2' => Some(0),
            '3' => Some(27),
            '4' => Some(28),
            '5' => Some(29),
            '6' => Some(30),
            '7' => Some(31),
            '8' => Some(127),
            _ => None,
        }
    }

    let mods = key.modifiers;

    match key.code {
        KeyCode::Char(c) => {
            // If Ctrl is down, try to map to a control byte
            if mods.contains(KeyModifiers::CONTROL) {
                if let Some(b) = ctrl_for_char(c) {
                    return Some(maybe_meta(vec![b], mods));
                }
            }
            // Otherwise emit the UTF-8 for the char, possibly Meta-prefixed
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            Some(maybe_meta(s.as_bytes().to_vec(), mods))
        }

        // Enter: CR (carriage return)
        KeyCode::Enter => Some(maybe_meta(vec![b'\r'], mods)),

        // Tab and BackTab (Shift+Tab).
        // crossterm may report Shift+Tab in two ways depending on the keyboard
        // enhancement protocol and terminal:
        //  1. KeyCode::Tab with KeyModifiers::SHIFT — enhanced keyboard protocol
        //  2. KeyCode::BackTab — legacy CSI Z parsing (most common with tmux)
        // Both must emit CSI Z (ESC[Z) so the agent receives Shift+Tab correctly.
        KeyCode::Tab => {
            if mods.contains(KeyModifiers::SHIFT) {
                // Shift-Tab is CSI Z. Do NOT apply maybe_meta — the CSI sequence
                // already starts with ESC, and prepending another would produce the
                // invalid double-ESC sequence `ESC ESC[Z` when Alt is also held.
                Some(b"\x1b[Z".to_vec())
            } else {
                Some(maybe_meta(vec![b'\t'], mods))
            }
        }
        KeyCode::BackTab => {
            // Legacy BackTab (CSI Z) — crossterm emits this for ESC[Z input.
            // Same as Shift-Tab above: do not apply maybe_meta on a CSI sequence.
            Some(b"\x1b[Z".to_vec())
        }

        // Backspace must be DEL (127) so line discipline erases
        KeyCode::Backspace => Some(maybe_meta(vec![127], mods)),

        // Escape
        KeyCode::Esc => Some(vec![0x1B]),

        // Cursor keys (normal or application mode)
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right => {
            let letter = match key.code {
                KeyCode::Up => 'A',
                KeyCode::Down => 'B',
                KeyCode::Right => 'C',
                KeyCode::Left => 'D',
                _ => unreachable!(),
            };
            let seq = if app_cursor_mode {
                // Application cursor mode: ESC O <letter>
                format!(
                    "\x1bO{}{}",
                    if mods.contains(KeyModifiers::SHIFT) {
                        "1;2"
                    } else {
                        ""
                    },
                    letter
                )
            } else {
                // Normal cursor mode: CSI with optional modifier parameter.
                // Unmodified: ESC [ A (just the letter — readline and most shells
                // require this exact form for arrow keys).
                // With modifiers: ESC [ 1 ; <mod> A (xterm-style modifier encoding).
                let suffix = mod_suffix(mods);
                if suffix.is_empty() {
                    format!("\x1b[{}", letter)
                } else {
                    format!("\x1b[1{}{}", suffix, letter)
                }
            };
            Some(seq.into_bytes())
        }

        // Home/End
        KeyCode::Home | KeyCode::End => {
            let letter = match key.code {
                KeyCode::Home => 'H',
                KeyCode::End => 'F',
                _ => unreachable!(),
            };
            // Unmodified: ESC [ H / ESC [ F (standard xterm-style).
            // With modifiers: ESC [ 1 ; <mod> H / ESC [ 1 ; <mod> F.
            let suffix = mod_suffix(mods);
            let seq = if suffix.is_empty() {
                format!("\x1b[{}", letter)
            } else {
                format!("\x1b[1{}{}", suffix, letter)
            };
            Some(seq.into_bytes())
        }

        // Insert/Delete/PageUp/PageDown (tilde family)
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let num = match key.code {
                KeyCode::Insert => 2,
                KeyCode::Delete => 3,
                KeyCode::PageUp => 5,
                KeyCode::PageDown => 6,
                _ => unreachable!(),
            };
            // Unmodified: ESC [ N ~
            // With modifiers: ESC [ N ; M ~ (xterm-style modifier encoding).
            // mod_suffix() already includes the leading semicolon, e.g. ";2".
            let seq = format!("\x1b[{}{}~", num, mod_suffix(mods));
            Some(seq.into_bytes())
        }

        // Function keys → CSI 11~..24~ (common xterm set)
        KeyCode::F(n) => {
            let base = match n {
                1 => 11,
                2 => 12,
                3 => 13,
                4 => 14,
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return None, // extend if you need higher F-keys
            };
            // Unmodified: ESC [ base ~
            // With modifiers: ESC [ base ; M ~ (xterm-style modifier encoding).
            // mod_suffix() already includes the leading semicolon, e.g. ";2".
            let seq = format!("\x1b[{}{}~", base, mod_suffix(mods));
            Some(seq.into_bytes())
        }

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// Create a per-user test log file to avoid PermissionDenied errors when
    /// multiple users run tests on the same machine. The `/tmp` sticky bit
    /// prevents overwriting files owned by other users, so we isolate logs
    /// into a user-specific subdirectory.
    fn create_test_log(name: &str) -> std::fs::File {
        let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_string());
        let dir = format!("/tmp/ah-test-logs-{}", user);
        std::fs::create_dir_all(&dir).expect("create per-user test log directory");
        std::fs::File::create(format!("{}/{}.log", dir, name)).expect("create test log file")
    }

    /// Regression: unmodified arrow keys must emit the short CSI form (e.g., `ESC [ A`)
    /// that readline and most shells recognize. The longer `ESC [ 1 A` form was echoed
    /// as literal `^[[1A` by bash, breaking prompt history and cursor movement.
    #[test]
    fn arrow_keys_emit_short_csi_without_modifiers() {
        let _log = create_test_log("arrow_key_bytes");

        // Normal cursor mode (app_cursor_mode = false)
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&up, false),
            Some(b"\x1b[A".to_vec()),
            "Up arrow (normal mode) must be ESC [ A"
        );

        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&down, false),
            Some(b"\x1b[B".to_vec()),
            "Down arrow (normal mode) must be ESC [ B"
        );

        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&right, false),
            Some(b"\x1b[C".to_vec()),
            "Right arrow (normal mode) must be ESC [ C"
        );

        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&left, false),
            Some(b"\x1b[D".to_vec()),
            "Left arrow (normal mode) must be ESC [ D"
        );
    }

    /// Arrow keys with modifiers must include the xterm modifier parameter.
    #[test]
    fn arrow_keys_emit_modifier_parameter() {
        let _log = create_test_log("arrow_key_modifiers");

        let shift_up = KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT);
        assert_eq!(
            key_event_to_bytes_with_features(&shift_up, false),
            Some(b"\x1b[1;2A".to_vec()),
            "Shift+Up must be ESC [ 1 ; 2 A"
        );

        let ctrl_right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(
            key_event_to_bytes_with_features(&ctrl_right, false),
            Some(b"\x1b[1;5C".to_vec()),
            "Ctrl+Right must be ESC [ 1 ; 5 C"
        );
    }

    /// `Ctrl+<digit>` keys are the VT220/xterm aliases of C0 controls, the form
    /// crossterm reads them back as (0x1C..=0x1F are `Ctrl+4`..`Ctrl+7`). The
    /// live recorder writes its leader (`Ctrl+^`, read as `Ctrl+6`) to the
    /// agent this way when it is pressed twice (`specs/ah-agent-record.md`
    /// §6.0.5 LRK-AREQ3); before, `Ctrl+6` was written as a plain `6`.
    #[test]
    fn ctrl_digits_emit_their_c0_control_bytes() {
        let _log = create_test_log("ctrl_digit_bytes");
        let cases = [
            ('2', 0x00_u8),
            ('3', 0x1b),
            ('4', 0x1c),
            ('5', 0x1d),
            ('6', 0x1e),
            ('7', 0x1f),
            ('8', 0x7f),
        ];
        for (digit, byte) in cases {
            let key = KeyEvent::new(KeyCode::Char(digit), KeyModifiers::CONTROL);
            assert_eq!(
                key_event_to_bytes_with_features(&key, false),
                Some(vec![byte]),
                "Ctrl+{digit} must be 0x{byte:02x}"
            );
        }
        // Ctrl+^ itself, and digits without a C0 alias, are unchanged.
        let caret = KeyEvent::new(KeyCode::Char('^'), KeyModifiers::CONTROL);
        assert_eq!(
            key_event_to_bytes_with_features(&caret, false),
            Some(vec![0x1e])
        );
        let one = KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL);
        assert_eq!(
            key_event_to_bytes_with_features(&one, false),
            Some(b"1".to_vec())
        );
        let six = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&six, false),
            Some(b"6".to_vec())
        );
    }

    /// Application cursor mode sends ESC O <letter> for unmodified arrows.
    #[test]
    fn arrow_keys_application_cursor_mode() {
        let _log = create_test_log("arrow_key_app_cursor");

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&up, true),
            Some(b"\x1bOA".to_vec()),
            "Up arrow (app cursor mode) must be ESC O A"
        );
    }

    /// Regression: BackTab (Shift+Tab) must emit CSI Z (ESC[Z).
    /// crossterm reports ESC[Z as KeyCode::BackTab (not Tab with SHIFT).
    /// Without this, Shift+Tab was silently dropped — returning None from
    /// key_event_to_bytes_with_features — so Claude Code and other agents
    /// never received the keystroke.
    #[test]
    fn backtab_emits_csi_z() {
        let _log = create_test_log("backtab_bytes");

        // KeyCode::BackTab is what crossterm emits for ESC[Z (legacy BackTab)
        let backtab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&backtab, false),
            Some(b"\x1b[Z".to_vec()),
            "BackTab must emit CSI Z (ESC[Z)"
        );

        // Also verify Tab+Shift still works (enhanced keyboard protocol path)
        let shift_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);
        assert_eq!(
            key_event_to_bytes_with_features(&shift_tab, false),
            Some(b"\x1b[Z".to_vec()),
            "Tab+Shift must also emit CSI Z (ESC[Z)"
        );

        // Regression: BackTab with extra modifiers (Alt, Ctrl) must NOT
        // produce a double-ESC prefix. The CSI Z sequence already starts
        // with ESC, so maybe_meta must NOT be applied.
        let alt_backtab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::ALT);
        assert_eq!(
            key_event_to_bytes_with_features(&alt_backtab, false),
            Some(b"\x1b[Z".to_vec()),
            "Alt+BackTab must emit plain CSI Z — no double ESC"
        );

        let alt_shift_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT | KeyModifiers::ALT);
        assert_eq!(
            key_event_to_bytes_with_features(&alt_shift_tab, false),
            Some(b"\x1b[Z".to_vec()),
            "Alt+Shift+Tab must emit plain CSI Z — no double ESC"
        );
    }

    /// Regression: Modified tilde-family keys must include the semicolon separator
    /// between key number and modifier. E.g. Shift+Delete = ESC[3;2~ (NOT ESC[32~).
    /// Previously, `mod_suffix(mods)[1..]` stripped the semicolon.
    #[test]
    fn modified_tilde_family_keys_include_semicolon_separator() {
        let _log = create_test_log("modified_tilde_keys");

        // Shift+Delete → ESC [ 3 ; 2 ~
        let shift_del = KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT);
        assert_eq!(
            key_event_to_bytes_with_features(&shift_del, false),
            Some(b"\x1b[3;2~".to_vec()),
            "Shift+Delete must be ESC[3;2~ (not ESC[32~)"
        );

        // Ctrl+PageUp → ESC [ 5 ; 5 ~
        let ctrl_pgup = KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL);
        assert_eq!(
            key_event_to_bytes_with_features(&ctrl_pgup, false),
            Some(b"\x1b[5;5~".to_vec()),
            "Ctrl+PageUp must be ESC[5;5~ (not ESC[55~)"
        );

        // Alt+Insert → ESC [ 2 ; 3 ~
        let alt_ins = KeyEvent::new(KeyCode::Insert, KeyModifiers::ALT);
        assert_eq!(
            key_event_to_bytes_with_features(&alt_ins, false),
            Some(b"\x1b[2;3~".to_vec()),
            "Alt+Insert must be ESC[2;3~ (not ESC[23~)"
        );

        // Ctrl+Shift+PageDown → ESC [ 6 ; 6 ~
        let cs_pgdn = KeyEvent::new(
            KeyCode::PageDown,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert_eq!(
            key_event_to_bytes_with_features(&cs_pgdn, false),
            Some(b"\x1b[6;6~".to_vec()),
            "Ctrl+Shift+PageDown must be ESC[6;6~"
        );

        // Unmodified Delete → ESC [ 3 ~ (no semicolon, no modifier number)
        let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&del, false),
            Some(b"\x1b[3~".to_vec()),
            "Unmodified Delete must be ESC[3~ (no modifier suffix)"
        );
    }

    /// Regression: Modified function keys must include the semicolon separator.
    /// E.g. Shift+F1 = ESC[11;2~ (NOT ESC[112~).
    #[test]
    fn modified_function_keys_include_semicolon_separator() {
        let _log = create_test_log("modified_fkeys");

        // Shift+F1 → ESC [ 11 ; 2 ~
        let shift_f1 = KeyEvent::new(KeyCode::F(1), KeyModifiers::SHIFT);
        assert_eq!(
            key_event_to_bytes_with_features(&shift_f1, false),
            Some(b"\x1b[11;2~".to_vec()),
            "Shift+F1 must be ESC[11;2~ (not ESC[112~)"
        );

        // Ctrl+F5 → ESC [ 15 ; 5 ~
        let ctrl_f5 = KeyEvent::new(KeyCode::F(5), KeyModifiers::CONTROL);
        assert_eq!(
            key_event_to_bytes_with_features(&ctrl_f5, false),
            Some(b"\x1b[15;5~".to_vec()),
            "Ctrl+F5 must be ESC[15;5~ (not ESC[155~)"
        );

        // Alt+F12 → ESC [ 24 ; 3 ~
        let alt_f12 = KeyEvent::new(KeyCode::F(12), KeyModifiers::ALT);
        assert_eq!(
            key_event_to_bytes_with_features(&alt_f12, false),
            Some(b"\x1b[24;3~".to_vec()),
            "Alt+F12 must be ESC[24;3~ (not ESC[243~)"
        );

        // Unmodified F3 → ESC [ 13 ~ (no modifier suffix)
        let f3 = KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&f3, false),
            Some(b"\x1b[13~".to_vec()),
            "Unmodified F3 must be ESC[13~ (no modifier suffix)"
        );
    }

    /// Home/End keys without modifiers must emit the short form.
    #[test]
    fn home_end_emit_short_csi_without_modifiers() {
        let _log = create_test_log("home_end_bytes");

        let home = KeyEvent::new(KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&home, false),
            Some(b"\x1b[H".to_vec()),
            "Home must be ESC [ H"
        );

        let end = KeyEvent::new(KeyCode::End, KeyModifiers::NONE);
        assert_eq!(
            key_event_to_bytes_with_features(&end, false),
            Some(b"\x1b[F".to_vec()),
            "End must be ESC [ F"
        );
    }

    /// Guard for tests that mutate environment variables.
    /// `std::env::set_var` / `remove_var` are process-global, so we
    /// serialize tests that touch TERM via this mutex.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// When TERM is absent, `ensure_term_is_set` should set xterm-256color.
    #[test]
    fn ensure_term_is_set_provides_fallback_when_absent() {
        let _log = create_test_log("ensure_term_fallback");

        let _lock = ENV_MUTEX.lock().unwrap();

        // Save and clear TERM
        let original = std::env::var("TERM").ok();
        #[allow(clippy::disallowed_methods)]
        {
            std::env::remove_var("TERM");
        }

        ensure_term_is_set();
        assert_eq!(
            std::env::var("TERM").unwrap(),
            "xterm-256color",
            "TERM should default to xterm-256color when absent"
        );

        // Restore original value
        #[allow(clippy::disallowed_methods)]
        match original {
            Some(val) => std::env::set_var("TERM", val),
            None => std::env::remove_var("TERM"),
        }
    }

    /// When TERM is already set to a value with a valid terminfo entry,
    /// `ensure_term_is_set` must not overwrite it.
    #[test]
    fn ensure_term_is_set_preserves_existing_valid_value() {
        let _log = create_test_log("ensure_term_preserves");

        let _lock = ENV_MUTEX.lock().unwrap();

        // Save original and set a known-good value.
        // xterm-256color is guaranteed to exist (it's our own fallback).
        let original = std::env::var("TERM").ok();
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("TERM", "xterm-256color");
        }

        ensure_term_is_set();
        assert_eq!(
            std::env::var("TERM").unwrap(),
            "xterm-256color",
            "TERM should not be overwritten when it has a valid terminfo entry"
        );

        // Restore original value
        #[allow(clippy::disallowed_methods)]
        match original {
            Some(val) => std::env::set_var("TERM", val),
            None => std::env::remove_var("TERM"),
        }
    }

    /// When TERM is set to a value WITHOUT a terminfo entry (e.g.
    /// xterm-ghostty on a host that lacks it), `ensure_term_is_set`
    /// must fall back to xterm-256color.
    #[test]
    fn ensure_term_is_set_replaces_invalid_terminfo() {
        let _log = create_test_log("ensure_term_invalid");

        let _lock = ENV_MUTEX.lock().unwrap();

        let original = std::env::var("TERM").ok();
        // Use a deliberately nonexistent terminal name.
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("TERM", "absolutely-nonexistent-terminal-42");
        }

        ensure_term_is_set();
        assert_eq!(
            std::env::var("TERM").unwrap(),
            TERM_FALLBACK,
            "TERM should fall back when terminfo entry is missing"
        );

        // Restore original value
        #[allow(clippy::disallowed_methods)]
        match original {
            Some(val) => std::env::set_var("TERM", val),
            None => std::env::remove_var("TERM"),
        }
    }

    /// `term_has_terminfo` returns true for xterm-256color, which is
    /// universally available.
    ///
    /// Unix-only: Windows has no terminfo database, so `term_has_terminfo`
    /// always returns false there - the lookup it exercises is meaningless
    /// on Windows.
    #[cfg(unix)]
    #[test]
    fn term_has_terminfo_finds_xterm_256color() {
        let _log = create_test_log("terminfo_lookup");

        assert!(
            term_has_terminfo("xterm-256color"),
            "xterm-256color must have a terminfo entry"
        );
    }

    /// `term_has_terminfo` returns false for a nonexistent terminal.
    #[test]
    fn term_has_terminfo_rejects_nonexistent() {
        let _log = create_test_log("terminfo_nonexistent");

        assert!(
            !term_has_terminfo("absolutely-nonexistent-terminal-42"),
            "Nonexistent terminal must not have a terminfo entry"
        );
    }

    /// `term_has_terminfo` returns false for empty strings.
    #[test]
    fn term_has_terminfo_rejects_empty() {
        let _log = create_test_log("terminfo_empty");

        assert!(
            !term_has_terminfo(""),
            "Empty terminal name must not have a terminfo entry"
        );
    }

    /// A mode change written through a queue (the live relay) may never land:
    /// the queue can be abandoned at exit with a disable still in it. So a
    /// queued disable must leave the mode recorded, and the release at
    /// teardown must still turn it off on the terminal.
    #[test]
    fn a_queued_mouse_mirror_disable_keeps_the_mode_for_cleanup() {
        let mut log = create_test_log("queued_mouse_mirror_disable");
        let mut queued = Vec::new();
        write_mouse_mirror_on(&mut queued, b"\x1b[?1002h\x1b[?1006h", &[1002, 1006])
            .expect("queue the enable");
        write_mouse_mirror_on(&mut queued, b"\x1b[?1002l\x1b[?1006l", &[])
            .expect("queue the disable");
        let recorded = MIRRORED_MOUSE_MODES.lock().unwrap_or_else(|p| p.into_inner()).clone();
        use std::io::Write as _;
        let _ = writeln!(log, "queued={queued:?} recorded={recorded:?}");
        assert_eq!(
            recorded,
            vec![1002, 1006],
            "a disable that was only queued must not drop the modes cleanup turns off"
        );
    }
}
