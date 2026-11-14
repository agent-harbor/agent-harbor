// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS screenshot and recording — Computer-Use **M3.d**.
//!
//! What runs where
//! ---------------
//! Capture on macOS needs *two* things at once, and M0.c Stage B measured both:
//! attribution to a code identity holding `kTCCServiceScreenCapture`, **and**
//! execution inside an Aqua session. Neither is sufficient alone — outside a
//! session ScreenCaptureKit does not refuse, it simply never calls back.
//!
//! On the managed executor image both are satisfied by the same mechanism the
//! rest of the isolated verbs use (see [`super::macos_isolated`]): the work runs
//! as a per-invocation LaunchAgent in `gui/<uid>` whose `ProgramArguments[0]` is
//! the signed bundle executable. TCC attributes a decision to the *responsible*
//! process, and a launchd job is its own; a child this module spawns inherits
//! that responsibility, which is why `screencapture(1)` — a binary with no grant
//! of its own — captures successfully here and is refused (`-3801`) when the
//! same command is run over SSH.
//!
//! Why `screencapture(1)` rather than a ScreenCaptureKit binding
//! -------------------------------------------------------------
//! It is Apple's own front-end to ScreenCaptureKit, it tracks the framework
//! across OS releases, and it is already present on every image. The historical
//! objection to it was a misreading, not a defect: M0.d read
//! `could not create image from display` as "this guest has no display", but
//! that CLI prints the same string for *any* failure to obtain a frame, a plain
//! TCC refusal included. The display was there all along. What this module must
//! not do is repeat that mistake in the other direction — so it never treats a
//! zero exit status as proof of a capture. Every path below re-reads the file it
//! just wrote and parses it.
//!
//! What "valid" means here
//! -----------------------
//! A capture is accepted only if the bytes on disk decode:
//!
//!   * a screenshot must carry a PNG signature and an `IHDR` with non-zero
//!     dimensions ([`png_dimensions`]);
//!   * a recording must be a parseable QuickTime/ISO-BMFF container whose
//!     `mvhd` yields a non-zero duration and whose first visual `tkhd` yields
//!     non-zero dimensions ([`quicktime_properties`]).
//!
//! That is deliberately stricter than "the file exists and is non-empty": a
//! truncated or zero-byte recording is exactly what a killed encoder leaves
//! behind, and it is the failure this milestone's test has to be able to tell
//! apart from success.
//!
//! The reported duration and dimensions are therefore **measured from the
//! container**, not echoed back from the request. `--duration 3` that produced
//! 0.4 s of video reports 0.4.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Apple's front-end to ScreenCaptureKit. Absolute on purpose: a `PATH` lookup
/// inside a launchd job is a different `PATH` from the caller's, and silently
/// resolving a different binary would move the capture off the audited path.
pub(crate) const SCREENCAPTURE: &str = "/usr/sbin/screencapture";

// ---------------------------------------------------------------------------
// Output paths
// ---------------------------------------------------------------------------

/// Resolve the output path for a capture that will be performed *inside* the
/// isolated session.
///
/// A dispatched job is a LaunchAgent: its working directory is `/`, not the
/// caller's, so a relative path means something different on each leg of the
/// dispatch and the caller would be told a filename that does not exist where
/// they are looking. Rather than guess, refuse.
pub(crate) fn dispatch_output_path(user: Option<&str>) -> Result<PathBuf> {
    let Some(path) = user else {
        bail!(
            "an isolated-session capture needs an explicit --output: the capture runs as a \
             LaunchAgent inside the guest session, whose working directory is / rather than \
             yours, so a generated relative filename would name a file nowhere in particular. \
             Pass an absolute path the executor account can write, e.g. \
             --output /var/tmp/agent-harbor/isolated/screenshot.png"
        );
    };
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        bail!(
            "--output must be absolute for an isolated-session capture (got '{}'): the capture \
             runs as a LaunchAgent whose working directory is / rather than yours",
            path.display()
        );
    }
    Ok(path)
}

/// The MIME type implied by a capture's extension.
///
/// `screencapture -v` writes a QuickTime movie; calling it `video/mp4` because
/// Linux happens to produce MP4 would put a wrong content type into the M1.c
/// manifest, which is the one place a consumer looks to decide how to decode.
pub(crate) fn video_mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        _ => "video/quicktime",
    }
}

// ---------------------------------------------------------------------------
// The argv, as pure functions
// ---------------------------------------------------------------------------

/// `screencapture` argv for a still capture.
///
/// `-x` suppresses the shutter sound (a capture must not be audible to whoever
/// is watching the guest), and `-t png` is spelled out rather than left to the
/// default so the manifest's `image/png` is a statement about what was asked
/// for, not a guess about a default that could change.
///
/// `region` is `(x, y, width, height)` in display pixels — the shape
/// `-R` takes, and the shape [`super::capture::parse_region`] produces.
pub(crate) fn still_argv(output: &Path, region: Option<(i64, i64, i64, i64)>) -> Vec<String> {
    let mut argv = vec!["-x".to_string(), "-t".to_string(), "png".to_string()];
    if let Some((x, y, w, h)) = region {
        // `-R` takes its value attached, not as a separate word.
        argv.push(format!("-R{x},{y},{w},{h}"));
    }
    argv.push(output.to_string_lossy().into_owned());
    argv
}

/// `screencapture` argv for a fixed-duration screen recording.
///
/// `-V` takes whole seconds attached to the flag. A sub-second request cannot be
/// expressed, so it is refused rather than silently rounded up to a recording
/// several times longer than the caller asked for.
pub(crate) fn video_argv(output: &Path, duration_secs: f64) -> Result<Vec<String>> {
    if !(duration_secs.is_finite() && duration_secs >= 1.0) {
        bail!(
            "macOS recording duration must be at least 1 second (got {duration_secs}): \
             `screencapture -V` counts in whole seconds and cannot express a shorter capture"
        );
    }
    let whole = duration_secs.round() as u64;
    Ok(vec![
        "-x".to_string(),
        "-v".to_string(),
        format!("-V{whole}"),
        output.to_string_lossy().into_owned(),
    ])
}

// ---------------------------------------------------------------------------
// Decoding what was written
// ---------------------------------------------------------------------------

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset + 8)?;
    Some(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// The pixel dimensions recorded in a PNG's `IHDR`.
///
/// Hand-rolled rather than pulled from an image crate because the point is to
/// *refuse* malformed input: a decoder that repairs what it can is the wrong
/// instrument for "did a real frame reach this file".
pub(crate) fn png_dimensions(bytes: &[u8]) -> Result<[u32; 2]> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
        bail!(
            "not a PNG: the file is {} bytes and does not start with the PNG signature",
            bytes.len()
        );
    }
    // The signature must be followed by the IHDR chunk: length (13), type, then
    // width and height.
    if bytes.get(12..16) != Some(b"IHDR") {
        bail!("not a PNG: no IHDR chunk follows the signature");
    }
    let width = be_u32(bytes, 16).context("PNG is truncated before IHDR width")?;
    let height = be_u32(bytes, 20).context("PNG is truncated before IHDR height")?;
    if width == 0 || height == 0 {
        bail!("PNG reports zero dimensions ({width}x{height})");
    }
    Ok([width, height])
}

/// What a recording turned out to be, read back out of its own container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VideoProperties {
    pub(crate) dimensions: [u32; 2],
    pub(crate) duration_secs: f64,
}

/// Walk the ISO-BMFF / QuickTime box list in `buf` and return the payload of the
/// first box of type `kind`.
///
/// Only the two header forms QuickTime actually emits are accepted — a 32-bit
/// size, or `1` followed by a 64-bit `largesize`. A `size` of 0 ("to end of
/// file") is honoured because a recording interrupted mid-write can carry one.
fn find_box<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut offset = 0usize;
    while offset + 8 <= buf.len() {
        let size = be_u32(buf, offset)? as u64;
        let box_type = buf.get(offset + 4..offset + 8)?;
        let (header, size) = if size == 1 {
            (16usize, be_u64(buf, offset + 8)?)
        } else if size == 0 {
            (8usize, (buf.len() - offset) as u64)
        } else {
            (8usize, size)
        };
        if size < header as u64 {
            return None; // A box smaller than its own header: give up rather than loop.
        }
        let end = offset.checked_add(size as usize)?.min(buf.len());
        let payload = buf.get(offset + header..end)?;
        if box_type == kind {
            return Some(payload);
        }
        offset = offset.checked_add(size as usize)?;
    }
    None
}

/// Like [`find_box`], but returns every match — `moov` holds one `trak` per
/// track and the first is not necessarily the visual one.
fn find_boxes<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Vec<&'a [u8]> {
    let mut found = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= buf.len() {
        let Some(size) = be_u32(buf, offset).map(u64::from) else {
            break;
        };
        let Some(box_type) = buf.get(offset + 4..offset + 8) else {
            break;
        };
        let (header, size) = if size == 1 {
            match be_u64(buf, offset + 8) {
                Some(s) => (16usize, s),
                None => break,
            }
        } else if size == 0 {
            (8usize, (buf.len() - offset) as u64)
        } else {
            (8usize, size)
        };
        if size < header as u64 {
            break;
        }
        let end = match offset.checked_add(size as usize) {
            Some(e) => e.min(buf.len()),
            None => break,
        };
        if let Some(payload) = buf.get(offset + header..end) {
            if box_type == kind {
                found.push(payload);
            }
        }
        match offset.checked_add(size as usize) {
            Some(next) if next > offset => offset = next,
            _ => break,
        }
    }
    found
}

/// `mvhd` → (timescale, duration in timescale units).
fn movie_header_duration(mvhd: &[u8]) -> Option<f64> {
    let version = *mvhd.first()?;
    let (timescale, duration) = if version == 1 {
        (be_u32(mvhd, 20)?, be_u64(mvhd, 24)? as f64)
    } else {
        (be_u32(mvhd, 12)?, be_u32(mvhd, 16)? as f64)
    };
    if timescale == 0 {
        return None;
    }
    Some(duration / f64::from(timescale))
}

/// `tkhd` → the track's presentation dimensions, as 16.16 fixed point.
///
/// Layout after the 4 version/flags bytes:
/// v0 — creation(4) modification(4) track_ID(4) reserved(4) duration(4) = 20;
/// v1 — creation(8) modification(8) track_ID(4) reserved(4) duration(8) = 32;
/// then reserved(8) layer(2) alternate_group(2) volume(2) reserved(2) = 16,
/// then the 36-byte matrix, then width(4) height(4).
fn track_header_dimensions(tkhd: &[u8]) -> Option<[u32; 2]> {
    let version = *tkhd.first()?;
    let variable = if version == 1 { 32 } else { 20 };
    let width_offset = 4 + variable + 16 + 36;
    let width = be_u32(tkhd, width_offset)? >> 16;
    let height = be_u32(tkhd, width_offset + 4)? >> 16;
    (width > 0 && height > 0).then_some([width, height])
}

/// Read a recording's real duration and dimensions out of the bytes it wrote.
///
/// This is the check that separates "the encoder ran" from "the encoder produced
/// a movie". `screencapture` exits 0 having written a header-only file if it is
/// stopped early, and a caller that trusted the exit status would report a
/// three-second recording that plays for none.
pub(crate) fn quicktime_properties(bytes: &[u8]) -> Result<VideoProperties> {
    if bytes.len() < 16 {
        bail!(
            "not a movie: the file is {} bytes, too short to hold a single box",
            bytes.len()
        );
    }
    if find_box(bytes, b"ftyp").is_none() && find_box(bytes, b"moov").is_none() {
        bail!(
            "not a QuickTime/ISO-BMFF movie: no ftyp or moov box in {} bytes",
            bytes.len()
        );
    }
    let moov = find_box(bytes, b"moov").ok_or_else(|| {
        anyhow::anyhow!(
            "the recording has no moov box ({} bytes): this is what a capture that was killed \
             before it could finalise leaves behind",
            bytes.len()
        )
    })?;
    let mvhd = find_box(moov, b"mvhd").context("the recording's moov box has no mvhd")?;
    let duration_secs =
        movie_header_duration(mvhd).context("the recording's mvhd carries no usable duration")?;
    // Spelled positively (rather than `!(duration > 0.0)`) because a negated
    // comparison on a partially ordered type hides how NaN is handled, and NaN
    // is not hypothetical here: it is what a zero timescale would produce if
    // `movie_header_duration` did not reject that first.
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        bail!("the recording's mvhd reports a duration of {duration_secs} seconds");
    }

    let dimensions = find_boxes(moov, b"trak")
        .into_iter()
        .filter_map(|trak| find_box(trak, b"tkhd"))
        .find_map(track_header_dimensions)
        .context("the recording has no track with non-zero presentation dimensions")?;

    Ok(VideoProperties {
        dimensions,
        duration_secs,
    })
}

// ---------------------------------------------------------------------------
// Why a capture cannot work — Design-First Product Development M3
// ---------------------------------------------------------------------------
//
// Pure, and therefore compiled and asserted on every platform's CI: the
// capture pass's macOS arm must refuse to run where no frame can be had, and
// must name the reason when `screencapture` fails, and both decisions are
// functions of strings the OS hands back.

/// The caveat every `screencapture` failure carries, because the tool prints
/// one message for two different causes.
pub(crate) const SCREENCAPTURE_AMBIGUITY_NOTE: &str = "Note that `could not create image from \
     display` is printed for ANY failure to obtain a frame, a TCC refusal included — it does not \
     mean the guest has no display.";

/// Decide whether a still can be captured from this process before the pass
/// takes a single step.
///
/// macOS has no headless capture: ScreenCaptureKit needs an Aqua (GUI)
/// session, and outside one it does not refuse — it never calls back (see
/// the module docs) — so asking first is what turns a hang into a reason.
/// Two things satisfy it:
///
/// * an isolated executor session the capture is dispatched into
///   (`isolated_route`), whose LaunchAgent runs in `gui/<uid>`; or
/// * this process already being in one, which `launchctl managername` reports
///   as `Aqua`. Over SSH it reports `Background`; a daemon sees `System`; a
///   machine at its login window reports `LoginWindow`, which has a display
///   and no user session to capture.
///
/// `launchctl_manager` is `None` when `launchctl` could not be asked.
pub(crate) fn gui_session_verdict(
    isolated_route: bool,
    launchctl_manager: Option<&str>,
) -> Result<(), super::capture::CaptureUnavailable> {
    if isolated_route {
        return Ok(());
    }
    match launchctl_manager.map(str::trim) {
        Some("Aqua") => Ok(()),
        Some(other) => Err(super::capture::CaptureUnavailable::NoGuiSession {
            detail: format!(
                "this process runs in launchd's '{other}' session, not in an Aqua (GUI) session"
            ),
        }),
        None => Err(super::capture::CaptureUnavailable::NoGuiSession {
            detail: "`launchctl managername` could not say which launchd session this process \
                     runs in, so there is no evidence of an Aqua (GUI) session"
                .to_string(),
        }),
    }
}

/// Name the reason behind a failed `screencapture` still, from the error the
/// capture produced (which carries the tool's stderr), or `None` when the
/// failure is not one of the known capture refusals.
///
/// `-3801` is ScreenCaptureKit's `SCStreamErrorUserDeclined`, the TCC
/// refusal; the explicit refusal wordings are the same decision spelled out.
/// `could not create image from display` is printed for *any* failure to
/// obtain a frame, the TCC refusal included (see the module docs), so it is
/// reported as exactly that ambiguity rather than guessed into one of the two.
pub(crate) fn classify_still_failure(message: &str) -> Option<super::capture::CaptureUnavailable> {
    // Our own failure message quotes the ambiguous wording in its note; only
    // what the tool itself said may decide the reason.
    let message = message.replace(SCREENCAPTURE_AMBIGUITY_NOTE, "");
    let lower = message.to_ascii_lowercase();
    let detail = || message.trim().lines().last().unwrap_or_default().trim().to_string();
    if lower.contains("-3801")
        || lower.contains("declined tcc")
        || lower.contains("not authorized to capture")
        || lower.contains("screen recording permission")
    {
        return Some(super::capture::CaptureUnavailable::ScreenRecordingDenied {
            detail: detail(),
        });
    }
    if lower.contains("could not create image from display") {
        return Some(super::capture::CaptureUnavailable::NoFrameObtained { detail: detail() });
    }
    None
}

// ---------------------------------------------------------------------------
// Running the capture
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn run_screencapture(argv: &[String], what: &str) -> Result<()> {
    use ah_process_output::ReliableOutput;
    let output = std::process::Command::new(SCREENCAPTURE)
        .args(argv)
        .reliable_output()
        .with_context(|| format!("run {SCREENCAPTURE} {}", argv.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        bail!(
            "{SCREENCAPTURE} {} failed while capturing {what} ({}){}. {SCREENCAPTURE_AMBIGUITY_NOTE}",
            argv.join(" "),
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            },
        );
    }
    Ok(())
}

/// Capture a still into `output` and return its measured dimensions.
#[cfg(target_os = "macos")]
pub(crate) fn capture_still(
    output: &Path,
    region: Option<(i64, i64, i64, i64)>,
) -> Result<[u32; 2]> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }
    let _ = std::fs::remove_file(output);
    run_screencapture(&still_argv(output, region), "a screenshot")?;
    let bytes = std::fs::read(output).with_context(|| {
        format!(
            "{SCREENCAPTURE} exited 0 but wrote no file at {}",
            output.display()
        )
    })?;
    png_dimensions(&bytes)
        .with_context(|| format!("the screenshot at {} does not decode", output.display()))
}

/// Record the screen for `duration_secs` into `output` and return what the
/// resulting container actually says it is.
#[cfg(target_os = "macos")]
pub(crate) fn capture_video(output: &Path, duration_secs: f64) -> Result<VideoProperties> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }
    let _ = std::fs::remove_file(output);
    run_screencapture(&video_argv(output, duration_secs)?, "a recording")?;
    let bytes = std::fs::read(output).with_context(|| {
        format!(
            "{SCREENCAPTURE} exited 0 but wrote no file at {}",
            output.display()
        )
    })?;
    quicktime_properties(&bytes)
        .with_context(|| format!("the recording at {} is not a valid movie", output.display()))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// Everything exercised here is a pure function over bytes or paths. Nothing in
// this module's test set captures anything: a unit test that took a screenshot
// would be taking it of whoever ran `cargo test`.

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1x1 PNG — the same bytes the Linux mock path writes.
    const PNG_1X1: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 15, 4, 0, 9,
        251, 3, 253, 167, 166, 48, 98, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = PNG_1X1.to_vec();
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        bytes
    }

    #[test]
    #[serial_test::parallel(env)]
    fn png_dimensions_are_read_from_ihdr() {
        assert_eq!(png_dimensions(PNG_1X1).unwrap(), [1, 1]);
        assert_eq!(
            png_dimensions(&png_with_dimensions(1024, 768)).unwrap(),
            [1024, 768]
        );
    }

    /// The anti-vacuity control for the screenshot half: the three things a
    /// failed capture leaves behind must all be refused, because "the file
    /// exists" is what a test that measures nothing would accept.
    #[test]
    #[serial_test::parallel(env)]
    fn a_screenshot_that_is_not_a_png_is_refused() {
        // Zero bytes — what a capture that never produced a frame leaves.
        let err = png_dimensions(&[]).unwrap_err().to_string();
        assert!(
            err.contains("does not start with the PNG signature"),
            "{err}"
        );

        // Truncated after the signature — a capture killed mid-write.
        let err = png_dimensions(&PNG_1X1[..10]).unwrap_err().to_string();
        assert!(err.contains("no IHDR chunk"), "{err}");

        // Truncated inside IHDR itself.
        let err = png_dimensions(&PNG_1X1[..18]).unwrap_err().to_string();
        assert!(err.contains("truncated"), "{err}");

        // A well-formed header claiming an empty image.
        let err = png_dimensions(&png_with_dimensions(0, 768)).unwrap_err().to_string();
        assert!(err.contains("zero dimensions"), "{err}");

        // Right size, wrong format: a JPEG renamed to .png.
        let err = png_dimensions(&[0xff, 0xd8, 0xff, 0xe0, 0, 16, b'J', b'F', b'I', b'F', 0, 0])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a PNG"), "{err}");
    }

    // --- movie containers ---------------------------------------------------

    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut payload = vec![0u8; 4]; // version 0 + flags
        payload.extend_from_slice(&0u32.to_be_bytes()); // creation
        payload.extend_from_slice(&0u32.to_be_bytes()); // modification
        payload.extend_from_slice(&timescale.to_be_bytes());
        payload.extend_from_slice(&duration.to_be_bytes());
        payload.extend_from_slice(&[0u8; 80]); // rate, volume, matrix, ...
        iso_box(b"mvhd", &payload)
    }

    fn tkhd_v0(width: u32, height: u32) -> Vec<u8> {
        let mut payload = vec![0u8; 4]; // version 0 + flags
        payload.extend_from_slice(&[0u8; 20]); // creation..duration
        payload.extend_from_slice(&[0u8; 16]); // reserved, layer, group, volume
        payload.extend_from_slice(&[0u8; 36]); // matrix
        payload.extend_from_slice(&(width << 16).to_be_bytes());
        payload.extend_from_slice(&(height << 16).to_be_bytes());
        iso_box(b"tkhd", &payload)
    }

    /// A movie shaped the way `screencapture -v` writes one: an `ftyp`, then a
    /// `moov` holding an `mvhd` and one or more `trak`s.
    fn movie(timescale: u32, duration: u32, tracks: &[(u32, u32)]) -> Vec<u8> {
        let mut moov = mvhd_v0(timescale, duration);
        for (width, height) in tracks {
            moov.extend_from_slice(&iso_box(b"trak", &tkhd_v0(*width, *height)));
        }
        let mut out = iso_box(b"ftyp", b"qt  \0\0\x02\0qt  ");
        out.extend_from_slice(&iso_box(b"mdat", &[0u8; 64]));
        out.extend_from_slice(&iso_box(b"moov", &moov));
        out
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_recordings_duration_and_size_are_read_from_its_container() {
        let props = quicktime_properties(&movie(600, 1800, &[(1024, 768)])).unwrap();
        assert_eq!(props.dimensions, [1024, 768]);
        assert!(
            (props.duration_secs - 3.0).abs() < 1e-9,
            "{}",
            props.duration_secs
        );
    }

    /// `screencapture` writes the audio track first when `-g` is in play, and a
    /// reader that took the first `trak` it found would report a soundtrack's
    /// zero dimensions as the video's.
    #[test]
    #[serial_test::parallel(env)]
    fn the_first_track_without_dimensions_is_skipped() {
        let props = quicktime_properties(&movie(600, 600, &[(0, 0), (1920, 1080)])).unwrap();
        assert_eq!(props.dimensions, [1920, 1080]);
    }

    /// The anti-vacuity control for the recording half. Each of these is a file
    /// that exists, is non-empty for all but the first, and must still not pass.
    #[test]
    #[serial_test::parallel(env)]
    fn a_recording_that_does_not_decode_is_refused() {
        // Zero bytes.
        let err = quicktime_properties(&[]).unwrap_err().to_string();
        assert!(err.contains("too short"), "{err}");

        // Non-empty but not a movie at all.
        let err = quicktime_properties(b"this is not a movie, it is a sentence")
            .unwrap_err()
            .to_string();
        assert!(err.contains("no ftyp or moov box"), "{err}");

        // Truncated before the moov: exactly what a killed encoder leaves —
        // header and media data written, index never finalised. Built as a real
        // prefix of the good movie so the control cannot drift away from it.
        let full = movie(600, 1800, &[(1024, 768)]);
        let moov_offset = full
            .windows(4)
            .position(|w| w == b"moov")
            .expect("the fixture movie must contain a moov box")
            - 4;
        let truncated = &full[..moov_offset];
        assert!(
            !truncated.is_empty() && truncated.len() < full.len(),
            "the truncation control must be a real prefix"
        );
        let err = quicktime_properties(truncated).unwrap_err().to_string();
        assert!(err.contains("no moov box"), "{err}");

        // A finalised container that plays for no time at all.
        let err = quicktime_properties(&movie(600, 0, &[(1024, 768)])).unwrap_err().to_string();
        assert!(err.contains("duration of 0"), "{err}");

        // A movie with only a zero-dimension track.
        let err = quicktime_properties(&movie(600, 600, &[(0, 0)])).unwrap_err().to_string();
        assert!(err.contains("non-zero presentation dimensions"), "{err}");
    }

    // --- argv ---------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn still_argv_spells_the_flags_screencapture_expects() {
        assert_eq!(
            still_argv(Path::new("/var/tmp/shot.png"), None),
            vec!["-x", "-t", "png", "/var/tmp/shot.png"]
        );
        // `-R` takes its value attached; a separate word is parsed as a
        // filename and the capture silently covers the whole screen.
        assert_eq!(
            still_argv(Path::new("/var/tmp/shot.png"), Some((10, 20, 100, 200))),
            vec!["-x", "-t", "png", "-R10,20,100,200", "/var/tmp/shot.png"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn video_argv_attaches_whole_seconds_to_capital_v() {
        assert_eq!(
            video_argv(Path::new("/var/tmp/clip.mov"), 3.0).unwrap(),
            vec!["-x", "-v", "-V3", "/var/tmp/clip.mov"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_sub_second_recording_is_refused_rather_than_rounded() {
        // Rounding 0.4 up to 1 would hand the caller two and a half times the
        // recording they asked for and call it success.
        for duration in [0.0, 0.4, -3.0, f64::NAN] {
            let err = video_argv(Path::new("/var/tmp/clip.mov"), duration).unwrap_err().to_string();
            assert!(err.contains("at least 1 second"), "{duration}: {err}");
        }
    }

    // --- output paths -------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn a_dispatched_capture_requires_an_absolute_output() {
        let err = dispatch_output_path(None).unwrap_err().to_string();
        assert!(err.contains("needs an explicit --output"), "{err}");

        let err = dispatch_output_path(Some("shot.png")).unwrap_err().to_string();
        assert!(err.contains("must be absolute"), "{err}");

        // Absolute on the platform the check runs on (a rooted Unix path is
        // not absolute on Windows).
        let absolute = ah_test_paths::platform_absolute("/var/tmp/agent-harbor/isolated/shot.png");
        assert_eq!(
            dispatch_output_path(Some(&absolute)).unwrap(),
            PathBuf::from(&absolute)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_quicktime_capture_is_not_labelled_as_mp4() {
        assert_eq!(video_mime_for(Path::new("/x/clip.mov")), "video/quicktime");
        assert_eq!(video_mime_for(Path::new("/x/clip.MOV")), "video/quicktime");
        assert_eq!(video_mime_for(Path::new("/x/clip.mp4")), "video/mp4");
    }

    /// The macOS arm of the capture pass refuses to run where no frame can be
    /// had, and names the reason when `screencapture` fails, without a Mac.
    ///
    /// Both decisions are functions of strings macOS hands back —
    /// `launchctl managername` and the capture tool's stderr — so they are
    /// asserted here on every platform. The rows are the ones the Computer-Use
    /// M0.c/M3.d investigations met: an SSH caller (`Background`), a daemon
    /// (`System`), a machine at its login window (`LoginWindow`), the TCC
    /// refusal (`-3801`), and the one message `screencapture` prints for both
    /// a refusal and a missing session. Our own failure message quotes that
    /// message in its caveat, and the caveat alone must not classify a
    /// failure as anything. Fails if the macOS pass would hang outside a GUI
    /// session or report a refusal as a generic failure.
    ///
    /// @tag ah-cli
    /// @tag computer-use
    /// @spec specs/Computer-Use/Skills/Desktop-Automation.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_macos_capture_unavailability_is_named_before_and_after_capture() {
        use super::super::capture::CaptureUnavailable;

        // Preflight: an isolated route or an Aqua session can capture.
        assert_eq!(gui_session_verdict(true, None), Ok(()));
        assert_eq!(gui_session_verdict(true, Some("Background")), Ok(()));
        assert_eq!(gui_session_verdict(false, Some("Aqua\n")), Ok(()));
        for manager in ["Background", "System", "LoginWindow"] {
            let refusal = gui_session_verdict(false, Some(manager)).unwrap_err();
            assert_eq!(refusal.code(), "no-gui-session");
            let message = refusal.to_string();
            assert!(
                message.contains(manager) && message.contains("no headless capture"),
                "{message}"
            );
        }
        assert_eq!(
            gui_session_verdict(false, None).unwrap_err().code(),
            "no-gui-session"
        );

        // After a failed capture: the reason in what the tool said.
        let composed = |stderr: &str| {
            format!(
                "{SCREENCAPTURE} -x -t png /tmp/a.png failed while capturing a screenshot \
                 (exit status: 1): {stderr}. {SCREENCAPTURE_AMBIGUITY_NOTE}"
            )
        };
        assert!(matches!(
            classify_still_failure(&composed("Error -3801: The user declined TCCs")),
            Some(CaptureUnavailable::ScreenRecordingDenied { .. })
        ));
        assert!(matches!(
            classify_still_failure(&composed("could not create image from display")),
            Some(CaptureUnavailable::NoFrameObtained { .. })
        ));
        assert_eq!(
            classify_still_failure(&composed("No such file or directory")),
            None,
            "the caveat quoting the ambiguous message must not classify every failure"
        );
        assert_eq!(classify_still_failure(""), None);
        let no_frame = classify_still_failure("could not create image from display").unwrap();
        assert!(no_frame.to_string().contains("TCC") && no_frame.to_string().contains("Aqua"));
    }
}
