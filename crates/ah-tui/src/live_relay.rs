// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's relay health: its terminal output, decoupled from the
//! event loop, and the footer indications for a degraded relay
//! (`specs/ah-agent-record.md` § "Relay guarantees").
//!
//! The live viewer draws into a [`TerminalOutput`] instead of writing to
//! stdout: each frame is committed, whole, to a [`QueuedWriter`] whose own
//! thread writes it to the terminal. The loop therefore never blocks on a
//! terminal that stops draining; it keeps reading the agent's output,
//! recording it and forwarding keys. While a frame is still being written
//! [`LiveRelay::begin_draw`] skips new frames, so they coalesce into one
//! drawn once the terminal has drained ([`LiveRelay::drained`]); ratatui
//! diffs against the last frame it handed over, so the skipped ones cost
//! nothing and the screen catches up with the next.
//!
//! [`relay_notice`] turns the two queues (keys held for the agent, frames
//! held for the terminal) into the footer text, and a watchdog thread paints
//! "relay stalled Ns" over the footer itself when the loop misses its
//! heartbeat, since a stalled loop cannot draw. The watchdog also logs the
//! stall once when it starts (`live_relay_stalled`) and once when the loop
//! recovers (`live_relay_resumed`), per specs/Fleet-Observability.md § 3.4.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ah_recorder::queued_writer::{
    QueuedWriter, QueuedWriterSnapshot, QueuedWriterStatus, WritableWait,
};
use tracing::{debug, warn};

/// How long held bytes may wait without progress before the footer says so.
pub const RELAY_STALL_NOTICE_AFTER: Duration = Duration::from_secs(1);
/// How long the loop may go without a heartbeat before the watchdog paints
/// "relay stalled". The loop beats at least every [`RELAY_BEAT_IDLE`].
pub const RELAY_HEARTBEAT_STALL: Duration = Duration::from_secs(2);
/// How often the loop re-evaluates the footer notice (and beats) while the
/// terminal holds output it has not taken: a stall notice appears after
/// [`RELAY_STALL_NOTICE_AFTER`], so it is looked for at this pace.
pub const RELAY_TICK: Duration = Duration::from_millis(250);
/// How often the loop beats while the terminal holds nothing: no notice can
/// change, so this only has to stay well inside [`RELAY_HEARTBEAT_STALL`]
/// (RA-M4, AD-AREQ9 R6; it was [`RELAY_TICK`], 4 Hz, with the watchdog
/// thread at 4 Hz as well).
pub const RELAY_BEAT_IDLE: Duration = Duration::from_secs(1);
/// The most terminal output held at once. Frames are skipped while one is
/// held, so this is only reached by a terminal that drains nothing for a
/// long time while notices change; a refused frame is redrawn in full later.
const TERMINAL_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

/// The live viewer's terminal: a `Write` that buffers a frame and commits it
/// to the terminal's queue, whole, on `flush` (ratatui flushes once per
/// `draw`), or on any other flush: the runtime UI switch's mode changes
/// (`crate::switchable::WriterModeSwitch`) are written here too, so they land
/// between frames, in order, and never wait for the terminal.
pub struct TerminalOutput {
    frame: Vec<u8>,
    queue: Arc<Mutex<QueuedWriter>>,
    /// While held ([`FrameHold`]), flushes do not commit.
    hold: FrameHold,
}

/// Holds a [`TerminalOutput`]'s flushes so a frame and what goes with it are
/// committed in one piece. ratatui flushes more than once per `draw` (after
/// the cells, and again for each cursor command), and the viewer completes
/// the frame's cursor after it (`specs/ah-agent-record.md` §6.0.6
/// CUR-AREQ5); committed separately, the terminal could show a frame with
/// its cursor still where the drawing left it. The live viewer's loop keeps
/// a handle ([`LiveRelay::frame_hold`]) because the output itself is owned
/// by the ratatui backend.
#[derive(Clone, Default)]
pub struct FrameHold(Arc<AtomicBool>);

impl FrameHold {
    /// Hold every flush until [`Self::release`].
    pub fn hold(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Stop holding; the output's next flush commits everything held.
    pub fn release(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    fn is_held(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Write for TerminalOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.frame.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.hold.is_held() || self.frame.is_empty() {
            return Ok(());
        }
        let frame = std::mem::take(&mut self.frame);
        let mut queue = self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.write_all(&frame)
    }
}

/// [`Heartbeat::last_ms`] before the loop's first beat: the watchdog waits for it.
const NOT_STARTED: u64 = u64::MAX;

/// The terminal queue's destination: an unbuffered duplicate of the process's
/// stdout, written while holding `std::io::Stdout`'s lock so the process's
/// other stdout writers (the Ctrl-C handler's terminal cleanup) never land
/// inside a frame. `QueuedWriter` needs an unbuffered destination;
/// `Stdout` itself line-buffers.
struct LockedStdout(std::fs::File);

impl Write for LockedStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _stdout = io::stdout().lock();
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The fallback destination when stdout cannot be duplicated: each write
/// goes out whole and flushed through `Stdout`.
struct FlushedStdout;

impl Write for FlushedStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(buf)?;
        stdout.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [`LockedStdout`], and how to wait for it when the descriptor is
/// non-blocking; [`FlushedStdout`] when stdout cannot be duplicated.
fn stdout_destination() -> (Box<dyn Write + Send>, WritableWait) {
    #[cfg(unix)]
    let duplicate = {
        use std::os::fd::AsFd;
        io::stdout().as_fd().try_clone_to_owned()
    };
    #[cfg(windows)]
    let duplicate = {
        use std::os::windows::io::AsHandle;
        io::stdout().as_handle().try_clone_to_owned()
    };
    match duplicate {
        Ok(owned) => {
            #[cfg(unix)]
            let wait = match owned.try_clone() {
                Ok(poll) => WritableWait::Poll(poll),
                Err(_) => WritableWait::Retry,
            };
            #[cfg(windows)]
            let wait = WritableWait::Retry;
            (Box::new(LockedStdout(std::fs::File::from(owned))), wait)
        }
        Err(error) => {
            warn!(%error, "could not duplicate stdout; the live view writes through Stdout");
            (Box::new(FlushedStdout), WritableWait::Retry)
        }
    }
}

/// The time the loop last beat, shared with the watchdog.
struct Heartbeat {
    start: Instant,
    last_ms: AtomicU64,
    /// The watchdog painted over the footer: the next frame must be full.
    painted: AtomicBool,
    stop: AtomicBool,
    idle: IdleGate,
}

/// RA-M4b: whether the loop sits in its `select!` waiting for an event. A
/// loop waiting for an event is not stalled however long it waits, so the
/// watchdog neither looks nor needs a beat while it is parked; it sleeps on
/// the gate until the loop starts running again.
#[derive(Default)]
struct IdleGate {
    parked: AtomicBool,
    /// The watchdog sleeps on `wake`: an unpark must notify it.
    deep: AtomicBool,
    lock: Mutex<()>,
    wake: std::sync::Condvar,
}

impl Heartbeat {
    /// The loop is about to wait for an event.
    fn park(&self) {
        self.idle.parked.store(true, Ordering::SeqCst);
    }

    /// The loop runs again (an event arrived): it beats from now.
    fn unpark(&self) {
        let now = self.start.elapsed().as_millis() as u64;
        self.last_ms.store(now, Ordering::Relaxed);
        self.idle.parked.store(false, Ordering::SeqCst);
        if self.idle.deep.load(Ordering::SeqCst) {
            self.wake_watchdog();
        }
    }

    fn is_parked(&self) -> bool {
        self.idle.parked.load(Ordering::SeqCst)
    }

    /// Wake the watchdog from [`Self::wait_while_parked`] (the lock orders
    /// the notify after the watchdog's check, so none is lost).
    fn wake_watchdog(&self) {
        let _guard = self.idle.lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.idle.wake.notify_all();
    }

    /// The watchdog's wait while the loop is parked: returns when it runs
    /// again or the relay stops.
    fn wait_while_parked(&self) {
        let mut guard = self.idle.lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.idle.deep.store(true, Ordering::SeqCst);
        while self.is_parked() && !self.stop.load(Ordering::SeqCst) {
            guard = self.idle.wake.wait(guard).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        self.idle.deep.store(false, Ordering::SeqCst);
    }

    /// How long the watchdog sleeps before it next needs to look: to the
    /// moment the loop would count as stalled while it beats, and one
    /// [`RELAY_TICK`] while a stall lasts, so a stall is repainted each
    /// second and its end is seen promptly.
    fn next_look_in(&self) -> Duration {
        match RELAY_HEARTBEAT_STALL.checked_sub(self.since_last()) {
            Some(left) if !left.is_zero() => left.max(Duration::from_millis(50)),
            _ => RELAY_TICK,
        }
    }

    fn since_last(&self) -> Duration {
        let last = self.last_ms.load(Ordering::Relaxed);
        if last == NOT_STARTED {
            return Duration::ZERO;
        }
        let now = self.start.elapsed().as_millis() as u64;
        Duration::from_millis(now.saturating_sub(last))
    }
}

/// See [`LiveRelay::unparker`].
#[derive(Clone)]
pub struct RelayUnpark(Arc<Heartbeat>);

impl RelayUnpark {
    /// An event woke the loop: it is running, and beats from now.
    pub fn unpark(&self) {
        self.0.unpark();
    }
}

/// The live viewer's relay bookkeeping. See the module documentation.
pub struct LiveRelay {
    output: QueuedWriterStatus,
    input: Option<QueuedWriterStatus>,
    heartbeat: Arc<Heartbeat>,
    notice: Option<String>,
    drawn_notice: Option<String>,
    deferred: bool,
    full_redraw: bool,
    frame_hold: FrameHold,
}

impl LiveRelay {
    /// Queue terminal output to stdout and watch `input` (the agent PTY's
    /// input queue, when the recorder has one). Returns the relay and the
    /// writer the live viewer's ratatui backend draws into. Starts the
    /// heartbeat watchdog, which names `session_id` in what it logs.
    pub fn start(
        input: Option<QueuedWriterStatus>,
        session_id: Option<String>,
    ) -> (Self, TerminalOutput) {
        let (destination, wait) = stdout_destination();
        let queue =
            QueuedWriter::spawn("ah-terminal-out", destination, wait, TERMINAL_OUTPUT_LIMIT);
        let output = queue.status();
        let queue = Arc::new(Mutex::new(queue));
        let heartbeat = Arc::new(Heartbeat {
            start: Instant::now(),
            last_ms: AtomicU64::new(NOT_STARTED),
            painted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            idle: IdleGate::default(),
        });
        spawn_watchdog(
            Arc::clone(&heartbeat),
            Arc::clone(&queue),
            StallLog::new(session_id, input.clone()),
        );
        let frame_hold = FrameHold::default();
        let relay = Self {
            output,
            input,
            heartbeat,
            notice: None,
            drawn_notice: None,
            deferred: false,
            full_redraw: false,
            frame_hold: frame_hold.clone(),
        };
        let writer = TerminalOutput {
            frame: Vec::new(),
            queue,
            hold: frame_hold,
        };
        (relay, writer)
    }

    /// The handle that holds the live viewer's output while a frame is
    /// drawn ([`FrameHold`]).
    pub fn frame_hold(&self) -> FrameHold {
        self.frame_hold.clone()
    }

    /// The loop is alive. Returns whether the watchdog painted over the
    /// footer meanwhile, so the next frame must be drawn in full.
    pub fn beat(&mut self) -> bool {
        self.heartbeat.unpark();
        if self.heartbeat.painted.swap(false, Ordering::Relaxed) {
            self.full_redraw = true;
        }
        self.full_redraw
    }

    /// The loop is about to wait for an event: until the next
    /// [`RelayUnpark::unpark`] or [`Self::beat`] the watchdog does not count
    /// its silence as a stall (RA-M4b).
    pub fn park(&self) {
        self.heartbeat.park();
    }

    /// The handle the loop's branches call first, so a branch that runs
    /// long is a stall the watchdog sees.
    pub fn unparker(&self) -> RelayUnpark {
        RelayUnpark(Arc::clone(&self.heartbeat))
    }

    /// Whether [`Self::refresh_notice`] has anything to watch for without an
    /// event waking the loop: a notice shown, or input the agent has not
    /// taken (its stall notice appears a second after it was held).
    pub fn needs_notice_ticks(&self) -> bool {
        self.notice.is_some()
            || self.input.as_ref().is_some_and(|input| {
                let snapshot = input.snapshot();
                snapshot.held_bytes > 0 || snapshot.refused_bytes > 0
            })
    }

    /// Re-evaluate the footer notice. Returns the new notice when it changed.
    pub fn refresh_notice(&mut self) -> Option<Option<String>> {
        let notice = relay_notice(
            self.input.as_ref().map(QueuedWriterStatus::snapshot),
            Some(self.output.snapshot()),
        );
        if notice == self.notice {
            return None;
        }
        debug!(?notice, "live relay footer notice changed");
        self.notice = notice.clone();
        Some(notice)
    }

    /// Whether to draw a frame now: when the terminal has taken the previous
    /// one, or when the footer notice changed since the last drawn frame (it
    /// is queued behind the frame still being written, so the terminal shows
    /// it as soon as it drains anything). Otherwise the frame is deferred
    /// until [`drained`](Self::drained).
    pub fn begin_draw(&mut self) -> bool {
        let draw = self.output.is_idle() || self.notice != self.drawn_notice;
        self.deferred = !draw;
        if draw {
            self.drawn_notice = self.notice.clone();
        }
        draw
    }

    /// Whether the next frame must repaint the whole screen (call
    /// `Terminal::clear` first): the watchdog painted over it, or a frame was
    /// refused. Clears the request.
    pub fn take_full_redraw(&mut self) -> bool {
        std::mem::take(&mut self.full_redraw)
    }

    /// A frame could not be queued (the queue was full): ratatui believes it
    /// was drawn, so the next frame repaints everything.
    pub fn frame_refused(&mut self) {
        self.full_redraw = true;
    }

    /// Whether a frame was skipped and waits for the terminal to drain.
    pub fn redraw_deferred(&self) -> bool {
        self.deferred
    }

    /// Whether the terminal has not yet taken everything queued.
    pub fn terminal_busy(&self) -> bool {
        !self.output.is_idle()
    }

    /// Notified when the terminal has taken everything queued.
    pub fn drained(&self) -> Arc<tokio::sync::Notify> {
        self.output.drained()
    }

    /// End of the live view: stop the watchdog and give the terminal up to
    /// `timeout` to take what is queued, so the caller's own direct writes
    /// (terminal cleanup) land after it. What the terminal has not taken by
    /// then is dropped: delivered after the cleanup, it would paint a frame
    /// over the restored terminal.
    pub fn finish(&self, timeout: Duration) {
        self.heartbeat.stop.store(true, Ordering::SeqCst);
        self.heartbeat.wake_watchdog();
        if !self.output.wait_idle(timeout) {
            warn!(
                held = self.output.snapshot().held_bytes,
                "the terminal did not drain the live view's last frames; dropping them"
            );
            self.output.abandon("the live view closed before the terminal drained it");
        }
    }
}

impl Drop for LiveRelay {
    fn drop(&mut self) {
        self.heartbeat.stop.store(true, Ordering::SeqCst);
        self.heartbeat.wake_watchdog();
    }
}

/// What the watchdog logs about the loop's heartbeat
/// (specs/Fleet-Observability.md § 3.4): `live_relay_stalled` at WARN once
/// when a stall begins, DEBUG for each further second it lasts, and
/// `live_relay_resumed` at INFO once when the loop beats again. A stall that
/// lasts an hour is two lines at INFO and above, not 3600.
struct StallLog {
    /// `not reported` when the recorder was started without one.
    session_id: String,
    /// The agent PTY's input queue, whose held and refused bytes say whether
    /// keys are waiting on the stalled loop.
    input: Option<QueuedWriterStatus>,
    /// The longest time without a heartbeat seen during the current stall;
    /// `None` while the loop beats.
    stalled_ms: Option<u64>,
}

impl StallLog {
    fn new(session_id: Option<String>, input: Option<QueuedWriterStatus>) -> Self {
        Self {
            session_id: session_id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| NOT_REPORTED.to_string()),
            input,
            stalled_ms: None,
        }
    }

    /// The input queue's held and refused bytes, or `not reported` for each
    /// when the recorder has no input queue.
    fn input_fields(&self) -> (String, String) {
        match self.input.as_ref().map(QueuedWriterStatus::snapshot) {
            Some(input) => (
                input.held_bytes.to_string(),
                input.refused_bytes.to_string(),
            ),
            None => (NOT_REPORTED.to_string(), NOT_REPORTED.to_string()),
        }
    }

    /// The watchdog found the loop `since` without a heartbeat, at least
    /// [`RELAY_HEARTBEAT_STALL`]. `new_second` is whether the stall reached a
    /// new whole second (the watchdog paints, and logs repeats, once a second).
    fn stalled(&mut self, since: Duration, new_second: bool) {
        let ms = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
        let first = self.stalled_ms.is_none();
        self.stalled_ms = Some(self.stalled_ms.map_or(ms, |seen| seen.max(ms)));
        if !first && !new_second {
            return;
        }
        let (input_held, input_refused) = self.input_fields();
        if first {
            warn!(
                event = "live_relay_stalled",
                session_id = %self.session_id,
                stalled_ms = ms,
                input_held = %input_held,
                input_refused = %input_refused,
                "the live recorder loop missed its heartbeat"
            );
        } else {
            debug!(
                event = "live_relay_stalled",
                session_id = %self.session_id,
                stalled_ms = ms,
                input_held = %input_held,
                input_refused = %input_refused,
                "the live recorder loop is still stalled"
            );
        }
    }

    /// The loop beats again. Logs the end of a stall once; `stalled_ms` is the
    /// longest gap the watchdog saw, so it may fall short of the real one by
    /// up to one [`RELAY_TICK`].
    fn beating(&mut self) {
        let Some(stalled_ms) = self.stalled_ms.take() else {
            return;
        };
        let (input_held, input_refused) = self.input_fields();
        tracing::info!(
            event = "live_relay_resumed",
            session_id = %self.session_id,
            stalled_ms,
            input_held = %input_held,
            input_refused = %input_refused,
            "the live recorder loop recovered"
        );
    }
}

/// How a field the watchdog cannot know is logged (specs/Fleet-Observability.md
/// § 3.1).
const NOT_REPORTED: &str = "not reported";

/// Paint "relay stalled Ns" over the footer whenever the loop misses its
/// heartbeat, once a second. The loop cannot draw while it is stalled; the
/// bytes go to the terminal through the same queue as its frames.
///
/// The thread logs through the subscriber that was current where the relay
/// was started, so a recorder whose subscriber is not the global default (a
/// test's, a scoped one) still sees the watchdog's lines. When none was set
/// there, it uses the global one, whenever that is installed.
fn spawn_watchdog(
    heartbeat: Arc<Heartbeat>,
    queue: Arc<Mutex<QueuedWriter>>,
    mut stall_log: StallLog,
) {
    let dispatch = tracing::dispatcher::get_default(|current| current.clone());
    let spawned = thread::Builder::new().name("ah-relay-watchdog".into()).spawn(move || {
        let _dispatch = (!dispatch.is::<tracing::subscriber::NoSubscriber>())
            .then(|| tracing::dispatcher::set_default(&dispatch));
        let mut painted_secs = 0;
        while !heartbeat.stop.load(Ordering::Relaxed) {
            if heartbeat.is_parked() {
                // The loop waits for an event: nothing to watch until it runs.
                painted_secs = 0;
                stall_log.beating();
                heartbeat.wait_while_parked();
                continue;
            }
            thread::sleep(heartbeat.next_look_in());
            if heartbeat.is_parked() {
                continue;
            }
            if heartbeat.stop.load(Ordering::Relaxed) {
                // The live view closed while this thread slept: its loop no
                // longer beats, and the terminal is no longer its to paint.
                break;
            }
            let since = heartbeat.since_last();
            if since < RELAY_HEARTBEAT_STALL {
                painted_secs = 0;
                stall_log.beating();
                continue;
            }
            let secs = since.as_secs();
            stall_log.stalled(since, secs != painted_secs);
            if secs == painted_secs {
                continue;
            }
            painted_secs = secs;
            let rows = crossterm::terminal::size().map(|(_, rows)| rows).unwrap_or(0);
            if rows == 0 {
                continue;
            }
            let paint = stalled_footer_paint(rows, secs);
            let mut queue = queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if queue.write_all(&paint).is_ok() {
                heartbeat.painted.store(true, Ordering::Relaxed);
            }
        }
    });
    if let Err(error) = spawned {
        warn!(%error, "could not start the live relay watchdog");
    }
}

/// The bytes that paint `relay stalled Ns` at the start of the footer row
/// (`rows`, 1-based) and put the cursor back: DECSC/DECRC save and restore
/// the cursor, CUP moves it, SGR 30;43 is black on yellow.
/// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>
fn stalled_footer_paint(rows: u16, secs: u64) -> Vec<u8> {
    format!(
        "\x1b7\x1b[{rows};1H\x1b[0;30;43m {} \x1b[0m\x1b8",
        relay_stalled_label(secs)
    )
    .into_bytes()
}

/// The watchdog's footer text.
pub fn relay_stalled_label(secs: u64) -> String {
    format!("\u{26a0} relay stalled {secs}s")
}

/// The footer notice for the relay's queues, or `None` while both flow:
///
/// - `agent not reading input (N held)` once keys have waited
///   [`RELAY_STALL_NOTICE_AFTER`] for the agent's PTY, with `, M refused`
///   when the queue was full and refused some;
/// - `terminal not draining` once a frame has waited as long for the
///   terminal.
///
/// Both together are joined with ` · `.
pub fn relay_notice(
    input: Option<QueuedWriterSnapshot>,
    output: Option<QueuedWriterSnapshot>,
) -> Option<String> {
    let stalled = |snapshot: &QueuedWriterSnapshot| {
        snapshot.held_bytes > 0
            && snapshot.stalled_for.is_some_and(|waited| waited >= RELAY_STALL_NOTICE_AFTER)
    };
    let mut parts = Vec::new();
    if let Some(input) = input.filter(|input| stalled(input) || input.refused_bytes > 0) {
        let mut held = format!("{} held", format_bytes(input.held_bytes as u64));
        if input.refused_bytes > 0 {
            held.push_str(&format!(", {} refused", format_bytes(input.refused_bytes)));
        }
        parts.push(format!("agent not reading input ({held})"));
    }
    if output.as_ref().is_some_and(stalled) {
        parts.push("terminal not draining".to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

/// `512 B`, `12.5 KiB`, `3.0 MiB`.
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(held: usize, stalled_ms: Option<u64>, refused: u64) -> QueuedWriterSnapshot {
        QueuedWriterSnapshot {
            held_bytes: held,
            stalled_for: stalled_ms.map(Duration::from_millis),
            refused_bytes: refused,
        }
    }

    #[test]
    fn no_notice_while_both_queues_flow() {
        assert_eq!(relay_notice(None, None), None);
        assert_eq!(
            relay_notice(Some(snapshot(0, None, 0)), Some(snapshot(0, None, 0))),
            None
        );
        // Held only briefly: an ordinary write in flight.
        assert_eq!(
            relay_notice(
                Some(snapshot(40, Some(200), 0)),
                Some(snapshot(5000, Some(900), 0))
            ),
            None
        );
    }

    #[test]
    fn held_input_names_how_much() {
        assert_eq!(
            relay_notice(Some(snapshot(140 * 1024, Some(1500), 0)), None).as_deref(),
            Some("agent not reading input (140.0 KiB held)")
        );
        assert_eq!(
            relay_notice(Some(snapshot(1 << 20, Some(300), 2048)), None).as_deref(),
            Some("agent not reading input (1.0 MiB held, 2.0 KiB refused)"),
            "refused input is reported whatever the stall time"
        );
    }

    #[test]
    fn an_undrained_terminal_is_reported_with_held_input() {
        assert_eq!(
            relay_notice(
                Some(snapshot(0, None, 0)),
                Some(snapshot(9000, Some(1000), 0))
            )
            .as_deref(),
            Some("terminal not draining")
        );
        assert_eq!(
            relay_notice(
                Some(snapshot(12, Some(4000), 0)),
                Some(snapshot(9000, Some(4000), 0))
            )
            .as_deref(),
            Some("agent not reading input (12 B held) \u{b7} terminal not draining")
        );
    }

    #[test]
    fn the_watchdog_paints_the_footer_row_and_restores_the_cursor() {
        let paint = String::from_utf8(stalled_footer_paint(40, 3)).unwrap();
        assert!(paint.starts_with("\x1b7\x1b[40;1H"), "{paint:?}");
        assert!(paint.contains("relay stalled 3s"), "{paint:?}");
        assert!(paint.ends_with("\x1b[0m\x1b8"), "{paint:?}");
    }

    #[test]
    fn a_frame_is_committed_whole_on_flush() {
        let queue = QueuedWriter::spawn(
            "test-terminal-out",
            Box::new(io::sink()),
            WritableWait::Retry,
            1024,
        );
        let status = queue.status();
        let mut output = TerminalOutput {
            frame: Vec::new(),
            queue: Arc::new(Mutex::new(queue)),
            hold: FrameHold::default(),
        };
        output.write_all(b"half a frame").unwrap();
        assert!(
            status.is_idle(),
            "nothing is queued before the frame is flushed"
        );
        output.write_all(&[b'x'; 2000]).unwrap();
        let refused = output.flush().expect_err("a frame larger than the queue is refused");
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        output.write_all(b"next frame").unwrap();
        output.flush().expect("a frame that fits is queued");
    }

    /// While the frame is held, ratatui's flushes (after the
    /// cells, after each cursor command) commit nothing: the frame and its
    /// cursor reach the terminal in one write (§6.0.6 CUR-AREQ5).
    #[test]
    fn a_held_frame_is_committed_once_at_its_end() {
        let queue = QueuedWriter::spawn(
            "test-terminal-out-held",
            Box::new(io::sink()),
            WritableWait::Retry,
            1024,
        );
        let status = queue.status();
        let mut output = TerminalOutput {
            frame: Vec::new(),
            queue: Arc::new(Mutex::new(queue)),
            hold: FrameHold::default(),
        };
        let hold = output.hold.clone();
        hold.hold();
        output.write_all(b"\x1b[?25lcells").unwrap();
        output.flush().unwrap();
        output.write_all(b"\x1b[?25h\x1b[5;7H").unwrap();
        output.flush().unwrap();
        assert!(status.is_idle(), "a held frame is not committed by a flush");
        assert_eq!(output.frame, b"\x1b[?25lcells\x1b[?25h\x1b[5;7H");
        hold.release();
        output.flush().expect("the whole frame is committed");
        assert!(output.frame.is_empty());
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// RA-M4: a healthy watchdog sleeps to the stall deadline, not in
    /// quarter-second steps, and only a stall brings the quick cadence back.
    #[test]
    fn the_watchdog_sleeps_to_the_stall_deadline_while_the_loop_beats() {
        let heartbeat = Heartbeat {
            start: Instant::now() - Duration::from_secs(60),
            last_ms: AtomicU64::new(NOT_STARTED),
            painted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            idle: IdleGate::default(),
        };
        // Before the first beat the watchdog waits the whole threshold.
        assert_eq!(heartbeat.next_look_in(), RELAY_HEARTBEAT_STALL);
        let now = heartbeat.start.elapsed().as_millis() as u64;
        heartbeat.last_ms.store(now, Ordering::Relaxed);
        let healthy = heartbeat.next_look_in();
        assert!(
            healthy > Duration::from_millis(1500) && healthy <= RELAY_HEARTBEAT_STALL,
            "a beating loop is next checked at its deadline, got {healthy:?}"
        );
        // A loop silent past the threshold is checked at the quick cadence.
        heartbeat.last_ms.store(now - 3_000, Ordering::Relaxed);
        assert_eq!(heartbeat.next_look_in(), RELAY_TICK);
    }

    /// RA-M4b: a loop parked in its `select!` is waiting for an event, not
    /// stalled, however long it waits, and the watchdog sleeps on the gate
    /// instead of looking. A loop that wakes and then stops beating is a stall.
    #[test]
    fn a_parked_loop_is_not_a_stall_and_one_that_woke_and_stopped_is() {
        let log = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let terminal = QueuedWriter::spawn(
            "test-parked-terminal",
            Box::new(io::sink()),
            WritableWait::Retry,
            1024,
        );
        let heartbeat = Arc::new(Heartbeat {
            start: Instant::now(),
            last_ms: AtomicU64::new(NOT_STARTED),
            painted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            idle: IdleGate::default(),
        });
        heartbeat.unpark();
        heartbeat.park();
        spawn_watchdog(
            Arc::clone(&heartbeat),
            Arc::new(Mutex::new(terminal)),
            StallLog::new(Some("s-parked".into()), None),
        );
        // Past the threshold and the next second: silence of a parked loop.
        thread::sleep(RELAY_HEARTBEAT_STALL + Duration::from_millis(1500));
        let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
        assert!(
            !text.contains("live_relay_stalled"),
            "a parked loop stalled:\n{text}"
        );
        assert!(
            !heartbeat.painted.load(Ordering::Relaxed),
            "the footer was painted over"
        );
        assert!(
            heartbeat.idle.deep.load(Ordering::SeqCst),
            "the watchdog sleeps on the gate while the loop is parked"
        );
        // The loop wakes and then stops beating: that is a stall.
        heartbeat.unpark();
        thread::sleep(RELAY_HEARTBEAT_STALL + Duration::from_millis(1500));
        let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
        assert!(
            text.contains("live_relay_stalled"),
            "a loop that stopped beating:\n{text}"
        );
        heartbeat.stop.store(true, Ordering::SeqCst);
        heartbeat.wake_watchdog();
    }

    /// specs/Fleet-Observability.md § 3.4: a stall of the loop's heartbeat is
    /// logged at WARN once when it starts, at DEBUG while it lasts, and at
    /// INFO once when the loop beats again, with the session and the input
    /// the stall held up. The watchdog runs on its own thread, so this also
    /// checks it logs to the subscriber of the thread that started it.
    #[test]
    fn a_stall_is_logged_once_when_it_starts_and_once_when_it_ends() {
        let log = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let input_queue = QueuedWriter::spawn(
            "test-stall-input",
            Box::new(io::sink()),
            WritableWait::Retry,
            1024,
        );
        let terminal = QueuedWriter::spawn(
            "test-stall-terminal",
            Box::new(io::sink()),
            WritableWait::Retry,
            1024,
        );
        let heartbeat = Arc::new(Heartbeat {
            start: Instant::now(),
            last_ms: AtomicU64::new(NOT_STARTED),
            painted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            idle: IdleGate::default(),
        });
        let beat = |heartbeat: &Heartbeat| {
            let now = heartbeat.start.elapsed().as_millis() as u64;
            heartbeat.last_ms.store(now, Ordering::Relaxed);
        };
        beat(&heartbeat);
        spawn_watchdog(
            Arc::clone(&heartbeat),
            Arc::new(Mutex::new(terminal)),
            StallLog::new(Some("s-stall".into()), Some(input_queue.status())),
        );
        // Long enough to cross both the 2 s threshold and the next second,
        // with a margin for a loaded host's late ticks.
        thread::sleep(RELAY_HEARTBEAT_STALL + Duration::from_millis(2500));
        beat(&heartbeat);
        thread::sleep(RELAY_TICK * 3);
        heartbeat.stop.store(true, Ordering::Relaxed);

        let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
        let stalled: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("event=\"live_relay_stalled\""))
            .collect();
        let resumed: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("event=\"live_relay_resumed\""))
            .collect();
        assert!(
            stalled.len() >= 2,
            "the stall is logged while it lasts:\n{text}"
        );
        assert!(
            stalled[0].contains(" WARN "),
            "it starts at WARN: {}",
            stalled[0]
        );
        for line in &stalled[1..] {
            assert!(line.contains(" DEBUG "), "it repeats at DEBUG: {line}");
        }
        assert_eq!(resumed.len(), 1, "the recovery is logged once:\n{text}");
        assert!(resumed[0].contains(" INFO "), "{}", resumed[0]);
        for line in stalled.iter().chain(&resumed) {
            assert!(line.contains("session_id=s-stall"), "{line}");
            assert!(
                line.contains("input_held=0") && line.contains("input_refused=0"),
                "{line}"
            );
        }
        let stalled_ms: u64 = resumed[0]
            .split("stalled_ms=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|ms| ms.parse().ok())
            .expect("stalled_ms");
        assert!(
            stalled_ms >= 3000,
            "the recovery says how long it lasted: {stalled_ms}"
        );
    }
}
