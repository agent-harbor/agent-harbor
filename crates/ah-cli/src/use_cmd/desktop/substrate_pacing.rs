// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human cadence and pointer motion on the GuiAssert desktop substrate
//! (GuiAssert Desktop Substrate, GA5a step 3).
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md` § "Inputs that differ
//! between transports" (human cadence) and `specs/Computer-Use/Computer-Use.md`
//! § "Tier 2.5: Human-Cadence Options".
//!
//! Agent Harbor generates the timing and the motion path with the shared
//! `ah-automation-pacing` samplers; GuiAssert only delivers each step:
//!
//! * **typing** is one `type --stdin` per character, separated by the
//!   sampled inter-keystroke delay (plus the word and punctuation pauses),
//!   and a sampled typo is a wrong character, the inter-keystroke delay and a
//!   `key BackSpace` before the right one;
//! * **click motion** is a `move --to` per sampled path point, each sent at
//!   the point's own time, then the `click` at the requested point;
//! * **drag motion** is one `drag --path` through the sampled path's interior
//!   points with `--duration-ms` the path's duration (change request C17): a
//!   drag cannot be composed of separate requests, because the button stays
//!   down.
//!
//! Composition needs the serve transport, where requests for one session run
//! in order and cost no process start. On the CLI transport the cadence's
//! `backend` hint decides (spec, same section): `strict` refuses, and
//! `best_effort` (the default, and the only behaviour for motion, which has
//! no hint) delivers the input unpaced with a warning.
//!
//! GuiAssert reports no pointer position, so a motion starts where Agent
//! Harbor last put the pointer in that session (remembered in a small file
//! under the desktop session metadata directory, because one-shot commands
//! are separate processes), or at the centre of the primary display when
//! nothing is remembered. The missing primitive is recorded as a request in
//! GuiAssert's ledger (GS15).

#![allow(clippy::disallowed_methods)] // a best-effort warning goes to stderr

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ah_automation_pacing::mouse::PathPoint;
use ah_desktop_guiassert::contract::{InputReport, Point, Rect};
use ah_desktop_guiassert::requests::{ClickRequest, DragRequest};
use ah_desktop_guiassert::{GuiAssert, GuiAssertError, TransportKind};
use ah_domain_types::desktop_cadence::{MouseMotionOpts, TypingBackend, TypingCadenceOpts};

/// GuiAssert's `drag --path` takes at most this many waypoints (GuiAssert
/// `Desktop-Substrate.md` §7.5, "Drag paths").
const MAX_DRAG_WAYPOINTS: usize = 1000;

/// What a cadenced `type` delivered. Never the characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CadenceReport {
    /// Characters of the requested text, all typed.
    pub length: usize,
    /// `type` requests sent (the characters plus the mistyped ones).
    pub keystrokes: usize,
    /// Transient typos typed and corrected with `key BackSpace`.
    pub typos: usize,
}

/// How a paced input is delivered on `ga`'s transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Composed from per-step requests (serve).
    Composed,
    /// Delivered at once, without pacing, after a warning (CLI,
    /// best-effort).
    Unpaced,
}

/// Decide how `what` (e.g. `--cadence`) is delivered on `ga`'s transport, or
/// refuse it (CLI with `strict`).
pub(crate) fn delivery(ga: &GuiAssert, what: &str, strict: bool) -> anyhow::Result<Delivery> {
    if ga.config().transport == TransportKind::Serve {
        return Ok(Delivery::Composed);
    }
    if strict {
        anyhow::bail!(
            "{what} with backend \"strict\" needs the serve transport, where per-step requests \
             are ordered per session (AH_GUIASSERT_TRANSPORT=cli is set); unset it or set it \
             to `serve`"
        );
    }
    eprintln!(
        "warning: {what} is ignored on the GuiAssert CLI transport (AH_GUIASSERT_TRANSPORT=cli); \
         the input is delivered unpaced"
    );
    Ok(Delivery::Unpaced)
}

/// Parse a `--cadence` JSON object.
pub(crate) fn parse_cadence(raw: &str) -> anyhow::Result<TypingCadenceOpts> {
    serde_json::from_str(raw).map_err(|e| {
        anyhow::anyhow!("invalid --cadence (a TypingCadenceOpts JSON object is expected): {e}")
    })
}

/// Parse a `--motion` JSON object.
pub(crate) fn parse_motion(raw: &str) -> anyhow::Result<MouseMotionOpts> {
    serde_json::from_str(raw).map_err(|e| {
        anyhow::anyhow!("invalid --motion (a MouseMotionOpts JSON object is expected): {e}")
    })
}

/// Whether a cadence asks for strict timing.
pub(crate) fn is_strict(opts: &TypingCadenceOpts) -> bool {
    opts.backend == Some(TypingBackend::Strict)
}

/// Type `text` with `opts`' cadence, one character per `type` request.
pub(crate) fn type_with_cadence(
    ga: &GuiAssert,
    text: &str,
    opts: &TypingCadenceOpts,
) -> Result<CadenceReport, GuiAssertError> {
    type_with_cadence_using(ga, text, opts, &mut rand::thread_rng(), std::thread::sleep)
}

fn type_with_cadence_using<R: rand::Rng + ?Sized>(
    ga: &GuiAssert,
    text: &str,
    opts: &TypingCadenceOpts,
    rng: &mut R,
    mut sleep: impl FnMut(Duration),
) -> Result<CadenceReport, GuiAssertError> {
    let cadence = opts.resolve();
    let mut report = CadenceReport {
        length: 0,
        keystrokes: 0,
        typos: 0,
    };
    let count = text.chars().count();
    let mut buffer = [0u8; 4];
    for (index, ch) in text.chars().enumerate() {
        if ch.is_alphanumeric() && cadence.should_insert_typo(rng) {
            let wrong = typo_for(ch, rng);
            ga.type_text(wrong.encode_utf8(&mut buffer), None)?;
            report.keystrokes += 1;
            sleep(ms(cadence.sample_inter_keystroke_ms(rng)));
            ga.key("BackSpace")?;
            report.typos += 1;
            sleep(ms(cadence.sample_inter_keystroke_ms(rng)));
        }
        ga.type_text(ch.encode_utf8(&mut buffer), None)?;
        report.keystrokes += 1;
        report.length += 1;
        if index + 1 == count {
            break;
        }
        let mut pause = cadence.sample_inter_keystroke_ms(rng);
        if ch.is_whitespace() {
            pause = pause.saturating_add(cadence.sample_inter_word_pause_ms(rng));
        } else if is_punctuation(ch) {
            pause = pause.saturating_add(cadence.sample_punctuation_pause_ms(rng));
        }
        sleep(ms(pause));
    }
    Ok(report)
}

fn ms(value: u32) -> Duration {
    Duration::from_millis(u64::from(value))
}

/// The characters after which a typist pauses as at the end of a phrase.
fn is_punctuation(ch: char) -> bool {
    matches!(ch, '.' | ',' | ';' | ':' | '!' | '?')
}

/// A plausible wrong key for `intended`: another character of the same
/// class (a digit for a digit, a letter of the same case otherwise).
fn typo_for<R: rand::Rng + ?Sized>(intended: char, rng: &mut R) -> char {
    let pool: &[u8] = if intended.is_ascii_digit() {
        b"0123456789"
    } else if intended.is_uppercase() {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"
    } else {
        b"abcdefghijklmnopqrstuvwxyz"
    };
    loop {
        let candidate = char::from(pool[rng.gen_range(0..pool.len())]);
        if candidate != intended {
            return candidate;
        }
    }
}

/// Click with `opts`' motion: a curved approach of `move` requests from
/// where the pointer is (see the module docs), then the click itself at the
/// requested point.
pub(crate) fn click_with_motion(
    ga: &GuiAssert,
    request: &ClickRequest,
    opts: &MouseMotionOpts,
) -> Result<InputReport, GuiAssertError> {
    let bounds = desktop_bounds(ga)?;
    let from = recall_pointer(ga.session()).unwrap_or_else(|| centre(bounds));
    let path =
        opts.resolve()
            .generate_path(to_f32(from), to_f32(request.at), &mut rand::thread_rng());
    let start = Instant::now();
    let mut last = from;
    for point in path.iter().skip(1) {
        let at = clamp(point, bounds);
        if at == last {
            continue;
        }
        wait_until(start, point.t_ms);
        ga.move_to(at)?;
        last = at;
        remember_pointer(ga.session(), at);
    }
    let input = ga.click(request)?;
    remember_pointer(ga.session(), request.at);
    Ok(input)
}

/// Drag with `opts`' motion: one `drag --path` through the sampled path's
/// interior points, spanning the path's sampled duration.
pub(crate) fn drag_with_motion(
    ga: &GuiAssert,
    request: &DragRequest,
    opts: &MouseMotionOpts,
) -> Result<InputReport, GuiAssertError> {
    let bounds = desktop_bounds(ga)?;
    let path = opts.resolve().generate_path(
        to_f32(request.from),
        to_f32(request.to),
        &mut rand::thread_rng(),
    );
    let paced = DragRequest {
        path: drag_waypoints(&path, request.from, request.to, bounds),
        duration_ms: path.last().map(|p| u64::from(p.t_ms)).filter(|ms| *ms > 0),
        ..request.clone()
    };
    let input = ga.drag(&paced)?;
    remember_pointer(ga.session(), request.to);
    Ok(input)
}

/// The interior points of a sampled path as `drag --path` waypoints: rounded
/// to desktop pixels, kept inside the desktop, without repeats or the
/// endpoints themselves, and thinned evenly to GuiAssert's limit.
fn drag_waypoints(path: &[PathPoint], from: Point, to: Point, bounds: Rect) -> Vec<Point> {
    let mut points: Vec<Point> = Vec::new();
    let interior = path.get(1..path.len().saturating_sub(1)).unwrap_or_default();
    for point in interior {
        let at = clamp(point, bounds);
        if at == from || at == to || points.last() == Some(&at) {
            continue;
        }
        points.push(at);
    }
    if points.len() > MAX_DRAG_WAYPOINTS {
        let step = points.len() as f64 / MAX_DRAG_WAYPOINTS as f64;
        points = (0..MAX_DRAG_WAYPOINTS).map(|i| points[((i as f64) * step) as usize]).collect();
    }
    points
}

fn wait_until(start: Instant, t_ms: u32) {
    let due = start + ms(t_ms);
    let now = Instant::now();
    if due > now {
        std::thread::sleep(due - now);
    }
}

fn to_f32(point: Point) -> (f32, f32) {
    (point[0] as f32, point[1] as f32)
}

fn centre(bounds: Rect) -> Point {
    [bounds[0] + bounds[2] / 2, bounds[1] + bounds[3] / 2]
}

/// A path point as a desktop pixel inside `bounds` (an overshoot past a
/// screen edge would otherwise ask GuiAssert to move off the desktop).
fn clamp(point: &PathPoint, bounds: Rect) -> Point {
    let max_x = bounds[0] + (bounds[2] - 1).max(0);
    let max_y = bounds[1] + (bounds[3] - 1).max(0);
    [
        (point.x.round() as i64).clamp(bounds[0], max_x),
        (point.y.round() as i64).clamp(bounds[1], max_y),
    ]
}

/// The bounding box of the session's displays, in desktop coordinates.
fn desktop_bounds(ga: &GuiAssert) -> Result<Rect, GuiAssertError> {
    let displays = ga.displays()?;
    let mut iter = displays.iter().map(|d| d.bounds);
    let Some(first) = iter.next() else {
        return Err(GuiAssertError::NotFound {
            verb: "displays".to_string(),
            object: ah_desktop_guiassert::NotFoundObject::Display,
            message: format!("the session `{}` reports no display", ga.session()),
        });
    };
    let (mut x0, mut y0) = (first[0], first[1]);
    let (mut x1, mut y1) = (first[0] + first[2], first[1] + first[3]);
    for b in iter {
        x0 = x0.min(b[0]);
        y0 = y0.min(b[1]);
        x1 = x1.max(b[0] + b[2]);
        y1 = y1.max(b[1] + b[3]);
    }
    Ok([x0, y0, x1 - x0, y1 - y0])
}

// ---------------------------------------------------------------------------
// Where Agent Harbor last put the pointer
// ---------------------------------------------------------------------------

/// The file remembering the pointer of GuiAssert session `session`, in Agent
/// Harbor's private GuiAssert directory (`0700`, owned by this user; see
/// [`super::substrate_session::private_state_dir`]), or `None` for a session
/// id that is not a plain file name or when that directory is not private.
fn pointer_file(session: &str) -> Option<PathBuf> {
    if !super::substrate_session::plain_file_stem(session) {
        return None;
    }
    Some(super::substrate_session::private_state_dir()?.join(format!("pointer-{session}.json")))
}

/// Remember that Agent Harbor put the pointer of `session` at `at`.
/// Best-effort: a write that fails only costs the next motion its start.
pub(crate) fn remember_pointer(session: &str, at: Point) {
    let Some(path) = pointer_file(session) else {
        return;
    };
    // Written beside, then renamed over, so a concurrent reader never sees
    // half a position.
    let partial = path.with_extension("json.partial");
    if std::fs::write(&partial, serde_json::json!({ "at": at }).to_string()).is_ok() {
        let _ = std::fs::rename(&partial, &path);
    }
}

/// Forget the pointer of `session`, whose desktop has ended.
pub(crate) fn forget_pointer(session: &str) {
    if let Some(path) = pointer_file(session) {
        let _ = std::fs::remove_file(path);
    }
}

/// Where Agent Harbor last put the pointer of `session`, if it remembers.
pub(crate) fn recall_pointer(session: &str) -> Option<Point> {
    let text = std::fs::read_to_string(pointer_file(session)?).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let at = value.get("at")?.as_array()?;
    match at.as_slice() {
        [x, y] => Some([x.as_i64()?, y.as_i64()?]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    fn point(x: f32, y: f32, t_ms: u32) -> PathPoint {
        PathPoint { x, y, t_ms }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn drag_waypoints_drop_the_endpoints_repeats_and_stay_on_the_desktop() {
        let path = vec![
            point(10.0, 10.0, 0),
            point(10.2, 10.1, 5),
            point(20.4, 15.6, 10),
            point(20.4, 15.6, 15),
            point(-30.0, 2000.0, 20),
            point(50.0, 50.0, 30),
        ];
        let waypoints = drag_waypoints(&path, [10, 10], [50, 50], [0, 0, 1280, 800]);
        assert_eq!(waypoints, vec![[20, 16], [0, 799]]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn drag_waypoints_are_thinned_to_guiassert_s_limit() {
        let path: Vec<PathPoint> =
            (0..3000).map(|i| point(i as f32 % 1280.0, (i / 1280) as f32, i)).collect();
        let waypoints = drag_waypoints(&path, [0, 0], [1279, 2], [0, 0, 1280, 800]);
        assert_eq!(waypoints.len(), MAX_DRAG_WAYPOINTS);
        assert!(waypoints.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_typo_is_another_character_of_the_same_class() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        for intended in ['a', 'Q', '5'] {
            for _ in 0..200 {
                let wrong = typo_for(intended, &mut rng);
                assert_ne!(wrong, intended);
                assert_eq!(wrong.is_ascii_digit(), intended.is_ascii_digit());
                assert_eq!(wrong.is_uppercase(), intended.is_uppercase());
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_cadence_backend_hint_decides_on_the_cli_transport() {
        let cli = GuiAssert::new(ah_desktop_guiassert::GuiAssertConfig::new(
            "guiassert",
            TransportKind::Cli,
        ));
        let serve = GuiAssert::new(ah_desktop_guiassert::GuiAssertConfig::new(
            "guiassert",
            TransportKind::Serve,
        ));
        assert_eq!(
            delivery(&serve, "--cadence", true).unwrap(),
            Delivery::Composed
        );
        assert_eq!(
            delivery(&cli, "--cadence", false).unwrap(),
            Delivery::Unpaced
        );
        let refused = delivery(&cli, "--cadence", true).unwrap_err().to_string();
        assert!(refused.contains("strict"), "{refused}");
        assert!(is_strict(
            &parse_cadence(r#"{"backend":"strict"}"#).unwrap()
        ));
        assert!(!is_strict(&parse_cadence("{}").unwrap()));
        assert!(parse_cadence("human").is_err());
        assert!(parse_motion(r#"{"preset":"careful"}"#).is_ok());
        assert!(parse_motion("[]").is_err());
    }

    #[test]
    #[serial_test::serial(env)]
    fn the_pointer_is_remembered_per_plain_session_name_only() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: nextest runs each test in its own process, so nothing
        // else reads the environment concurrently; the metadata directory is
        // read through it.
        unsafe { std::env::set_var("AH_DESKTOP_SESSION_METADATA_DIR", dir.path()) };
        remember_pointer("d-0123456789ab", [12, 34]);
        assert_eq!(recall_pointer("d-0123456789ab"), Some([12, 34]));
        assert_eq!(recall_pointer("d-another"), None);
        remember_pointer("../escape", [1, 1]);
        assert!(pointer_file("../escape").is_none());
        assert!(!dir.path().join("escape.json").exists());
        // The directory is private to this user.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = dir.path().join("guiassert-ah");
            let mode = std::fs::metadata(&private).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        }
        forget_pointer("d-0123456789ab");
        assert_eq!(recall_pointer("d-0123456789ab"), None);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_pointer_directory_open_to_others_is_not_used() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: this test process's only environment mutation (nextest
        // runs each test in its own process).
        unsafe { std::env::set_var("AH_DESKTOP_SESSION_METADATA_DIR", dir.path()) };
        let shared = dir.path().join("guiassert-ah");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        remember_pointer("d-0123456789ab", [5, 6]);
        assert_eq!(recall_pointer("d-0123456789ab"), None);
        assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 0);
    }
}
