// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locate-and-click **orchestration** (VM4): the composite visual verbs that
//! sit on top of VM1 (framebuffer capture), VM2 (input injection) and VM3 (OCR).
//!
//! # The [`Screen`] seam
//!
//! Everything here is written against the [`Screen`] trait — `capture()` plus the
//! input verbs (`click`/`move_to`/`type_text`/`key`/`drag`) — **not** against a
//! concrete [`VncClient`](crate::VncClient). In production the screen is a live
//! [`VncClient`] over a `TcpStream` (the blanket
//! `impl<S: Read + Write> Screen for VncClient<S>` below wires that up for free);
//! in unit tests it is an in-memory mock that returns canned framebuffers and
//! records the clicks it received. That injection is what lets `click_text` and
//! `wait_text` be proven with **no real VM and no real sleep**.
//!
//! # [`Desktop`]: screen + OCR + clock
//!
//! [`Desktop`] bundles a [`Screen`], an [`Ocr`] backend and a [`Clock`]. It owns:
//!
//! - [`click_text`](Desktop::click_text) — capture → OCR → select the match →
//!   click the box center. The default selection rule is [`MatchStrategy::Unique`]
//!   (exactly one match required; **ambiguous or absent is a defined error, never a
//!   silent wrong click**). [`click_text_with`](Desktop::click_text_with) takes an
//!   explicit [`MatchStrategy`] (`First`, or `NearestTo` a hint point).
//! - [`wait_text`](Desktop::wait_text) — poll capture+OCR until the query appears
//!   (returning its box) or the timeout elapses ([`RfbError::WaitTimeout`]).
//!   Polling is driven by the injected [`Clock`], so tests use a [`ManualClock`]
//!   that advances virtual time on `sleep` — deterministic, zero wall-clock delay.

use crate::error::{Result, RfbError};
use crate::input::MouseButton;
use crate::ocr::{BoundingBox, Ocr, TextObservation};
use crate::rfb::Framebuffer;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// The visual/input surface `click_text`/`wait_text` drive.
///
/// This is the exact subset of [`VncClient`](crate::VncClient) VM4 needs, lifted
/// into a trait so a mock can stand in for a real VM. Coordinates are
/// **framebuffer pixels** (top-left origin) — the same space
/// [`BoundingBox`](crate::ocr::BoundingBox) uses.
pub trait Screen {
    /// Capture the current framebuffer as RGBA (a screenshot).
    fn capture(&mut self) -> Result<Framebuffer>;

    /// Left-click at `(x, y)` framebuffer pixels.
    fn click(&mut self, x: u16, y: u16) -> Result<()>;

    /// Move the pointer to `(x, y)` with no buttons held.
    fn move_to(&mut self, x: u16, y: u16) -> Result<()>;

    /// Type `text` into the guest (keysym-mapped, Shift-wrapped as needed).
    fn type_text(&mut self, text: &str) -> Result<()>;

    /// Send a key or chord (e.g. `return`, `ctrl+c`).
    fn key(&mut self, combo: &str) -> Result<()>;

    /// Drag `button` from `from` to `to` (framebuffer pixels).
    fn drag(&mut self, from: (u16, u16), to: (u16, u16), button: MouseButton) -> Result<()>;
}

/// A mutable reference to a [`Screen`] is itself a [`Screen`] (forwarding), so
/// the CLI can hand a `&mut VncClient` to [`Desktop::new`] and keep ownership.
impl<T: Screen + ?Sized> Screen for &mut T {
    fn capture(&mut self) -> Result<Framebuffer> {
        (**self).capture()
    }
    fn click(&mut self, x: u16, y: u16) -> Result<()> {
        (**self).click(x, y)
    }
    fn move_to(&mut self, x: u16, y: u16) -> Result<()> {
        (**self).move_to(x, y)
    }
    fn type_text(&mut self, text: &str) -> Result<()> {
        (**self).type_text(text)
    }
    fn key(&mut self, combo: &str) -> Result<()> {
        (**self).key(combo)
    }
    fn drag(&mut self, from: (u16, u16), to: (u16, u16), button: MouseButton) -> Result<()> {
        (**self).drag(from, to, button)
    }
}

/// Any live [`VncClient`](crate::VncClient) — over a real socket in production, a
/// loopback socket in integration tests — is a [`Screen`] for free.
impl<S: Read + Write> Screen for crate::VncClient<S> {
    fn capture(&mut self) -> Result<Framebuffer> {
        self.capture_framebuffer()
    }
    fn click(&mut self, x: u16, y: u16) -> Result<()> {
        crate::VncClient::click(self, x, y)
    }
    fn move_to(&mut self, x: u16, y: u16) -> Result<()> {
        crate::VncClient::move_to(self, x, y)
    }
    fn type_text(&mut self, text: &str) -> Result<()> {
        crate::VncClient::type_text(self, text)
    }
    fn key(&mut self, combo: &str) -> Result<()> {
        crate::VncClient::key(self, combo)
    }
    fn drag(&mut self, from: (u16, u16), to: (u16, u16), button: MouseButton) -> Result<()> {
        crate::VncClient::drag(self, from, to, button)
    }
}

/// How [`Desktop::click_text_with`] / [`Desktop::find_text`] pick one box when the
/// query matches several on-screen regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchStrategy {
    /// Require **exactly one** match. Zero → [`RfbError::TextNotFound`]; more than
    /// one → [`RfbError::AmbiguousText`]. This is the default and the safe rule:
    /// it never clicks a guessed target.
    #[default]
    Unique,
    /// Take the **first** match in reading order (topmost, then leftmost). Zero →
    /// [`RfbError::TextNotFound`]. Use when duplicates are expected and any one
    /// will do.
    First,
    /// Take the match whose box center is **nearest** to the hint point
    /// `(x, y)` (framebuffer pixels). Zero → [`RfbError::TextNotFound`]. Use to
    /// disambiguate by rough location.
    NearestTo(u16, u16),
}

/// A monotonic clock abstraction so [`Desktop::wait_text`] can be tested without
/// real sleeping.
///
/// Production uses [`SystemClock`] (`Instant` + `thread::sleep`). Tests use
/// [`ManualClock`], which advances virtual time on `sleep` and never blocks — so
/// "the text appears after N polls" is exercised deterministically and instantly.
pub trait Clock {
    /// Time elapsed since the clock's start.
    fn elapsed(&self) -> Duration;
    /// Advance/wait by `dur` (real sleep in production; virtual in tests).
    fn sleep(&mut self, dur: Duration);
}

/// Real wall-clock: `Instant::now()` for elapsed, `thread::sleep` for waiting.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// Start a clock at "now".
    #[must_use]
    pub fn new() -> Self {
        SystemClock {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
    fn sleep(&mut self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

/// A virtual clock for tests: `sleep(d)` just adds `d` to the elapsed total; it
/// never blocks. Makes `wait_text` polling deterministic and instant.
#[derive(Debug, Default)]
pub struct ManualClock {
    elapsed: Duration,
}

impl ManualClock {
    /// A manual clock starting at zero elapsed.
    #[must_use]
    pub fn new() -> Self {
        ManualClock::default()
    }
}

impl Clock for ManualClock {
    fn elapsed(&self) -> Duration {
        self.elapsed
    }
    fn sleep(&mut self, dur: Duration) {
        self.elapsed += dur;
    }
}

/// How often, and for how long, [`Desktop::wait_text`] polls.
#[derive(Debug, Clone, Copy)]
pub struct WaitConfig {
    /// Give up (with [`RfbError::WaitTimeout`]) once elapsed time reaches this.
    pub timeout: Duration,
    /// Sleep this long between capture+OCR attempts.
    pub poll_interval: Duration,
}

impl WaitConfig {
    /// A config with the given timeout and poll interval.
    #[must_use]
    pub fn new(timeout: Duration, poll_interval: Duration) -> Self {
        WaitConfig {
            timeout,
            poll_interval,
        }
    }
}

impl Default for WaitConfig {
    /// 10 s timeout, 500 ms poll interval.
    fn default() -> Self {
        WaitConfig {
            timeout: Duration::from_secs(10),
            poll_interval: Duration::from_millis(500),
        }
    }
}

/// The VM4 orchestrator: a [`Screen`] + an [`Ocr`] backend + a [`Clock`].
///
/// Construct with [`Desktop::new`] (default [`SystemClock`]) in production, or
/// [`Desktop::with_clock`] (e.g. a [`ManualClock`]) in tests.
pub struct Desktop<S: Screen, C: Clock = SystemClock> {
    screen: S,
    ocr: Box<dyn Ocr>,
    clock: C,
}

impl<S: Screen> Desktop<S, SystemClock> {
    /// A desktop over `screen` using `ocr`, driven by a real [`SystemClock`].
    pub fn new(screen: S, ocr: Box<dyn Ocr>) -> Self {
        Desktop {
            screen,
            ocr,
            clock: SystemClock::new(),
        }
    }
}

impl<S: Screen, C: Clock> Desktop<S, C> {
    /// A desktop with an explicit clock (tests inject a [`ManualClock`]).
    pub fn with_clock(screen: S, ocr: Box<dyn Ocr>, clock: C) -> Self {
        Desktop { screen, ocr, clock }
    }

    /// Borrow the underlying screen (to send raw input verbs directly).
    pub fn screen_mut(&mut self) -> &mut S {
        &mut self.screen
    }

    /// Take a screenshot (decode the current framebuffer).
    pub fn screenshot(&mut self) -> Result<Framebuffer> {
        self.screen.capture()
    }

    /// Screenshot then OCR: recognized text runs with pixel boxes.
    pub fn ocr(&mut self) -> Result<Vec<TextObservation>> {
        let fb = self.screen.capture()?;
        self.ocr.recognize(&fb)
    }

    /// Screenshot → OCR → boxes of every observation matching `query` (the
    /// [`Ocr::locate`] rule: case-insensitive, whitespace-normalized substring).
    pub fn locate_text(&mut self, query: &str) -> Result<Vec<BoundingBox>> {
        let fb = self.screen.capture()?;
        self.ocr.locate(&fb, query)
    }

    /// Screenshot → OCR → select **one** box for `query` per `strategy`, without
    /// clicking. Errors per the strategy (see [`MatchStrategy`]).
    pub fn find_text(&mut self, query: &str, strategy: MatchStrategy) -> Result<BoundingBox> {
        let boxes = self.locate_text(query)?;
        select_box(query, boxes, strategy)
    }

    /// Screenshot → OCR → **unique** match → click its center. The safe default:
    /// absent → [`RfbError::TextNotFound`], ambiguous → [`RfbError::AmbiguousText`]
    /// (never a guessed click). Returns the clicked box.
    pub fn click_text(&mut self, query: &str) -> Result<BoundingBox> {
        self.click_text_with(query, MatchStrategy::Unique)
    }

    /// Like [`click_text`](Self::click_text) but with an explicit [`MatchStrategy`].
    pub fn click_text_with(&mut self, query: &str, strategy: MatchStrategy) -> Result<BoundingBox> {
        let bbox = self.find_text(query, strategy)?;
        let (cx, cy) = center_u16(&bbox);
        self.screen.click(cx, cy)?;
        Ok(bbox)
    }

    /// Poll screenshot+OCR until `query` appears, returning the box selected by
    /// `strategy`, or [`RfbError::WaitTimeout`] once `cfg.timeout` elapses.
    ///
    /// The first attempt happens immediately (elapsed 0); after each miss it
    /// [`Clock::sleep`]s `cfg.poll_interval` and re-checks, stopping once
    /// `elapsed >= timeout`. With a [`ManualClock`] this is fully deterministic:
    /// `ceil(timeout / poll_interval) + 1` attempts and no real delay.
    pub fn wait_text(
        &mut self,
        query: &str,
        cfg: WaitConfig,
        strategy: MatchStrategy,
    ) -> Result<BoundingBox> {
        loop {
            let boxes = self.locate_text(query)?;
            if !boxes.is_empty() {
                return select_box(query, boxes, strategy);
            }
            if self.clock.elapsed() >= cfg.timeout {
                return Err(RfbError::WaitTimeout {
                    query: query.to_string(),
                    elapsed_ms: self.clock.elapsed().as_millis(),
                });
            }
            self.clock.sleep(cfg.poll_interval);
        }
    }
}

/// Convert a box center `(u32, u32)` to `(u16, u16)` pointer coordinates. The box
/// came from a framebuffer whose dimensions are `u16`, so the center always fits;
/// we clamp defensively rather than panic on a malformed backend box.
fn center_u16(bbox: &BoundingBox) -> (u16, u16) {
    let (cx, cy) = bbox.center();
    (
        u16::try_from(cx).unwrap_or(u16::MAX),
        u16::try_from(cy).unwrap_or(u16::MAX),
    )
}

/// Apply a [`MatchStrategy`] to the located boxes, or a defined error.
fn select_box(
    query: &str,
    boxes: Vec<BoundingBox>,
    strategy: MatchStrategy,
) -> Result<BoundingBox> {
    if boxes.is_empty() {
        return Err(RfbError::TextNotFound {
            query: query.to_string(),
        });
    }
    match strategy {
        MatchStrategy::Unique => {
            if boxes.len() > 1 {
                return Err(RfbError::AmbiguousText {
                    query: query.to_string(),
                    count: boxes.len(),
                });
            }
            Ok(boxes[0])
        }
        MatchStrategy::First => {
            // Reading order: smallest y, then smallest x.
            Ok(boxes.into_iter().min_by_key(|b| (b.y, b.x)).expect("non-empty checked above"))
        }
        MatchStrategy::NearestTo(hx, hy) => {
            let (hx, hy) = (i64::from(hx), i64::from(hy));
            Ok(boxes
                .into_iter()
                .min_by_key(|b| {
                    let (cx, cy) = b.center();
                    let dx = i64::from(cx) - hx;
                    let dy = i64::from(cy) - hy;
                    dx * dx + dy * dy
                })
                .expect("non-empty checked above"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputEvent;
    use std::cell::RefCell;

    /// A record of one input verb the mock screen received.
    #[derive(Debug, Clone, PartialEq)]
    enum Action {
        Click(u16, u16),
        Move(u16, u16),
        Type(String),
        Key(String),
        Drag((u16, u16), (u16, u16)),
    }

    /// A mock [`Screen`]: `capture()` returns a fixed-size canned framebuffer
    /// (content is irrelevant — the paired [`ScriptedOcr`] decides what is
    /// "seen"); every input verb is recorded for assertions.
    struct MockScreen {
        fb: Framebuffer,
        actions: Vec<Action>,
        captures: usize,
    }

    impl MockScreen {
        fn new(w: u16, h: u16) -> Self {
            MockScreen {
                fb: Framebuffer::new(w, h),
                actions: Vec::new(),
                captures: 0,
            }
        }
    }

    impl Screen for MockScreen {
        fn capture(&mut self) -> Result<Framebuffer> {
            self.captures += 1;
            Ok(self.fb.clone())
        }
        fn click(&mut self, x: u16, y: u16) -> Result<()> {
            self.actions.push(Action::Click(x, y));
            Ok(())
        }
        fn move_to(&mut self, x: u16, y: u16) -> Result<()> {
            self.actions.push(Action::Move(x, y));
            Ok(())
        }
        fn type_text(&mut self, text: &str) -> Result<()> {
            self.actions.push(Action::Type(text.to_string()));
            Ok(())
        }
        fn key(&mut self, combo: &str) -> Result<()> {
            self.actions.push(Action::Key(combo.to_string()));
            Ok(())
        }
        fn drag(&mut self, from: (u16, u16), to: (u16, u16), _button: MouseButton) -> Result<()> {
            self.actions.push(Action::Drag(from, to));
            Ok(())
        }
    }

    /// An OCR mock that returns a scripted sequence of observation sets — one per
    /// `recognize()` call — so a test can make text "appear after N polls". Once
    /// the script is exhausted the last set repeats.
    struct ScriptedOcr {
        frames: Vec<Vec<TextObservation>>,
        call: RefCell<usize>,
    }

    impl ScriptedOcr {
        /// A backend that returns `frames[i]` on the i-th `recognize` (last repeats).
        fn scripted(frames: Vec<Vec<TextObservation>>) -> Box<dyn Ocr> {
            Box::new(ScriptedOcr {
                frames,
                call: RefCell::new(0),
            })
        }
        /// A backend that always reports the same fixed observations.
        fn fixed(obs: Vec<TextObservation>) -> Box<dyn Ocr> {
            Self::scripted(vec![obs])
        }
    }

    impl Ocr for ScriptedOcr {
        fn recognize(&self, _image: &Framebuffer) -> Result<Vec<TextObservation>> {
            let mut i = self.call.borrow_mut();
            let idx = (*i).min(self.frames.len().saturating_sub(1));
            *i += 1;
            Ok(self.frames[idx].clone())
        }
    }

    fn obs(text: &str, x: u32, y: u32, w: u32, h: u32) -> TextObservation {
        TextObservation {
            text: text.to_string(),
            bbox_px: BoundingBox {
                x,
                y,
                width: w,
                height: h,
            },
            confidence: 0.99,
        }
    }

    // ---- click_text: unique match → correct click coords ----

    #[test]
    fn click_text_unique_match_clicks_box_center() {
        let screen = MockScreen::new(800, 600);
        // "Continue" box spans x:100..140, y:200..220 → center (120, 210).
        let ocr = ScriptedOcr::fixed(vec![obs("Continue", 100, 200, 40, 20)]);
        let mut d = Desktop::new(screen, ocr);

        let clicked = d.click_text("continue").unwrap();
        assert_eq!(clicked.center(), (120, 210));
        assert_eq!(d.screen_mut().actions, vec![Action::Click(120, 210)]);
    }

    // ---- click_text: absent → TextNotFound, no click ----

    #[test]
    fn click_text_absent_errors_and_does_not_click() {
        let screen = MockScreen::new(800, 600);
        let ocr = ScriptedOcr::fixed(vec![obs("Cancel", 10, 10, 30, 12)]);
        let mut d = Desktop::new(screen, ocr);

        match d.click_text("continue") {
            Err(RfbError::TextNotFound { query }) => assert_eq!(query, "continue"),
            other => panic!("expected TextNotFound, got {other:?}"),
        }
        assert!(
            d.screen_mut().actions.is_empty(),
            "must not click on a miss"
        );
    }

    // ---- click_text: ambiguous → AmbiguousText, no click ----

    #[test]
    fn click_text_ambiguous_unique_errors_and_does_not_click() {
        let screen = MockScreen::new(800, 600);
        let ocr = ScriptedOcr::fixed(vec![obs("OK", 10, 10, 20, 10), obs("ok", 400, 300, 20, 10)]);
        let mut d = Desktop::new(screen, ocr);

        match d.click_text("ok") {
            Err(RfbError::AmbiguousText { query, count }) => {
                assert_eq!(query, "ok");
                assert_eq!(count, 2);
            }
            other => panic!("expected AmbiguousText, got {other:?}"),
        }
        assert!(
            d.screen_mut().actions.is_empty(),
            "must not click when ambiguous"
        );
    }

    // ---- click_text: First strategy resolves ambiguity by reading order ----

    #[test]
    fn click_text_first_strategy_picks_reading_order() {
        let screen = MockScreen::new(800, 600);
        let ocr = ScriptedOcr::fixed(vec![
            obs("Next", 500, 400, 40, 20), // lower on screen
            obs("Next", 100, 50, 40, 20),  // topmost → chosen
        ]);
        let mut d = Desktop::new(screen, ocr);

        let clicked = d.click_text_with("next", MatchStrategy::First).unwrap();
        assert_eq!(clicked.center(), (120, 60));
        assert_eq!(d.screen_mut().actions, vec![Action::Click(120, 60)]);
    }

    // ---- click_text: NearestTo disambiguates by hint point ----

    #[test]
    fn click_text_nearest_to_hint_picks_closest() {
        let screen = MockScreen::new(800, 600);
        let ocr = ScriptedOcr::fixed(vec![
            obs("Save", 10, 10, 40, 20),   // center (30, 20)
            obs("Save", 700, 500, 40, 20), // center (720, 510)
        ]);
        let mut d = Desktop::new(screen, ocr);

        // Hint near the bottom-right → the (720, 510) box.
        let clicked = d.click_text_with("save", MatchStrategy::NearestTo(710, 505)).unwrap();
        assert_eq!(clicked.center(), (720, 510));
        assert_eq!(d.screen_mut().actions, vec![Action::Click(720, 510)]);
    }

    // ---- wait_text: present immediately ----

    #[test]
    fn wait_text_present_on_first_poll_no_sleep() {
        let screen = MockScreen::new(640, 480);
        let ocr = ScriptedOcr::fixed(vec![obs("Ready", 50, 60, 40, 16)]);
        let clock = ManualClock::new();
        let mut d = Desktop::with_clock(screen, ocr, clock);

        let bbox = d
            .wait_text(
                "ready",
                WaitConfig::new(Duration::from_secs(5), Duration::from_millis(500)),
                MatchStrategy::Unique,
            )
            .unwrap();
        assert_eq!(bbox.center(), (70, 68));
    }

    // ---- wait_text: becomes present after N polls ----

    #[test]
    fn wait_text_appears_after_three_polls() {
        let screen = MockScreen::new(640, 480);
        // First two polls see nothing, the third sees "Done".
        let ocr = ScriptedOcr::scripted(vec![vec![], vec![], vec![obs("Done", 200, 100, 30, 14)]]);
        let clock = ManualClock::new();
        let mut d = Desktop::with_clock(screen, ocr, clock);

        let bbox = d
            .wait_text(
                "done",
                WaitConfig::new(Duration::from_secs(10), Duration::from_millis(500)),
                MatchStrategy::Unique,
            )
            .unwrap();
        assert_eq!(bbox.center(), (215, 107));
        // Three captures (polls); two sleeps of 500ms → 1000ms virtual elapsed.
        assert_eq!(d.screen_mut().captures, 3);
    }

    // ---- wait_text: never appears → WaitTimeout ----

    #[test]
    fn wait_text_times_out_when_never_present() {
        let screen = MockScreen::new(640, 480);
        let ocr = ScriptedOcr::fixed(vec![obs("Loading", 10, 10, 40, 16)]);
        let clock = ManualClock::new();
        let mut d = Desktop::with_clock(screen, ocr, clock);

        match d.wait_text(
            "done",
            WaitConfig::new(Duration::from_secs(2), Duration::from_millis(500)),
            MatchStrategy::Unique,
        ) {
            Err(RfbError::WaitTimeout { query, elapsed_ms }) => {
                assert_eq!(query, "done");
                // timeout=2000ms, poll=500ms: polls at t=0,500,1000,1500,2000;
                // the t=2000 poll trips `elapsed >= timeout`.
                assert_eq!(elapsed_ms, 2000);
            }
            other => panic!("expected WaitTimeout, got {other:?}"),
        }
    }

    // ---- the VncClient blanket impl really is a Screen (compile + dispatch) ----

    #[test]
    fn vnc_client_is_a_screen() {
        use crate::VncClient;
        use std::io::Cursor;

        // A do-nothing duplex: reads EOF, writes are dropped. We only need the
        // input verbs, which the blanket impl forwards to the input encoders.
        struct Sink(Cursor<Vec<u8>>);
        impl Read for Sink {
            fn read(&mut self, _b: &mut [u8]) -> std::io::Result<usize> {
                Ok(0)
            }
        }
        impl Write for Sink {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut client: VncClient<Sink> = VncClient::new(Sink(Cursor::new(Vec::new())));
        // Drive it through the trait object path.
        let screen: &mut dyn Screen = &mut client;
        screen.click(3, 4).unwrap();
        let bytes = client.into_inner().0.into_inner();
        assert_eq!(
            bytes,
            InputEvent::pointer(0, 3, 4)
                .to_bytes()
                .iter()
                .copied()
                .chain(InputEvent::pointer(MouseButton::Left.mask(), 3, 4).to_bytes(),)
                .chain(InputEvent::pointer(0, 3, 4).to_bytes(),)
                .collect::<Vec<_>>()
        );
    }
}
