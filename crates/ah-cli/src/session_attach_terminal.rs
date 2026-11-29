// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: the terminal side of `ah session attach`.
//!
//! What makes an attach feel like `tmux attach` rather than a log tail is all
//! here, and all of it is transport-independent: the terminal goes raw so the
//! session sees the user's keys rather than a line-buffered echo, window
//! changes propagate so the remote PTY matches the local window, and a detach
//! key leaves without killing anything.
//!
//! Every piece is applied around [`crate::show_execution::run_follower_with_options`]
//! rather than inside it, so a local attach and a fleet attach differ in
//! exactly one thing: which stream they are handed.

use std::io::IsTerminal;
use std::time::Duration;

use ah_core::task_manager_wire::RunnerReplacingPayload;
use ah_passthrough_protocol::FollowerToServer;
use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::attach_chrome;

use crate::show_execution::{
    FollowerOptions, FollowerStdio, PredictionMode, PredictionTransport, RunnerEvent,
    RunnerEventSink, run_follower_with_options,
};

/// The default detach prefix — Ctrl-b, as in tmux and screen's `C-b`.
pub const DETACH_PREFIX: u8 = 0x02;
/// The key that, after the prefix, detaches.
pub const DETACH_KEY: u8 = b'd';

/// The leader of the viewer's commands: `Ctrl+^` (0x1e), then a key.
///
/// The same leader the in-process viewer uses (`crates/ah-tui/src/record.rs`).
pub const CLOSE_LEADER: u8 = 0x1e;

/// A command the viewer runs on its own, rather than sending to the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// `Ctrl+^ F10`: stop the session; the viewer follows until it ends.
    Close,
    /// `Ctrl+^ h` or `Ctrl+^ ?`: open the command palette.
    Palette,
    /// `Ctrl+^ t` or `Ctrl+^ F4`: open the AH TUI in this terminal, and come
    /// back here when it exits.
    SwitchTui,
    /// `Ctrl+^ v` or `Ctrl+^ V`: open the version popup
    /// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the
    /// attach viewer).
    Versions,
}

/// Each leader command and the keys that name it: the mnemonic followers `h`
/// and `v` (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2), the attached
/// viewer's own switch follower `t`
/// (`ah_tui::live_keys::ATTACH_SWITCH_FOLLOWER`; the live recorder's is
/// `Tab`, `specs/TUI-Keyboard-Shortcuts.md`), which the palette rows name, and
/// the commands' own keys. `F4`
/// is named both ways a terminal sends it: SS3 (`ESC O S`, what tmux sends)
/// and the xterm form the recorder re-encodes it to (`ESC [ 1 4 ~`). A
/// follower matches with or without Shift, so `v` and `V` both name the
/// version popup.
const LEADER_COMMANDS: &[(&[u8], Command)] = &[
    (b"\x1b[21~", Command::Close),
    (b"?", Command::Palette),
    (b"h", Command::Palette),
    (
        ah_tui::live_keys::ATTACH_SWITCH_FOLLOWER.as_bytes(),
        Command::SwitchTui,
    ),
    (b"\x1bOS", Command::SwitchTui),
    (b"\x1b[14~", Command::SwitchTui),
    (b"v", Command::Versions),
    (b"V", Command::Versions),
];

/// Splits a keystroke stream into "send this on", "the user detached" and "the
/// viewer should run a command".
///
/// Two-key sequences rather than a single key because a single one could
/// never be typed INTO the session — and an attach that cannot transmit some
/// byte is a subtly broken terminal. Pressing a leader twice sends one
/// literal leader through, as Ctrl-b does.
#[derive(Debug, Default)]
pub struct DetachScanner {
    prefix_seen: bool,
    /// The bytes after a leader, while they may still complete a command.
    leader_pending: Option<Vec<u8>>,
}

/// What a chunk of local input amounted to.
#[derive(Debug, PartialEq, Eq)]
pub struct ScanOutcome {
    /// Bytes to forward to the session.
    pub forward: Vec<u8>,
    /// Whether the user asked to detach. Bytes after the detach key in the
    /// same chunk are discarded: the attachment is over.
    pub detach: bool,
    /// A command the viewer runs, if the chunk named one.
    pub command: Option<Command>,
    /// Bytes after a command in the same chunk, for the command's own UI (the
    /// palette takes the keys that follow it). Empty when no command was named.
    pub rest: Vec<u8>,
}

impl DetachScanner {
    /// Whether the keys seen so far end inside a sequence: a detach prefix or a
    /// leader whose command is not complete yet.
    pub fn is_pending(&self) -> bool {
        self.prefix_seen || self.leader_pending.is_some()
    }

    pub fn scan(&mut self, input: &[u8]) -> ScanOutcome {
        let mut forward = Vec::with_capacity(input.len());
        for (index, &byte) in input.iter().enumerate() {
            if let Some(pending) = self.leader_pending.as_mut() {
                pending.push(byte);
                let mut command = None;
                let mut could_extend = false;
                for (sequence, name) in LEADER_COMMANDS {
                    if pending.as_slice() == *sequence {
                        command = Some(*name);
                    } else if sequence.starts_with(pending) {
                        could_extend = true;
                    }
                }
                if let Some(command) = command {
                    self.leader_pending = None;
                    return ScanOutcome {
                        forward,
                        detach: false,
                        command: Some(command),
                        rest: input[index + 1..].to_vec(),
                    };
                }
                if could_extend {
                    continue;
                }
                // Not a command: the leader and the bytes matched so far belong to
                // the session. A second leader on its own is a literal leader and
                // starts nothing; otherwise the mismatching byte is scanned again.
                let pending = self.leader_pending.take().unwrap_or_default();
                if pending.as_slice() == [CLOSE_LEADER] {
                    forward.push(CLOSE_LEADER);
                    continue;
                }
                forward.push(CLOSE_LEADER);
                forward.extend_from_slice(&pending[..pending.len() - 1]);
                let last = pending[pending.len() - 1];
                let rescanned = self.scan(&[last]);
                forward.extend_from_slice(&rescanned.forward);
                if rescanned.detach || rescanned.command.is_some() {
                    return ScanOutcome {
                        forward,
                        detach: rescanned.detach,
                        command: rescanned.command,
                        rest: input[index + 1..].to_vec(),
                    };
                }
                continue;
            }
            if self.prefix_seen {
                self.prefix_seen = false;
                match byte {
                    DETACH_KEY => {
                        return ScanOutcome {
                            forward,
                            detach: true,
                            command: None,
                            rest: Vec::new(),
                        };
                    }
                    // Prefix twice: the user meant a literal prefix byte.
                    DETACH_PREFIX => forward.push(DETACH_PREFIX),
                    // Any other key: the prefix was not a command after all,
                    // so both bytes belong to the session. Swallowing the
                    // prefix here would make Ctrl-b unusable inside e.g. an
                    // editor that binds it.
                    other => {
                        forward.push(DETACH_PREFIX);
                        forward.push(other);
                    }
                }
                continue;
            }
            if byte == DETACH_PREFIX {
                self.prefix_seen = true;
                continue;
            }
            if byte == CLOSE_LEADER {
                self.leader_pending = Some(Vec::new());
                continue;
            }
            forward.push(byte);
        }
        ScanOutcome {
            forward,
            detach: false,
            command: None,
            rest: Vec::new(),
        }
    }
}

/// Restores the terminal on the way out, however the attach ends.
///
/// A panic, a dropped connection and an ordinary detach all leave the terminal
/// as they found it: an attach that exits in raw mode leaves the user with a
/// shell that does not echo, which looks like their machine broke.
pub struct RawModeGuard {
    engaged: bool,
}

impl RawModeGuard {
    /// Enter raw mode when there is a real terminal to put into it.
    ///
    /// Not an error when there is not: `ah session attach` piped into
    /// something is a legitimate way to capture a session, and it simply has
    /// no terminal modes to change.
    pub fn engage() -> Self {
        if !std::io::stdin().is_terminal() {
            return Self { engaged: false };
        }
        match crossterm::terminal::enable_raw_mode() {
            Ok(()) => Self { engaged: true },
            Err(_) => Self { engaged: false },
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.engaged {
            crate::viewer_upgrade::leave_raw_mode();
        }
    }
}

/// The local window size, when there is a terminal to ask.
pub fn current_viewport() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((80, 24))
}

/// How an attachment ended, which is the difference the user cares about.
#[derive(Debug, PartialEq, Eq)]
pub enum AttachExit {
    /// The user pressed the detach key. The session keeps running.
    Detached,
    /// The session itself ended. `status` is the recorded command's exit
    /// status when the recorder reported one (`None` when it reported the
    /// unknown-status sentinel, or ended without reporting).
    SessionEnded { status: Option<u32> },
    /// The runner told the viewer it was replacing the agent and released the
    /// session socket, and no new runner answered within the reconnect window
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 6). The session may
    /// still be recoverable; the viewer cannot tell.
    ReplacementLost { waited: Duration },
}

/// What a viewer's exit status is when [`AttachExit::ReplacementLost`]:
/// `EX_TEMPFAIL`, the status the spec gives a session whose rollback failed.
pub const REPLACEMENT_LOST_EXIT: u32 = 75;

/// How long a viewer waits for the runner that replaces its own: the stop
/// budget (30 s) and the resume budget (120 s) of `specs/Live-Upgrades.md`
/// § Stop and resume, steps 3 and 6, whose sum is the "reconnect window".
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(30 + 120);
/// The first pause between reconnection attempts; it doubles up to
/// [`RECONNECT_BACKOFF_CAP`].
pub const RECONNECT_BACKOFF_START: Duration = Duration::from_millis(100);
/// The longest pause between reconnection attempts.
pub const RECONNECT_BACKOFF_CAP: Duration = Duration::from_secs(2);

/// The env var that shortens [`RECONNECT_WINDOW`], in milliseconds. Unset in
/// production; the test suite sets it, and only a build with the
/// `attach-tui-seam` feature reads it.
pub const RECONNECT_WINDOW_ENV: &str = "AH_ATTACH_RECONNECT_WINDOW_MS";

/// The reconnect window given the seam's variable. A production build ignores
/// the variable, so a user's environment cannot cut the window short.
#[must_use]
pub fn reconnect_window(value: Option<std::ffi::OsString>) -> Duration {
    let from_seam = if cfg!(feature = "attach-tui-seam") {
        value
            .and_then(|value| value.to_str()?.parse::<u64>().ok())
            .map(Duration::from_millis)
    } else {
        None
    };
    from_seam.unwrap_or(RECONNECT_WINDOW)
}

/// A connection attempt to the session, for [`Reconnect`].
pub type Connecting<S> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<S>> + Send>>;

/// How a viewer finds its session again after its runner replaced itself:
/// where it connects, how long it keeps trying and what its placeholder is
/// titled. Only a viewer of the runner's own socket (the local route) has one;
/// a viewer that reaches the session through a daemon or a server does not
/// follow a hand-over, and ends with its stream as before.
pub struct Reconnect<S> {
    title: String,
    window: Duration,
    connect: std::sync::Arc<dyn Fn() -> Connecting<S> + Send + Sync>,
}

impl<S> Reconnect<S> {
    pub fn new(
        title: impl Into<String>,
        window: Duration,
        connect: impl Fn() -> Connecting<S> + Send + Sync + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            window,
            connect: std::sync::Arc::new(connect),
        }
    }

    /// Connect, trying again with a capped backoff until `deadline`. Always
    /// makes one attempt, so a window of nothing still tries once.
    ///
    /// `pause` is the backoff's current pause, kept by the caller across
    /// connections so that a listener that accepts and closes is not retried
    /// faster than one that refuses.
    async fn connect_before(
        &self,
        deadline: tokio::time::Instant,
        pause: &mut Duration,
    ) -> Option<S> {
        loop {
            if let Ok(Ok(stream)) = tokio::time::timeout_at(deadline, (self.connect)()).await {
                return Some(stream);
            }
            // At the deadline there is nothing left to wait: give up, and do
            // not spin on a zero-length wait.
            let remaining = deadline
                .checked_duration_since(tokio::time::Instant::now())
                .filter(|left| !left.is_zero())?;
            tokio::time::sleep((*pause).min(remaining)).await;
            *pause = (*pause * 2).min(RECONNECT_BACKOFF_CAP);
        }
    }
}

impl Reconnect<ah_core::task_manager_ipc::BoxedIpcStream> {
    /// The reconnection of a viewer of the runner's session socket `socket`,
    /// with the window [`reconnect_window`] gives.
    pub fn local(session_id: &str, socket: &std::path::Path) -> Self {
        let socket = socket.to_path_buf();
        Self::new(
            format!("Agent Harbor session {session_id}"),
            reconnect_window(std::env::var_os(RECONNECT_WINDOW_ENV)),
            move || {
                let socket = socket.clone();
                Box::pin(async move { connect_local(&socket).await })
            },
        )
    }
}

/// Run an attached terminal over `stream` until the user detaches or the
/// session ends.
///
/// `on_close` runs when the user asks to close the session (`Ctrl+^ F10`); the
/// attach goes on until the session ends, so the viewer shows the stop.
pub type OnClose = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The env var naming the program `Ctrl+^ F4` runs in place of `ah tui`. Unset
/// in production; the test suite points it at a stand-in, and only a build with
/// the `attach-tui-seam` feature reads it.
pub const TUI_COMMAND_ENV: &str = "AH_ATTACH_TUI_COMMAND";

/// The program the viewer runs for `Ctrl+^ F4` instead of `ah tui`, given the
/// seam's variable. A production build ignores the variable, so a user's
/// environment cannot redirect the key to another program.
#[must_use]
pub fn tui_program_override(value: Option<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    if cfg!(feature = "attach-tui-seam") {
        value
    } else {
        None
    }
}

/// The viewer's screen, shared by the output path, the resize path and the
/// input path: the agent's output as the screen model sees it, and whether the
/// output is held back while the AH TUI has the terminal.
#[derive(Clone)]
struct ViewerState {
    screen: std::sync::Arc<std::sync::Mutex<crate::attach_screen::AttachScreen>>,
    suspended: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// What the viewer is busy with beyond showing the agent: nothing
    /// ([`HOLDER_IDLE`]), an interaction of the user's ([`HOLDER_INTERACTING`]:
    /// a pending `Ctrl+^` chord, the palette, the AH TUI) or an upgrade
    /// ([`HOLDER_UPGRADING`]). Each waits for the other to end
    /// (`specs/Live-Upgrades.md` § Trigger).
    holder: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// What the status row reports after its caption (a failed upgrade).
    notice: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Set from the runner's `RunnerReplacing` to its abort or to the first
    /// frame of the runner that replaced it: the agent's output goes to the
    /// screen model only, under the upgrade placeholder, and the user's keys
    /// are held back ([`relay_input`]). A watch, so the input path waits on it.
    replacing: std::sync::Arc<tokio::sync::watch::Sender<Option<RunnerReplacingPayload>>>,
    /// The title of the upgrade placeholder.
    title: std::sync::Arc<str>,
}

const HOLDER_IDLE: u8 = 0;
const HOLDER_INTERACTING: u8 = 1;
const HOLDER_UPGRADING: u8 = 2;

impl ViewerState {
    fn new(agent_rows: u16, agent_cols: u16) -> Self {
        Self {
            screen: std::sync::Arc::new(std::sync::Mutex::new(
                crate::attach_screen::AttachScreen::new(agent_rows, agent_cols),
            )),
            suspended: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            holder: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(HOLDER_IDLE)),
            notice: std::sync::Arc::new(std::sync::Mutex::new(None)),
            replacing: std::sync::Arc::new(tokio::sync::watch::channel(None).0),
            title: std::sync::Arc::from("Agent Harbor"),
        }
    }

    fn with_title(mut self, title: &str) -> Self {
        self.title = std::sync::Arc::from(title);
        self
    }

    /// The fence the runner announced, while it stands.
    fn replacing(&self) -> Option<RunnerReplacingPayload> {
        self.replacing.borrow().clone()
    }

    fn is_replacing(&self) -> bool {
        self.replacing.borrow().is_some()
    }

    fn set_replacing(&self, fence: Option<RunnerReplacingPayload>) {
        self.replacing.send_replace(fence);
    }

    /// Whether the agent's output stays off the terminal: the AH TUI or the
    /// palette has it, or the upgrade placeholder holds it.
    fn output_held(&self) -> bool {
        self.suspended.load(std::sync::atomic::Ordering::SeqCst) || self.is_replacing()
    }

    /// Take the viewer for an interaction of the user's; `false` while an
    /// upgrade holds it. Taking it again while interacting succeeds.
    fn begin_interaction(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        match self.holder.compare_exchange(HOLDER_IDLE, HOLDER_INTERACTING, SeqCst, SeqCst) {
            Ok(_) | Err(HOLDER_INTERACTING) => true,
            Err(_) => false,
        }
    }

    fn end_interaction(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let _ = self.holder.compare_exchange(HOLDER_INTERACTING, HOLDER_IDLE, SeqCst, SeqCst);
    }

    /// Take the viewer for an upgrade; `false` while the user is interacting.
    fn begin_upgrade(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.holder
            .compare_exchange(HOLDER_IDLE, HOLDER_UPGRADING, SeqCst, SeqCst)
            .is_ok()
    }

    fn end_upgrade(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let _ = self.holder.compare_exchange(HOLDER_UPGRADING, HOLDER_IDLE, SeqCst, SeqCst);
    }

    fn notice(&self) -> Option<String> {
        self.notice.lock().ok().and_then(|notice| notice.clone())
    }

    fn set_notice(&self, text: Option<String>) {
        if let Ok(mut notice) = self.notice.lock() {
            *notice = text;
        }
    }

    /// The status row for a `rows` by `cols` window, with the current notice.
    fn status_row(&self, rows: u16, cols: u16) -> Vec<u8> {
        attach_chrome::status_row(rows, cols, self.notice().as_deref())
    }

    fn feed(&self, bytes: &[u8]) {
        if let Ok(mut screen) = self.screen.lock() {
            screen.feed(bytes);
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        self.screen.lock().map(|screen| screen.snapshot()).unwrap_or_default()
    }
}

/// Watches the agent's output for a full terminal reset (RIS, `ESC c`), which
/// clears the whole terminal, the viewer's status row and its scroll region
/// included. The screen snapshot a late viewer is painted from starts with
/// one, and an agent may send one itself. A reset split across two writes is
/// still seen.
#[derive(Default)]
struct FullResetWatch {
    after_escape: bool,
}

impl FullResetWatch {
    /// Whether `bytes`, following everything seen before, contain a full reset.
    fn saw_reset(&mut self, bytes: &[u8]) -> bool {
        let mut seen = false;
        for &byte in bytes {
            if self.after_escape && byte == b'c' {
                seen = true;
            }
            self.after_escape = byte == 0x1b;
        }
        seen
    }
}

/// The follower's stdout: the agent's output goes to the terminal and to the
/// screen model, so the model always matches what the viewer has drawn. While
/// the AH TUI has the terminal the output goes to the model only.
///
/// After output that reset the terminal, the viewer's chrome (the scroll region
/// and the status row) is drawn again at the next flush, which the follower
/// issues after each frame, so it lands after the whole frame. The chrome is not
/// the agent's: it never reaches the screen model.
struct ScreenWriter<W> {
    inner: W,
    state: ViewerState,
    /// The viewer's window, `(cols, rows)`, read when the chrome is redrawn.
    window: fn() -> (u16, u16),
    resets: FullResetWatch,
    /// Chrome bytes still to write before the next flush completes.
    chrome: Vec<u8>,
    chrome_lost: bool,
}

impl<W> ScreenWriter<W> {
    fn new(inner: W, state: ViewerState, window: fn() -> (u16, u16)) -> Self {
        Self {
            inner,
            state,
            window,
            resets: FullResetWatch::default(),
            chrome: Vec::new(),
            chrome_lost: false,
        }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for ScreenWriter<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.state.output_held() {
            // The TUI has the terminal, or the upgrade placeholder holds it;
            // the chrome is repainted when it is the agent's again.
            self.state.feed(buf);
            return std::task::Poll::Ready(Ok(buf.len()));
        }
        match std::pin::Pin::new(&mut self.inner).poll_write(cx, buf) {
            // Feed only what the terminal took: a partial write is retried by the
            // caller with the rest, which must not reach the model twice.
            std::task::Poll::Ready(Ok(written)) => {
                let this = &mut *self;
                this.state.feed(&buf[..written]);
                if this.resets.saw_reset(&buf[..written]) {
                    this.chrome_lost = true;
                }
                std::task::Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        if this.state.output_held() {
            // The AH TUI took the terminal after the reset; the chrome is
            // repainted when it exits, and must not be drawn over it.
            this.chrome_lost = false;
        }
        if this.chrome_lost && this.chrome.is_empty() {
            this.chrome_lost = false;
            let (cols, rows) = (this.window)();
            this.chrome = this.state.status_row(rows, cols);
        }
        while !this.chrome.is_empty() {
            match std::pin::Pin::new(&mut this.inner).poll_write(cx, &this.chrome) {
                std::task::Poll::Ready(Ok(0)) => {
                    return std::task::Poll::Ready(Err(std::io::ErrorKind::WriteZero.into()));
                }
                std::task::Poll::Ready(Ok(written)) => {
                    this.chrome.drain(..written);
                }
                std::task::Poll::Ready(Err(error)) => return std::task::Poll::Ready(Err(error)),
                std::task::Poll::Pending => return std::task::Poll::Pending,
            }
        }
        std::pin::Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Draw `bytes` on the terminal, outside the agent's output path.
async fn paint(bytes: &[u8]) {
    let mut stdout = tokio::io::stdout();
    let _ = stdout.write_all(bytes).await;
    let _ = stdout.flush().await;
}

/// Repaint the agent's screen from the model, then the status row; while the
/// runner is being replaced, the upgrade placeholder instead.
async fn repaint_agent(state: &ViewerState) {
    let (cols, rows) = current_viewport();
    if let Some(fence) = state.replacing() {
        let rows_text = state.screen.lock().map(|screen| screen.rows_text()).unwrap_or_default();
        paint(&attach_chrome::placeholder_with_line(
            &rows_text,
            rows,
            cols,
            &state.title,
            &attach_chrome::replacing_line(&fence.from_text(), &fence.to_text()),
        ))
        .await;
        return;
    }
    paint(&attach_chrome::repaint(
        &state.snapshot(),
        rows,
        cols,
        state.notice().as_deref(),
    ))
    .await;
}

/// What the palette made of one chunk of keys.
enum PaletteStep {
    /// Escape or Enter: close the palette.
    Dismiss,
    /// A command named by the chunk (a key sequence the palette maps to one).
    Command(Command),
    /// Printable text, and what is left of the filter after backspaces.
    Filter(String),
    /// Anything else: the palette stays as it is.
    Stay,
}

/// The palette's reading of one chunk of keys. None of them reach the agent
/// while the palette is open.
fn palette_step(chunk: &[u8], filter: &str) -> PaletteStep {
    if chunk.windows(3).any(|w| w == b"\x1bOS") || chunk.windows(5).any(|w| w == b"\x1b[14~") {
        return PaletteStep::Command(Command::SwitchTui);
    }
    if chunk.windows(5).any(|w| w == b"\x1b[21~") {
        return PaletteStep::Command(Command::Close);
    }
    if chunk == [0x1b] || chunk.iter().any(|byte| *byte == b'\r' || *byte == b'\n') {
        return PaletteStep::Dismiss;
    }
    if chunk.contains(&0x7f) || chunk.contains(&0x08) {
        let mut next = filter.to_string();
        for _ in chunk.iter().filter(|b| **b == 0x7f || **b == 0x08) {
            next.pop();
        }
        return PaletteStep::Filter(next);
    }
    let typed: String = chunk
        .iter()
        .filter(|byte| byte.is_ascii_graphic() || **byte == b' ')
        .map(|byte| char::from(*byte))
        .collect();
    if typed.is_empty() {
        return PaletteStep::Stay;
    }
    PaletteStep::Filter(format!("{filter}{typed}"))
}

/// The session's snapshot mode as the attached viewer learns it: empty until
/// the server answers (or for good, when it cannot), which reads as a session
/// that takes snapshots (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1).
pub type SnapshotModeCell = std::sync::Arc<std::sync::OnceLock<ah_tui::view_model::FsSnapshotMode>>;

/// The session's agent as the attach viewer learns it from the session record
/// (`GET /api/v1/sessions/{id}`), for the version popup's agent row
/// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the attach
/// viewer).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AttachAgentRecord {
    /// There is no server to ask, the answer failed or came too late: the
    /// row reads `unknown`.
    #[default]
    Unknown,
    /// The answer is awaited: the row reads `checking…`.
    Checking,
    /// The agent and version the session record names (`agent.agent`); a
    /// stand-in or empty version still reads `unknown`.
    Recorded {
        software: ah_domain_types::AgentSoftware,
        version: String,
    },
}

/// Where the attach's background request writes the session record's agent.
pub type AttachAgentCell = std::sync::Arc<std::sync::Mutex<AttachAgentRecord>>;

/// What the attach viewer learns about its session in the background, never
/// waited for: whether it takes snapshots (the palette's recorded-changes
/// row) and its agent (the version popup's agent row).
#[derive(Debug, Clone, Default)]
pub struct AttachSessionFacts {
    pub snapshots: SnapshotModeCell,
    pub agent: AttachAgentCell,
}

impl AttachSessionFacts {
    /// The agent record as known now.
    pub fn agent(&self) -> AttachAgentRecord {
        self.agent
            .lock()
            .map(|record| record.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    /// The version popup's sources as known now: this binary's version line
    /// (`long_version_string`), this machine's daemon for the hubs, and the
    /// agent the session record names.
    pub fn version_sources(&self) -> ah_tui::view_model::version_popup::VersionSources {
        attach_version_sources(&self.agent())
    }
}

/// The version popup's sources in the attach viewer for the agent `record`.
pub fn attach_version_sources(
    record: &AttachAgentRecord,
) -> ah_tui::view_model::version_popup::VersionSources {
    use ah_tui::view_model::version_popup::{LocalVersion, VersionSources};
    let (agent_software, agent_version) = match record {
        AttachAgentRecord::Recorded { software, version } => {
            (Some(*software), Some(version.clone()))
        }
        AttachAgentRecord::Unknown | AttachAgentRecord::Checking => (None, None),
    };
    VersionSources {
        local: Some(LocalVersion::from_version_line(
            &crate::version::long_version_string(),
        )),
        // This machine's daemon, found through its PID file and never started.
        daemon_pid_file: None,
        agent_software,
        agent_version,
        agent_pending: *record == AttachAgentRecord::Checking,
        replay: false,
    }
}

/// Show the palette and read keys until one of them closes it or names a
/// command. `rest` holds keys that came in the same read as the leader;
/// `snapshots` is the session's snapshot mode as known when the palette
/// opens, which decides whether the recorded-changes command is listed.
async fn palette_session(
    mut rest: Vec<u8>,
    stdin: &mut tokio::io::Stdin,
    snapshots: ah_tui::view_model::FsSnapshotMode,
) -> Option<Command> {
    let rows_all = attach_chrome::palette_rows(snapshots);
    let mut filter = String::new();
    let (cols, rows) = current_viewport();
    paint(&attach_chrome::palette(
        rows,
        cols,
        &filter,
        &attach_chrome::filtered_rows(&rows_all, &filter),
    ))
    .await;
    let mut buf = [0u8; 1024];
    loop {
        let chunk = if rest.is_empty() {
            use tokio::io::AsyncReadExt;
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => buf[..n].to_vec(),
            }
        } else {
            std::mem::take(&mut rest)
        };
        match palette_step(&chunk, &filter) {
            PaletteStep::Dismiss => return None,
            PaletteStep::Command(command) => return Some(command),
            PaletteStep::Filter(next) => filter = next,
            PaletteStep::Stay => continue,
        }
        let (cols, rows) = current_viewport();
        paint(&attach_chrome::palette(
            rows,
            cols,
            &filter,
            &attach_chrome::filtered_rows(&rows_all, &filter),
        ))
        .await;
    }
}

/// One input the version popup reads from the raw keys
/// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the attach
/// viewer, "While it is open").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupInput {
    /// A lone `ESC`: close the popup.
    Close,
    /// One of the shared popup's scroll keys (`Up`, `Down`, `PgUp`, `PgDn`,
    /// `Home`, `End`), from its CSI or SS3 form.
    Key(crossterm::event::KeyCode),
    /// A left-button press reported by the terminal's mouse tracking, at
    /// the zero-based cell (`column`, `row`).
    LeftPress { column: u16, row: u16 },
}

/// The version popup's reading of one read of raw keys. `Esc` closes it only
/// as an `ESC` byte alone in its read: a longer sequence starting with one is
/// a key, not an `Esc`. Every other byte, the leader included, does nothing.
pub fn popup_inputs(chunk: &[u8]) -> Vec<PopupInput> {
    use crossterm::event::KeyCode;
    if chunk == [0x1b] {
        return vec![PopupInput::Close];
    }
    let mut inputs = Vec::new();
    let mut index = 0;
    while index < chunk.len() {
        let rest = &chunk[index..];
        if rest.len() < 3 || rest[0] != 0x1b || !matches!(rest[1], b'[' | b'O') {
            index += 1;
            continue;
        }
        // SS3 (`ESC O A`) and the plain CSI forms of the cursor keys.
        let key = match rest[2] {
            b'A' => Some(KeyCode::Up),
            b'B' => Some(KeyCode::Down),
            b'H' => Some(KeyCode::Home),
            b'F' => Some(KeyCode::End),
            _ => None,
        };
        if let Some(key) = key {
            inputs.push(PopupInput::Key(key));
            index += 3;
            continue;
        }
        if rest[1] == b'O' {
            index += 3;
            continue;
        }
        // An SGR mouse report: `ESC [ < b ; x ; y M` (a press; `m` is a
        // release), coordinates one-based.
        if rest[2] == b'<' {
            let end = rest.iter().position(|b| matches!(b, b'M' | b'm'));
            if let Some(end) = end {
                let fields: Vec<u16> = std::str::from_utf8(&rest[3..end])
                    .unwrap_or_default()
                    .split(';')
                    .filter_map(|field| field.parse::<u16>().ok())
                    .collect();
                if let [button, column, row] = fields[..] {
                    // Bits 0-1 the button (0 left), 32 motion, 64 the wheel.
                    if rest[end] == b'M' && button & (3 | 32 | 64) == 0 {
                        inputs.push(PopupInput::LeftPress {
                            column: column.saturating_sub(1),
                            row: row.saturating_sub(1),
                        });
                    }
                }
                index += end + 1;
                continue;
            }
            break;
        }
        // An X10 mouse report: `ESC [ M` and three bytes, each value + 32.
        if rest[2] == b'M' {
            if let [button, column, row] = rest.get(3..6).unwrap_or_default() {
                if button.wrapping_sub(32) & (3 | 32 | 64) == 0 {
                    inputs.push(PopupInput::LeftPress {
                        column: u16::from(column.saturating_sub(33)),
                        row: u16::from(row.saturating_sub(33)),
                    });
                }
                index += 6;
                continue;
            }
            break;
        }
        // `ESC [ <number> ~`: the page and Home/End keys.
        let end = rest[2..].iter().position(|b| !b.is_ascii_digit()).map(|n| n + 2);
        match end {
            Some(end) if rest[end] == b'~' => {
                let key = match &rest[2..end] {
                    b"5" => Some(KeyCode::PageUp),
                    b"6" => Some(KeyCode::PageDown),
                    b"1" | b"7" => Some(KeyCode::Home),
                    b"4" | b"8" => Some(KeyCode::End),
                    _ => None,
                };
                inputs.extend(key.map(PopupInput::Key));
                index += end + 1;
            }
            _ => index += 2,
        }
    }
    inputs
}

/// Show the version popup and read keys until one closes it
/// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the attach
/// viewer). `rest` holds keys that came in the same read as the command.
/// Opening asks the daemon for its hubs and each hub for its version, and
/// each answer draws the popup again, as does the session record's agent
/// arriving and a change of the window's size; closing drops the requests
/// still awaited. The caller holds the agent's output off the terminal and
/// repaints the agent's screen afterwards.
async fn version_popup_session(
    mut rest: Vec<u8>,
    stdin: &mut tokio::io::Stdin,
    state: &ViewerState,
    facts: &AttachSessionFacts,
) {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use tokio::io::AsyncReadExt;
    let mut agent = facts.agent();
    let mut versions =
        ah_tui::view_model::version_popup::VersionPopupModel::new(attach_version_sources(&agent));
    let mut popup = ah_tui::view::version_popup::version_popup();
    versions.open();
    let mut window = current_viewport();
    paint(&attach_chrome::version_popup(
        &mut popup, &versions, window.1, window.0,
    ))
    .await;
    let mut ticks = tokio::time::interval(Duration::from_millis(100));
    let mut buf = [0u8; 1024];
    loop {
        let chunk = if rest.is_empty() {
            tokio::select! {
                read = stdin.read(&mut buf) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf[..n].to_vec(),
                },
                _ = ticks.tick() => Vec::new(),
            }
        } else {
            std::mem::take(&mut rest)
        };
        let mut redraw = false;
        for input in popup_inputs(&chunk) {
            // Whether the input closes the popup.
            let closes = match input {
                PopupInput::Close => true,
                PopupInput::Key(code) => {
                    matches!(
                        popup.handle_key(&KeyEvent::new(code, KeyModifiers::NONE)),
                        ah_tui::view::status_popup::PopupKeyOutcome::Close
                    )
                }
                PopupInput::LeftPress { column, row } => matches!(
                    popup.handle_click(column, row),
                    ah_tui::view::status_popup::PopupClickOutcome::Close
                ),
            };
            if closes {
                versions.close();
                return;
            }
            redraw = true;
        }
        let now_agent = facts.agent();
        if now_agent != agent {
            agent = now_agent;
            versions.set_sources(attach_version_sources(&agent));
            redraw = true;
        }
        let now_window = current_viewport();
        if now_window != window {
            // The status row and the agent's screen moved with the window:
            // they are drawn again under the popup.
            window = now_window;
            repaint_agent(state).await;
            redraw = true;
        }
        if versions.changed() || redraw {
            paint(&attach_chrome::version_popup(
                &mut popup, &versions, window.1, window.0,
            ))
            .await;
        }
    }
    versions.close();
}

/// Give the terminal to the AH TUI (`ah tui`, or the program
/// `AH_ATTACH_TUI_COMMAND` names), and come back to the agent's screen when it
/// exits.
async fn run_tui(state: &ViewerState) {
    state.suspended.store(true, std::sync::atomic::Ordering::SeqCst);
    paint(b"\x1b[r\x1b[2J\x1b[H").await;
    // The viewer holds raw mode from `RawModeGuard::engage`. The TUI is a child
    // that expects a terminal it can configure, so the viewer lets go of raw
    // mode for the child's run; crossterm keeps the saved state, so re-entering
    // raw mode is only meaningful after this explicit disable.
    crate::viewer_upgrade::leave_raw_mode();
    let program = tui_program_override(std::env::var_os(TUI_COMMAND_ENV));
    let status =
        tokio::task::spawn_blocking(move || -> std::io::Result<std::process::ExitStatus> {
            match program {
                // The pane's respawn spec is this viewer's, not the TUI's: a viewer
                // the TUI opened must not take it for its own.
                Some(program) => std::process::Command::new(program)
                    .env_remove(crate::viewer_respawn::NATIVE_SPEC_ENV)
                    .status(),
                None => {
                    let ah = std::env::current_exe()?;
                    std::process::Command::new(ah)
                        .arg("tui")
                        .env_remove(crate::viewer_respawn::NATIVE_SPEC_ENV)
                        .status()
                }
            }
        })
        .await;
    if !matches!(status, Ok(Ok(_))) {
        tracing::warn!(
            component = "ah-cli",
            operation = "attach",
            "the AH TUI did not run; back to the agent's screen"
        );
    }
    // The TUI restores the terminal to cooked mode when it exits, and the viewer
    // takes keys as bytes again only in raw mode: put it back before the repaint.
    let raw = crossterm::terminal::enable_raw_mode();
    if raw.is_err() {
        tracing::warn!(
            component = "ah-cli",
            operation = "attach",
            "could not put the terminal back in raw mode after the AH TUI"
        );
    }
    state.suspended.store(false, std::sync::atomic::Ordering::SeqCst);
    repaint_agent(state).await;
}

/// Compare the viewer's build with the host's current build every
/// [`crate::viewer_upgrade::POLL_INTERVAL`] and move to the current one when
/// they differ (`specs/Live-Upgrades.md` § Viewer Upgrades). An upgrade waits
/// for an interaction of the user's to end. A build whose upgrade failed is
/// not tried again by this viewer; a later build is.
async fn watch_for_upgrades(upgrade: crate::viewer_upgrade::ViewerUpgrade, state: ViewerState) {
    use crate::viewer_upgrade::{POLL_INTERVAL, current_build, pending_upgrade};
    let mut failed: Vec<std::path::PathBuf> = Vec::new();
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        let Some(target) = pending_upgrade(&upgrade.own_root, current_build()) else {
            continue;
        };
        // The viewer waits while the session's runner is being replaced: its
        // check could not prove a session that is about to release its socket
        // (`specs/Live-Upgrades.md` § Viewer Upgrades).
        if failed.iter().any(|root| root == target.root())
            || state.is_replacing()
            || !state.begin_upgrade()
        {
            continue;
        }
        let reason = upgrade_in_place(&upgrade, &state, &target).await;
        // Still here: the new build was not run. The viewer stays on its build
        // and says so where the user looks.
        tracing::warn!(
            component = "ah-cli",
            operation = "viewer_upgrade",
            version = %target.version(),
            reason = %reason,
            "the viewer stays on its build"
        );
        failed.push(target.root().to_path_buf());
        state.set_notice(Some(format!(
            "viewer upgrade to {} failed: {reason}",
            target.version()
        )));
        state.suspended.store(false, std::sync::atomic::Ordering::SeqCst);
        state.end_upgrade();
        repaint_agent(&state).await;
    }
}

/// Hold the pane with the placeholder, hand the restart state to `target`,
/// check it, and `execve` it (§ Restart in place, § Failure). Returns only when
/// the new build was not run, with the reason; the state file is gone then.
async fn upgrade_in_place(
    upgrade: &crate::viewer_upgrade::ViewerUpgrade,
    state: &ViewerState,
    target: &crate::viewer_upgrade::UpgradeTarget,
) -> String {
    use crate::viewer_upgrade::{CHECK_BUDGET, check_new_build};
    // The agent's output keeps reaching the screen model, not the terminal,
    // so it cannot draw over the placeholder.
    state.suspended.store(true, std::sync::atomic::Ordering::SeqCst);
    let rows_text = state.screen.lock().map(|screen| screen.rows_text()).unwrap_or_default();
    let (cols, rows) = current_viewport();
    paint(&attach_chrome::placeholder(
        &rows_text,
        rows,
        cols,
        &upgrade.title,
        &target.version(),
    ))
    .await;

    // The state goes away on every path but the `execve`, an abort of this
    // task (a detach or the session's end during the check) included.
    let state_file = StateFile(upgrade.state_file.clone());
    let mut restart = upgrade.state.clone();
    restart.terminal = crate::viewer_upgrade::user_terminal_mode();
    if let Err(error) = restart.write(&state_file.0) {
        return format!("its restart state could not be written: {error:#}");
    }
    if let Err(reason) = check_new_build(target, &state_file.0, CHECK_BUDGET).await {
        return reason;
    }
    exec_in_place(target, state_file)
}

/// A restart state file, removed when dropped unless it was handed to the new
/// build.
struct StateFile(std::path::PathBuf);

impl Drop for StateFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Replace this process with the checked new build. The terminal stays raw: the
/// state file carries the mode to restore, and the new viewer restores it when
/// it exits ([`crate::viewer_upgrade::RestartState::terminal`]).
#[cfg(unix)]
fn exec_in_place(target: &crate::viewer_upgrade::UpgradeTarget, state_file: StateFile) -> String {
    let error = crate::viewer_upgrade::exec_new_build(target, &state_file.0);
    format!("it could not be run: {error}")
}

#[cfg(not(unix))]
fn exec_in_place(_target: &crate::viewer_upgrade::UpgradeTarget, _state_file: StateFile) -> String {
    "a viewer upgrades in place only on Unix".to_string()
}

/// How a viewer predicts the echo of its keys (`crate::show_execution`).
#[derive(Debug, Clone, Copy)]
pub struct Prediction {
    pub mode: PredictionMode,
    /// The measured round trip above which prediction turns on.
    pub threshold: Duration,
    pub transport: PredictionTransport,
}

/// Run an attached terminal over `stream` until the user detaches or the
/// session ends.
///
/// `facts` receives whether the session takes filesystem snapshots and the
/// agent its record names, asked in the background so the attach never waits
/// for them: without snapshots the palette does not offer the
/// recorded-changes command (`specs/Session-Viewer-Status-Bar.md`
/// SVSB-AREQ1), and the version popup's agent row reads the record
/// (§ The version popup in the attach viewer). The status row shows only the
/// leader caption, so it has no changes segment either way.
///
/// `read_only` suppresses the input path entirely rather than filtering it:
/// a viewer has nothing to send, and not opening the path at all is one fewer
/// place for a bypass to hide. The executor enforces this again regardless.
///
/// With `upgrade`, the viewer moves to the host's current build in place when
/// it changes ([`watch_for_upgrades`]); on success this process is replaced and
/// the call never returns.
///
/// With `reconnect`, the viewer lives through its runner's replacement for an
/// agent upgrade (`specs/Live-Upgrades.md` § Stop and resume): after
/// `RunnerReplacing` it draws the placeholder, holds the user's keys, takes the
/// close of the stream for the hand-over and not for the session's end, and
/// connects again for as long as the window lasts ([`Following::run`]). Without
/// it, the viewer's stream ending is the session's end.
pub async fn run_attached_terminal<S>(
    stream: S,
    read_only: bool,
    prediction: Prediction,
    on_close: Option<OnClose>,
    facts: AttachSessionFacts,
    upgrade: Option<crate::viewer_upgrade::ViewerUpgrade>,
    reconnect: Option<Reconnect<S>>,
) -> Result<AttachExit>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _raw = RawModeGuard::engage();

    // The viewer's own screen: the last row is the status row, and the agent
    // gets the rest.
    let (window_cols, window_rows) = current_viewport();
    let (agent_cols, agent_rows) = attach_chrome::agent_viewport(window_rows, window_cols);
    let mut state = ViewerState::new(agent_rows, agent_cols);
    if let Some(reconnect) = &reconnect {
        state = state.with_title(&reconnect.title);
    }
    paint(&state.status_row(window_rows, window_cols)).await;

    // What outlives a connection: the user's keys and the viewer's own frames
    // (resizes) wait here, and each connection takes them through
    // [`relay_input`], so a hand-over loses none of them.
    let (keys_tx, keys_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel::<FollowerToServer>();
    let resize_task = spawn_resize_forwarder(control_tx.clone(), state.clone());

    let (detach_tx, detach_rx) = tokio::sync::oneshot::channel::<()>();
    let input_task = if read_only {
        // Nothing is ever queued: the relay finds the queue closed.
        drop(keys_tx);
        None
    } else {
        let input_state = state.clone();
        Some(tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut stdin = tokio::io::stdin();
            let mut scanner = DetachScanner::default();
            let mut buf = [0u8; 1024];
            let mut detach_tx = Some(detach_tx);
            loop {
                let n = match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                let outcome = scanner.scan(&buf[..n]);
                if !outcome.forward.is_empty() && keys_tx.send(outcome.forward).is_err() {
                    return;
                }
                if outcome.detach {
                    if let Some(tx) = detach_tx.take() {
                        let _ = tx.send(());
                    }
                    return;
                }
                // A chord the user has started is an interaction an upgrade waits
                // for; while an upgrade holds the viewer, the keys still reach the
                // agent, and only the viewer's own commands wait.
                if scanner.is_pending() {
                    input_state.begin_interaction();
                }
                let mut next = outcome.command;
                let mut rest = outcome.rest;
                while let Some(command) = next.take() {
                    match command {
                        Command::Close => {
                            // The session keeps running until the stop takes effect,
                            // and the viewer keeps following it, so it ends with it.
                            if let Some(on_close) = &on_close {
                                on_close();
                            }
                        }
                        // The placeholder owns the screen during an upgrade, the
                        // viewer's own or the agent's.
                        Command::SwitchTui | Command::Palette | Command::Versions
                            if input_state.is_replacing() || !input_state.begin_interaction() => {}
                        Command::SwitchTui => run_tui(&input_state).await,
                        Command::Palette => {
                            // While the palette is open, the agent's output goes to the
                            // screen model only, so it cannot draw over the palette's rows;
                            // the screen is repainted from the model when it closes.
                            input_state.suspended.store(true, std::sync::atomic::Ordering::SeqCst);
                            next = palette_session(
                                std::mem::take(&mut rest),
                                &mut stdin,
                                facts.snapshots.get().copied().unwrap_or_default(),
                            )
                            .await;
                            input_state.suspended.store(false, std::sync::atomic::Ordering::SeqCst);
                            repaint_agent(&input_state).await;
                        }
                        Command::Versions => {
                            // As for the palette: the agent's output goes to the
                            // screen model only while the popup is open, no key
                            // reaches the session, and closing repaints the
                            // agent's screen from the model.
                            input_state.suspended.store(true, std::sync::atomic::Ordering::SeqCst);
                            version_popup_session(
                                std::mem::take(&mut rest),
                                &mut stdin,
                                &input_state,
                                &facts,
                            )
                            .await;
                            input_state.suspended.store(false, std::sync::atomic::Ordering::SeqCst);
                            repaint_agent(&input_state).await;
                        }
                    }
                }
                if !scanner.is_pending() {
                    input_state.end_interaction();
                }
            }
        }))
    };

    // LU-M4: the viewer moves to the current build in place when it changes.
    let upgrade_task =
        upgrade.map(|upgrade| tokio::spawn(watch_for_upgrades(upgrade, state.clone())));

    // LU-M6: the placeholder and its lifting are drawn by one task, in the order
    // the runner's frames changed the state, however fast they came.
    let refresh = std::sync::Arc::new(tokio::sync::Notify::new());
    let painter = reconnect.as_ref().map(|_| {
        let state = state.clone();
        let refresh = std::sync::Arc::clone(&refresh);
        tokio::spawn(async move {
            loop {
                refresh.notified().await;
                // The palette or the AH TUI repaints when it closes.
                if !state.suspended.load(std::sync::atomic::Ordering::SeqCst) {
                    repaint_agent(&state).await;
                }
            }
        })
    });
    let events = reconnect.as_ref().map(|_| runner_events(state.clone(), refresh));

    let following = Following {
        state: state.clone(),
        keys: std::sync::Arc::new(tokio::sync::Mutex::new(KeyQueue::new(keys_rx))),
        controls: std::sync::Arc::new(tokio::sync::Mutex::new(control_rx)),
        prediction,
        events,
    };
    let mut session = tokio::spawn(async move { following.run(stream, reconnect).await });

    let exit = tokio::select! {
        // Detaching wins the race deliberately: if both happen at once, the
        // user pressed a key and deserves to be told what THEY did.
        _ = detach_rx => AttachExit::Detached,
        ended = &mut session => ended.unwrap_or(AttachExit::SessionEnded { status: None }),
    };

    session.abort();
    if let Some(task) = input_task {
        task.abort();
    }
    if let Some(task) = upgrade_task {
        task.abort();
    }
    if let Some(task) = painter {
        task.abort();
    }
    resize_task.abort();
    // The scrolling region is the terminal's again, and the cursor is shown:
    // an upgrade placeholder this viewer drew may have hidden it.
    paint(b"\x1b[r\x1b[?25h").await;
    Ok(exit)
}

/// What the runner's frames do to the viewer, in the order they arrive.
///
/// * `RunnerReplacing` (step 2): the placeholder stands and the keys are held
///   until the fence is lifted.
/// * `RunnerReplacingAborted`: the runner stays, so the placeholder is lifted
///   and the held keys go to it.
/// * The first frame of a connection made after a `RunnerReplacing`: a new
///   runner serves the session (step 6), so the same.
fn runner_events(
    state: ViewerState,
    refresh: std::sync::Arc<tokio::sync::Notify>,
) -> RunnerEventSink {
    RunnerEventSink::new(move |event| {
        let changed = match event {
            RunnerEvent::Replacing(fence) => {
                state.set_replacing(Some(fence));
                true
            }
            RunnerEvent::Live => state.replacing.send_replace(None).is_some(),
            RunnerEvent::ReplacingAborted(lifted) => {
                // An abort of a fence this viewer was not told of is not its own.
                let ours =
                    state.replacing().is_some_and(|fence| fence.generation == lifted.generation);
                if ours {
                    state.set_replacing(None);
                }
                ours
            }
        };
        if changed {
            refresh.notify_one();
        }
    })
}

/// The user's keystrokes, waiting for a connection to carry them. Keys a
/// connection could not take stay at the front.
struct KeyQueue {
    queued: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    unsent: std::collections::VecDeque<Vec<u8>>,
}

impl KeyQueue {
    fn new(queued: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>) -> Self {
        Self {
            queued,
            unsent: std::collections::VecDeque::new(),
        }
    }

    /// The next keys, in the order they were typed; `None` once the input path
    /// has ended and nothing is left. Cancel-safe.
    async fn next(&mut self) -> Option<Vec<u8>> {
        match self.unsent.pop_front() {
            Some(keys) => Some(keys),
            None => self.queued.recv().await,
        }
    }

    fn put_back(&mut self, keys: Vec<u8>) {
        self.unsent.push_front(keys);
    }
}

/// Carry the user's keys and the viewer's own frames to one connection's
/// follower, for as long as the connection lasts.
///
/// Keys wait in `keys` while the runner is being replaced (`held`): they are
/// not taken from the queue, so they are neither lost nor sent to a runner
/// that is going away nor to its successor before it is connected
/// (`specs/Live-Upgrades.md` § Stop and resume, step 2). Aborting the relay
/// when the connection ends leaves whatever it had not taken in the queue.
async fn relay_input(
    keys: std::sync::Arc<tokio::sync::Mutex<KeyQueue>>,
    controls: std::sync::Arc<
        tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<FollowerToServer>>,
    >,
    mut held: tokio::sync::watch::Receiver<Option<RunnerReplacingPayload>>,
    mut to_stdin: tokio::io::DuplexStream,
    to_control: tokio::sync::mpsc::UnboundedSender<FollowerToServer>,
) {
    let mut keys = keys.lock().await;
    let mut controls = controls.lock().await;
    let (mut keys_open, mut controls_open) = (true, true);
    loop {
        let may_send_keys = keys_open && held.borrow().is_none();
        tokio::select! {
            biased;
            // The fence changed: look at it again.
            changed = held.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            control = controls.recv(), if controls_open => match control {
                Some(frame) => {
                    if to_control.send(frame).is_err() {
                        return;
                    }
                }
                None => controls_open = false,
            },
            typed = keys.next(), if may_send_keys => match typed {
                Some(bytes) => {
                    if to_stdin.write_all(&bytes).await.is_err() {
                        keys.put_back(bytes);
                        return;
                    }
                }
                None => keys_open = false,
            },
        }
    }
}

/// What a viewer carries from one connection to the next.
struct Following {
    state: ViewerState,
    keys: std::sync::Arc<tokio::sync::Mutex<KeyQueue>>,
    controls:
        std::sync::Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<FollowerToServer>>>,
    prediction: Prediction,
    /// The runner's frames, for a viewer that follows a hand-over.
    events: Option<RunnerEventSink>,
}

/// How one connection ended.
struct Followed {
    /// The runner's exit status, when its exit frame came.
    status: Option<u32>,
    /// Whether the connection delivered a frame.
    frame_seen: bool,
}

impl Following {
    /// Follow the session over `stream` until it ends, and again over each
    /// connection `reconnect` makes after a `RunnerReplacing`.
    ///
    /// A stream that ends after the runner's exit frame is the session's end,
    /// with that status, whether or not a `RunnerReplacing` came before (a Stop
    /// cancels the hand-over, and the runner then reports the exit as any
    /// session's). A stream that ends with no exit frame is the session's end
    /// too, unless the runner announced it was replacing the agent since this
    /// viewer last connected to a runner that was serving: then it is the
    /// hand-over, and the viewer connects to the next runner
    /// (`specs/Live-Upgrades.md` § Stop and resume, steps 3 and 6).
    async fn run<S>(&self, mut stream: S, reconnect: Option<Reconnect<S>>) -> AttachExit
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        // The window of the current gap, and the backoff's pause; both start
        // again after a connection that delivered a frame, which is a runner
        // that served the session, so each replacement has a window of its own.
        let mut gap_ends: Option<tokio::time::Instant> = None;
        let mut pause = RECONNECT_BACKOFF_START;
        loop {
            let ended = self.follow(stream).await;
            if let Some(status) = ended.status {
                return AttachExit::SessionEnded {
                    status: Some(status)
                        .filter(|code| *code != ah_passthrough_protocol::UNKNOWN_EXIT_CODE),
                };
            }
            let Some(reconnect) = reconnect.as_ref().filter(|_| self.state.is_replacing()) else {
                return AttachExit::SessionEnded { status: None };
            };
            if ended.frame_seen {
                gap_ends = None;
                pause = RECONNECT_BACKOFF_START;
            }
            let deadline =
                *gap_ends.get_or_insert_with(|| tokio::time::Instant::now() + reconnect.window);
            if !ended.frame_seen {
                // A listener that accepted and closed (the old runner, not yet
                // gone): pause before the next attempt, as after a refusal.
                let Some(left) = deadline
                    .checked_duration_since(tokio::time::Instant::now())
                    .filter(|left| !left.is_zero())
                else {
                    return AttachExit::ReplacementLost {
                        waited: reconnect.window,
                    };
                };
                tokio::time::sleep(pause.min(left)).await;
                pause = (pause * 2).min(RECONNECT_BACKOFF_CAP);
            }
            match reconnect.connect_before(deadline, &mut pause).await {
                Some(next) => stream = next,
                None => {
                    return AttachExit::ReplacementLost {
                        waited: reconnect.window,
                    };
                }
            }
        }
    }

    /// Follow one connection until it ends. The runner's exit status, when its
    /// exit frame came; the recorder sends it before it closes the stream, so
    /// it is already queued when the follower has finished.
    async fn follow<S>(&self, stream: S) -> Followed
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        // The follower reads its "stdin" from here; the relay feeds it the
        // user's keys minus the commands and the detach sequence.
        let (follower_stdin, to_stdin) = tokio::io::duplex(8192);
        let (to_control, control_rx) = tokio::sync::mpsc::unbounded_channel::<FollowerToServer>();

        // Tell the session our size immediately, so it can join the
        // smallest-viewport negotiation before the first frame is drawn.
        let (window_cols, window_rows) = current_viewport();
        let (cols, rows) = attach_chrome::agent_viewport(window_rows, window_cols);
        let _ = to_control.send(FollowerToServer::Resize { cols, rows });
        let relay = tokio::spawn(relay_input(
            std::sync::Arc::clone(&self.keys),
            std::sync::Arc::clone(&self.controls),
            self.state.replacing.subscribe(),
            to_stdin,
            to_control,
        ));

        let (exit_tx, exit_rx) = crossbeam_channel::bounded::<u32>(1);
        let (unsent_tx, mut unsent_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        // Whether the connection delivered a frame: the runner's events carry
        // the first one, whatever it is.
        let frame_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let events = self.events.clone().map(|inner| {
            let seen = std::sync::Arc::clone(&frame_seen);
            RunnerEventSink::new(move |event| {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
                inner.emit(event);
            })
        });
        let _ = run_follower_with_options(
            stream,
            FollowerStdio {
                stdin: follower_stdin,
                stdout: ScreenWriter::new(
                    tokio::io::stdout(),
                    self.state.clone(),
                    current_viewport,
                ),
            },
            FollowerOptions {
                prediction_mode: self.prediction.mode,
                prediction_transport: self.prediction.transport,
                prediction_threshold: self.prediction.threshold,
                control_rx: Some(control_rx),
                exit_status_tx: Some(exit_tx),
                // The viewer paints from the recorder's screen, so a late attach shows
                // the agent's current screen, not the frames still retained.
                request_screen_backlog: true,
                runner_events: events,
                unsent_input_tx: Some(unsent_tx),
                ..FollowerOptions::default()
            },
        )
        .await;
        // The next connection's relay takes the queues over: wait for this one
        // to let go of them.
        relay.abort();
        let _ = relay.await;
        // Keys the follower took and could not send go back to the front of the
        // queue, after whatever the relay had put back itself (it was typed
        // later), for the next connection.
        let mut unsent = Vec::new();
        while let Ok(keys) = unsent_rx.try_recv() {
            unsent.extend_from_slice(&keys);
        }
        if !unsent.is_empty() {
            self.keys.lock().await.put_back(unsent);
        }
        Followed {
            status: exit_rx.try_recv().ok(),
            frame_seen: frame_seen.load(std::sync::atomic::Ordering::SeqCst),
        }
    }
}

/// Forward window-size changes to the session for as long as the attach lasts,
/// keeping the screen model and the status row at the new size.
#[cfg(unix)]
fn spawn_resize_forwarder(
    control_tx: tokio::sync::mpsc::UnboundedSender<FollowerToServer>,
    state: ViewerState,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(mut signals) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
        else {
            return;
        };
        while signals.recv().await.is_some() {
            let (window_cols, window_rows) = current_viewport();
            let (cols, rows) = attach_chrome::agent_viewport(window_rows, window_cols);
            if let Ok(mut screen) = state.screen.lock() {
                screen.resize(rows, cols);
            }
            // While the AH TUI has the terminal, the status row belongs to the
            // viewer's screen, not the TUI's: it is repainted when the TUI exits.
            if !state.output_held() {
                paint(&state.status_row(window_rows, window_cols)).await;
            }
            if control_tx.send(FollowerToServer::Resize { cols, rows }).is_err() {
                return;
            }
        }
    })
}

/// Windows has no SIGWINCH; the size is fixed for the life of the attach.
#[cfg(not(unix))]
fn spawn_resize_forwarder(
    _control_tx: tokio::sync::mpsc::UnboundedSender<FollowerToServer>,
    _state: ViewerState,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {})
}

/// Connect to a local session socket. The attach forwards the user's
/// keystrokes and paints what it receives, so a listener a sandboxed process
/// bound at the path is refused.
pub async fn connect_local(
    socket_path: &std::path::Path,
) -> Result<ah_core::task_manager_ipc::BoxedIpcStream> {
    ah_core::task_manager_ipc::connect_trusted(socket_path)
        .await
        .with_context(|| format!("connecting to session socket {}", socket_path.display()))
}

#[cfg(test)]
mod tests {

    /// `AH_ATTACH_TUI_COMMAND` is a test seam: a production build ignores it, so
    /// a user's environment cannot redirect `Ctrl+^ F4` to another program. The
    /// seam is honoured only when the `attach-tui-seam` feature is enabled, which
    /// the test suite turns on.
    #[test]
    #[serial_test::parallel(env)]
    fn tui_seam_is_honoured_only_with_the_test_feature() {
        let override_value = Some(std::ffi::OsString::from("/tmp/some-program"));
        let honoured = tui_program_override(override_value);
        if cfg!(feature = "attach-tui-seam") {
            assert_eq!(
                honoured,
                Some(std::ffi::OsString::from("/tmp/some-program"))
            );
        } else {
            assert_eq!(honoured, None, "a production build must ignore the seam");
        }
    }
    use super::*;

    /// A full reset is seen whole, split across two writes, and not in output
    /// that only has an escape before some other byte.
    #[test]
    fn full_reset_watch_sees_a_reset_split_across_writes() {
        let mut watch = FullResetWatch::default();
        assert!(!watch.saw_reset(b"plain \x1b[0m output"));
        assert!(watch.saw_reset(b"before\x1bcafter"));
        assert!(!watch.saw_reset(b"ends with an escape \x1b"));
        assert!(watch.saw_reset(b"c continues it"));
        assert!(!watch.saw_reset(b"\x1b"));
        assert!(!watch.saw_reset(b"[?25l"));
    }

    fn fixed_window() -> (u16, u16) {
        (100, 30)
    }

    /// One 20x6 screen of the cases where the vt100 fork follows tmux and
    /// upstream vt100 does not (`specs/ah-agent-record.md` § 7.2, "Where the
    /// parser follows xterm"): a cursor up after a last-column character, a
    /// character with VS16, an emoji ZWJ sequence and an IND.
    const FORK_CASES: &str = "\x1b[2;1Habcdefghijklmnopqrst\x1b[AX\
        \x1b[3;1H\u{26a0}\u{fe0f}Y\
        \x1b[4;1H\u{2764}\u{fe0f}\u{200d}\u{1f525}W\
        \x1b[5;1Hp\x1bDq";

    /// The cells tmux 3.6a lays [`FORK_CASES`] out in, as (row, column,
    /// contents, two columns wide), measured in a detached 20x6 session
    /// written with `stty -opost`; its cursor ends at row 5, column 2.
    fn tmux_layout_of_fork_cases() -> Vec<(u16, u16, String, bool)> {
        let mut cells = vec![(0, 19, "X".to_string(), false)];
        cells.extend(('a'..='t').zip(0..).map(|(c, col)| (1, col, c.to_string(), false)));
        cells.extend([
            (2, 0, "\u{26a0}\u{fe0f}".to_string(), true),
            (2, 2, "Y".to_string(), false),
            (3, 0, "\u{2764}\u{fe0f}\u{200d}\u{1f525}".to_string(), true),
            (3, 2, "W".to_string(), false),
            (4, 0, "p".to_string(), false),
            (5, 1, "q".to_string(), false),
        ]);
        cells
    }

    /// A log file unique to one test run, under the system's temporary
    /// directory; its path and size are printed when the test fails.
    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-cli-session-attach-terminal-test-logs");
            std::fs::create_dir_all(&dir).expect("create the test log directory");
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after the epoch")
                .as_nanos();
            let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
            let file = std::fs::File::create(&path).expect("create the test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;
            writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// A 20-column window of seven rows: the agent's six and the status row.
    fn small_window() -> (u16, u16) {
        (20, 7)
    }

    /// The viewer repaints the agent's screen from its model (after the
    /// palette or the AH TUI) with the cells tmux shows for the same output:
    /// the model is the fork's parser, with no filter of its own. The window
    /// is stood in for by a 20x7 vt100 screen fed the repaint; it positions
    /// every row and the cursor absolutely, and fed to tmux it gives the
    /// same layout. Fails with the fork at 2a2fc6a: X wraps onto row 1, the
    /// VS16 character and the heart are narrow cells, and `q` is printed on
    /// `p`'s row.
    #[tokio::test]
    async fn the_viewer_repaints_the_agents_screen_as_tmux_lays_it_out() {
        let mut log = TestLog::new("the-viewer-repaints-the-agents-screen-as-tmux-lays-it-out");
        let state = ViewerState::new(6, 20);
        let mut writer = ScreenWriter::new(Vec::<u8>::new(), state.clone(), small_window);
        writer.write_all(FORK_CASES.as_bytes()).await.expect("write");
        writer.flush().await.expect("flush");
        let (cols, rows) = small_window();
        let repaint = attach_chrome::repaint(&state.snapshot(), rows, cols, None);
        log.record(format!("repaint: {:?}", String::from_utf8_lossy(&repaint)));
        let mut window = vt100::Parser::new(rows, cols, 0);
        window.process(&repaint);
        let screen = window.screen();
        let mut cells = Vec::new();
        for row in 0..6 {
            for col in 0..cols {
                if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                    cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
                }
            }
        }
        assert_eq!(
            cells,
            tmux_layout_of_fork_cases(),
            "the agent's rows after the repaint, as (row, column, contents, wide)"
        );
        assert_eq!(screen.cursor_position(), (5, 2), "the window's cursor");
    }

    /// Output that resets the terminal wipes the viewer's status row and
    /// scroll region; the next flush draws them again, after the output, and
    /// the chrome never reaches the screen model (a late viewer's snapshot
    /// starts with such a reset).
    #[tokio::test]
    async fn screen_writer_redraws_the_chrome_after_a_reset() {
        let state = ViewerState::new(29, 100);
        let mut writer = ScreenWriter::new(Vec::<u8>::new(), state.clone(), fixed_window);
        writer.write_all(b"\x1bcSNAPSHOT").await.expect("write");
        writer.flush().await.expect("flush");
        let chrome = attach_chrome::status_row(30, 100, None);
        let mut expected = b"\x1bcSNAPSHOT".to_vec();
        expected.extend_from_slice(&chrome);
        assert_eq!(
            writer.inner, expected,
            "the chrome follows the reset's output"
        );
        let model = state.snapshot();
        assert!(
            !String::from_utf8_lossy(&model).contains(attach_chrome::STATUS_CAPTION),
            "the chrome must stay out of the agent's screen model"
        );

        // Output without a reset leaves the chrome alone.
        writer.inner.clear();
        writer.write_all(b"more output").await.expect("write");
        writer.flush().await.expect("flush");
        assert_eq!(writer.inner, b"more output".to_vec());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ordinary_input_passes_through_untouched() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"ls -la\r");
        assert_eq!(outcome.forward, b"ls -la\r");
        assert!(!outcome.detach);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_then_d_detaches_without_forwarding_either_byte() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, DETACH_KEY]);
        assert!(outcome.detach);
        // Neither byte may reach the session: a detach that also typed `d`
        // into the agent would be a destructive surprise.
        assert!(outcome.forward.is_empty(), "{outcome:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_spans_chunks() {
        // Terminals deliver bytes when they feel like it; a two-key sequence
        // split across two reads is the common case, not the exotic one.
        let mut scanner = DetachScanner::default();
        let first = scanner.scan(&[DETACH_PREFIX]);
        assert!(!first.detach && first.forward.is_empty());
        let second = scanner.scan(&[DETACH_KEY]);
        assert!(second.detach, "{second:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_twice_sends_one_literal_prefix() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, DETACH_PREFIX]);
        assert!(!outcome.detach);
        assert_eq!(outcome.forward, vec![DETACH_PREFIX]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_followed_by_anything_else_forwards_both() {
        // Otherwise Ctrl-b would be unusable inside the session — an editor
        // that binds it would see the key vanish.
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, b'x']);
        assert!(!outcome.detach);
        assert_eq!(outcome.forward, vec![DETACH_PREFIX, b'x']);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bytes_after_the_detach_key_are_discarded() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[b'a', DETACH_PREFIX, DETACH_KEY, b'z']);
        assert!(outcome.detach);
        // `a` was typed before the detach and belongs to the session; `z` was
        // typed after and belongs to whatever the user does next.
        assert_eq!(outcome.forward, vec![b'a']);
    }
    /// `Ctrl+^ F10` asks for the close command, and the keys before it are
    /// forwarded; the keys after it are handed back, not sent to the session.
    #[test]
    fn close_command_forwards_before_and_returns_the_rest() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"abc\x1e\x1b[21~xyz");
        assert_eq!(outcome.command, Some(Command::Close));
        assert!(!outcome.detach);
        assert_eq!(outcome.forward, b"abc".to_vec());
        assert_eq!(outcome.rest, b"xyz".to_vec());
    }

    /// The close command may arrive split across reads.
    #[test]
    fn close_command_split_across_reads_still_closes() {
        let mut scanner = DetachScanner::default();
        assert_eq!(scanner.scan(b"\x1e\x1b[2").command, None);
        assert_eq!(scanner.scan(b"1~").command, Some(Command::Close));
    }

    /// `Ctrl+^ h` and `Ctrl+^ ?` open the palette, and `Ctrl+^ t` and
    /// `Ctrl+^ F4` switch to the AH TUI.
    #[test]
    fn palette_and_tui_commands() {
        let mut scanner = DetachScanner::default();
        assert_eq!(scanner.scan(b"\x1e?").command, Some(Command::Palette));
        assert_eq!(scanner.scan(b"\x1eh").command, Some(Command::Palette));
        assert_eq!(scanner.scan(b"\x1et").command, Some(Command::SwitchTui));
        assert_eq!(
            scanner.scan(b"\x1e\x1bOS").command,
            Some(Command::SwitchTui)
        );
        assert_eq!(
            scanner.scan(b"\x1e\x1b[14~").command,
            Some(Command::SwitchTui)
        );
    }

    /// Two leaders send one literal leader through, as with Ctrl-b.
    #[test]
    fn leader_pressed_twice_sends_a_literal_leader() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"\x1e\x1e");
        assert_eq!(outcome.command, None);
        assert_eq!(outcome.forward, vec![0x1e]);
    }

    /// A leader followed by ordinary keys is not a command: every byte goes to
    /// the session, the leader included.
    #[test]
    fn leader_then_other_keys_forwards_them_all() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"\x1e x");
        assert_eq!(outcome.command, None);
        assert_eq!(outcome.forward, vec![0x1e, b' ', b'x']);
        let partial = scanner.scan(b"\x1e\x1b[2x");
        assert_eq!(partial.command, None);
        assert_eq!(partial.forward, vec![0x1e, 0x1b, b'[', b'2', b'x']);
    }

    /// The window is the spec's 30 s + 120 s, and the test seam shortens it only
    /// in a build that has the feature, so a user's environment cannot.
    #[test]
    fn the_reconnect_window_is_the_specs_and_the_seam_is_test_only() {
        assert_eq!(RECONNECT_WINDOW, Duration::from_secs(150));
        assert_eq!(reconnect_window(None), RECONNECT_WINDOW);
        let seam = Some(std::ffi::OsString::from("1500"));
        if cfg!(feature = "attach-tui-seam") {
            assert_eq!(reconnect_window(seam), Duration::from_millis(1500));
            assert_eq!(
                reconnect_window(Some("not a number".into())),
                RECONNECT_WINDOW
            );
        } else {
            assert_eq!(reconnect_window(seam), RECONNECT_WINDOW);
        }
    }

    fn reconnect_that_fails(
        times: usize,
    ) -> (
        Reconnect<tokio::io::DuplexStream>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&attempts);
        let reconnect = Reconnect::new("title", Duration::from_secs(5), move || {
            let attempt = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                if attempt < times {
                    anyhow::bail!("nothing listens yet");
                }
                Ok(tokio::io::duplex(64).0)
            })
        });
        (reconnect, attempts)
    }

    /// A socket that is not bound yet is tried again, with a pause between the
    /// attempts, until a runner answers.
    #[tokio::test(start_paused = true)]
    async fn reconnecting_retries_until_a_runner_answers() {
        let (reconnect, attempts) = reconnect_that_fails(4);
        let mut pause = RECONNECT_BACKOFF_START;
        let deadline = tokio::time::Instant::now() + reconnect.window;
        let started = tokio::time::Instant::now();
        assert!(reconnect.connect_before(deadline, &mut pause).await.is_some());
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 5);
        // 100 + 200 + 400 + 800 ms of backoff before the fifth attempt.
        assert_eq!(started.elapsed(), Duration::from_millis(1500));
    }

    /// Past its deadline the reconnection gives up, after the attempts the
    /// backoff allowed, and never waits beyond the deadline.
    #[tokio::test(start_paused = true)]
    async fn reconnecting_gives_up_at_the_deadline() {
        let (reconnect, attempts) = reconnect_that_fails(usize::MAX);
        let mut pause = RECONNECT_BACKOFF_START;
        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_secs(10);
        assert!(reconnect.connect_before(deadline, &mut pause).await.is_none());
        assert_eq!(started.elapsed(), Duration::from_secs(10));
        assert!(attempts.load(std::sync::atomic::Ordering::SeqCst) >= 5);
        // A deadline that has passed still gets one attempt.
        let (reconnect, attempts) = reconnect_that_fails(0);
        let mut pause = RECONNECT_BACKOFF_START;
        assert!(
            reconnect
                .connect_before(tokio::time::Instant::now(), &mut pause)
                .await
                .is_some()
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// The runner's frames move the placeholder state: the fence raises it, the
    /// abort of that fence lowers it, the abort of another generation's does
    /// not, and the first frame of a connection made after the fence lowers it
    /// too. Only a change asks for a repaint.
    #[tokio::test]
    async fn runner_events_raise_and_lower_the_placeholder() {
        let state = ViewerState::new(6, 20);
        let refresh = std::sync::Arc::new(tokio::sync::Notify::new());
        let sink = runner_events(state.clone(), std::sync::Arc::clone(&refresh));
        let fire = |event| sink.emit(event);
        let repainted = |refresh: &std::sync::Arc<tokio::sync::Notify>| {
            let refresh = std::sync::Arc::clone(refresh);
            async move {
                tokio::time::timeout(Duration::from_millis(100), refresh.notified())
                    .await
                    .is_ok()
            }
        };

        // The first frame of an ordinary connection changes nothing.
        fire(RunnerEvent::Live);
        assert!(!state.is_replacing());
        assert!(!repainted(&refresh).await);

        fire(RunnerEvent::Replacing(RunnerReplacingPayload::upgrade(
            3, "1", "2",
        )));
        assert_eq!(state.replacing().map(|fence| fence.generation), Some(3));
        assert!(
            state.output_held(),
            "the agent's output stays off the terminal"
        );
        assert!(repainted(&refresh).await);

        let other = ah_core::task_manager_wire::RunnerReplacingAbortedPayload::new(2, "x");
        fire(RunnerEvent::ReplacingAborted(other));
        assert!(
            state.is_replacing(),
            "another generation's abort is not this fence's"
        );
        assert!(!repainted(&refresh).await);

        let ours = ah_core::task_manager_wire::RunnerReplacingAbortedPayload::new(3, "x");
        fire(RunnerEvent::ReplacingAborted(ours));
        assert!(!state.is_replacing());
        assert!(repainted(&refresh).await);

        fire(RunnerEvent::Replacing(RunnerReplacingPayload::upgrade(
            3, "1", "2",
        )));
        assert!(repainted(&refresh).await);
        fire(RunnerEvent::Live);
        assert!(
            !state.is_replacing(),
            "a new runner's first frame lifts the fence"
        );
        assert!(repainted(&refresh).await);
    }

    /// The relay holds the keys while the fence stands, in the order typed, and
    /// carries them, once, when it is lifted; the viewer's own frames are not
    /// held; keys a dead connection refused go back to the front.
    #[tokio::test]
    async fn the_relay_holds_keys_under_the_placeholder() {
        use tokio::io::AsyncReadExt;
        let state = ViewerState::new(6, 20);
        let (keys_tx, keys_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel::<FollowerToServer>();
        let keys = std::sync::Arc::new(tokio::sync::Mutex::new(KeyQueue::new(keys_rx)));
        let controls = std::sync::Arc::new(tokio::sync::Mutex::new(control_rx));

        state.set_replacing(Some(RunnerReplacingPayload::upgrade(1, "1", "2")));
        keys_tx.send(b"one ".to_vec()).unwrap();
        keys_tx.send(b"two".to_vec()).unwrap();

        let (mut stdin, to_stdin) = tokio::io::duplex(64);
        let (to_control, mut conn_control) = tokio::sync::mpsc::unbounded_channel();
        let relay = tokio::spawn(relay_input(
            std::sync::Arc::clone(&keys),
            std::sync::Arc::clone(&controls),
            state.replacing.subscribe(),
            to_stdin,
            to_control,
        ));

        // A resize is the viewer's own and goes on at once; the keys wait.
        control_tx.send(FollowerToServer::Resize { cols: 10, rows: 5 }).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), conn_control.recv()).await.unwrap(),
            Some(FollowerToServer::Resize { cols: 10, rows: 5 })
        );
        let mut buf = [0u8; 16];
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stdin.read(&mut buf))
                .await
                .is_err(),
            "no key reaches the connection while the placeholder stands"
        );

        // The connection ends under the placeholder: nothing was taken from the queue.
        relay.abort();
        let _ = relay.await;
        let (mut stdin, to_stdin) = tokio::io::duplex(64);
        let (to_control, _conn_control) = tokio::sync::mpsc::unbounded_channel();
        let relay = tokio::spawn(relay_input(
            std::sync::Arc::clone(&keys),
            std::sync::Arc::clone(&controls),
            state.replacing.subscribe(),
            to_stdin,
            to_control,
        ));
        keys_tx.send(b"\r".to_vec()).unwrap();
        state.set_replacing(None);
        let mut got = Vec::new();
        while got.len() < 8 {
            let n = tokio::time::timeout(Duration::from_secs(5), stdin.read(&mut buf))
                .await
                .expect("the held keys arrive once the fence is lifted")
                .unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, b"one two\r", "in the order typed, once");
        relay.abort();
        let _ = relay.await;

        // A connection that is gone refuses keys: they stay at the front.
        let (stdin, to_stdin) = tokio::io::duplex(64);
        drop(stdin);
        let (to_control, _conn_control) = tokio::sync::mpsc::unbounded_channel();
        keys_tx.send(b"refused".to_vec()).unwrap();
        keys_tx.send(b"later".to_vec()).unwrap();
        let relay = tokio::spawn(relay_input(
            std::sync::Arc::clone(&keys),
            std::sync::Arc::clone(&controls),
            state.replacing.subscribe(),
            to_stdin,
            to_control,
        ));
        tokio::time::timeout(Duration::from_secs(5), relay).await.unwrap().unwrap();
        let mut queue = keys.lock().await;
        assert_eq!(queue.next().await, Some(b"refused".to_vec()));
        assert_eq!(queue.next().await, Some(b"later".to_vec()));
    }

    /// A bare F4 is the agent's: it is not a leader command.
    #[test]
    fn bare_f4_is_forwarded_to_the_agent() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"\x1bOS");
        assert_eq!(outcome.command, None);
        assert_eq!(outcome.forward, b"\x1bOS".to_vec());
    }

    /// § The version popup in the attach viewer: the leader then `v` or `V`
    /// names the version popup, in one read and split across reads, and the
    /// keys after it in the same read are the popup's. A bare `v` is the
    /// session's and names nothing.
    #[test]
    fn leader_v_names_the_version_popup() {
        for follower in [b'v', b'V'] {
            let mut scanner = DetachScanner::default();
            let outcome = scanner.scan(&[b'a', 0x1e, follower, 0x1b, b'[', b'B']);
            assert_eq!(outcome.command, Some(Command::Versions));
            assert_eq!(outcome.forward, b"a".to_vec());
            assert_eq!(outcome.rest, b"\x1b[B".to_vec());

            let mut split = DetachScanner::default();
            let first = split.scan(&[0x1e]);
            assert_eq!(first.command, None);
            assert!(first.forward.is_empty());
            assert!(split.is_pending());
            let second = split.scan(&[follower]);
            assert_eq!(second.command, Some(Command::Versions));
            assert!(second.forward.is_empty());
        }
        let mut scanner = DetachScanner::default();
        let bare = scanner.scan(b"v");
        assert_eq!(bare.command, None);
        assert_eq!(bare.forward, b"v".to_vec());
    }

    /// § The version popup in the attach viewer, "While it is open": a lone
    /// `ESC` closes the popup; the scroll keys in their CSI and SS3 forms
    /// scroll it; an escape sequence never closes it; every other byte, the
    /// leader included, does nothing; a left press reported by the mouse is
    /// a click (SGR and X10 encodings), any other report is not.
    #[test]
    fn the_popup_reads_its_keys_from_the_raw_input() {
        use crossterm::event::KeyCode;
        assert_eq!(popup_inputs(b"\x1b"), vec![PopupInput::Close]);
        for (bytes, key) in [
            (&b"\x1b[B"[..], KeyCode::Down),
            (b"\x1bOB", KeyCode::Down),
            (b"\x1b[A", KeyCode::Up),
            (b"\x1bOA", KeyCode::Up),
            (b"\x1b[6~", KeyCode::PageDown),
            (b"\x1b[5~", KeyCode::PageUp),
            (b"\x1b[H", KeyCode::Home),
            (b"\x1bOH", KeyCode::Home),
            (b"\x1b[1~", KeyCode::Home),
            (b"\x1b[F", KeyCode::End),
            (b"\x1bOF", KeyCode::End),
            (b"\x1b[4~", KeyCode::End),
        ] {
            assert_eq!(
                popup_inputs(bytes),
                vec![PopupInput::Key(key)],
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
        assert_eq!(
            popup_inputs(b"\x1b[B\x1b[B\x1bOA"),
            vec![
                PopupInput::Key(KeyCode::Down),
                PopupInput::Key(KeyCode::Down),
                PopupInput::Key(KeyCode::Up)
            ]
        );
        for nothing in [
            &b"\x1e"[..],
            b"v",
            b"q\r",
            b"\x1b[21~",
            b"\x1bOS",
            b"\x1b\x1b",
        ] {
            assert!(
                !popup_inputs(nothing).contains(&PopupInput::Close),
                "{}",
                String::from_utf8_lossy(nothing)
            );
        }
        assert!(popup_inputs(b"\x1e").is_empty());
        assert_eq!(
            popup_inputs(b"\x1b[<0;5;3M"),
            vec![PopupInput::LeftPress { column: 4, row: 2 }]
        );
        for not_a_press in [
            &b"\x1b[<0;5;3m"[..], // a release
            b"\x1b[<2;5;3M",      // the right button
            b"\x1b[<64;5;3M",     // the wheel
            b"\x1b[<32;5;3M",     // a drag
        ] {
            assert!(
                popup_inputs(not_a_press).is_empty(),
                "{}",
                String::from_utf8_lossy(not_a_press)
            );
        }
        assert_eq!(
            popup_inputs(&[0x1b, b'[', b'M', 32, 33 + 4, 33 + 2]),
            vec![PopupInput::LeftPress { column: 4, row: 2 }]
        );
        assert!(popup_inputs(&[0x1b, b'[', b'M', 32 + 64, 37, 35]).is_empty());
    }
}
