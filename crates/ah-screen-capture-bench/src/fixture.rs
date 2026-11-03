// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **fixture session**: a scripted hour of desktop activity, expanded
//! into a concrete, deterministic timeline of events that the fixture app
//! (`crates/ah-screen-capture-bench/fixtures/activity_app.py`) replays inside the agent
//! desktop session.
//!
//! Comparability is the point. Every pipeline, on every platform, is measured
//! against the same events at the same offsets: the script
//! (`crates/ah-screen-capture-bench/fixtures/activity-hour.json`) is versioned in the
//! repository, the expansion uses only integer arithmetic and a seeded
//! SplitMix64 generator, and the timeline's SHA-256 is part of every report,
//! so two reports with different digests are visibly not comparable.
//!
//! # Shortened runs
//!
//! A run shorter than the script (`--duration 2m`, for tests and CI) keeps the
//! script's **mix**: every phase is shortened by the same factor, while the
//! event *rates* inside a phase (words per minute, seconds between scrolls)
//! stay as scripted, so a minute of typing is still a minute of typing. The
//! report extrapolates such a run to an hour linearly (see `report.rs`).
//!
//! All text is generated from an invented vocabulary; nothing here comes
//! from a real document, account or conversation.

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The script format this module reads.
pub const SCRIPT_FORMAT: &str = "ah-screen-capture-bench/activity/1";

/// The timeline format the fixture app replays (one JSON object per line).
pub const TIMELINE_FORMAT: &str = "ah-screen-capture-bench/timeline/1";

/// The script checked into the repository, embedded so the benchmark and its
/// tests always replay the same hour, wherever the binary runs.
pub const HOUR_SCRIPT_JSON: &str = include_str!("../fixtures/activity-hour.json");

/// What can be wrong with a script.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error("activity script is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("activity script format {found:?}, expected {SCRIPT_FORMAT:?}")]
    Format { found: String },
    #[error("activity script is invalid: {0}")]
    Invalid(String),
}

/// The display the script was written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySize {
    pub width: u32,
    pub height: u32,
}

/// One phase of scripted activity. Rates are in seconds of wall time and are
/// never scaled; only a phase's duration is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Phase {
    /// Typing prose into a fresh document in the editor.
    Editing {
        duration_s: u64,
        words_per_minute: u64,
    },
    /// Reading a long document, scrolling at irregular intervals.
    Reading {
        duration_s: u64,
        scroll_every_s: [u64; 2],
    },
    /// A chat channel receiving messages.
    Chat {
        duration_s: u64,
        message_every_s: [u64; 2],
    },
    /// Switching between the editor, the reader and the chat.
    Switching {
        duration_s: u64,
        switch_every_s: [u64; 2],
    },
    /// Modal dialogs opening and closing over the editor.
    Dialogs {
        duration_s: u64,
        dialog_every_s: [u64; 2],
        dialog_open_s: u64,
    },
    /// An animated, inaccessible surface (a video playing): pixels change
    /// continuously while the accessibility tree does not.
    Media { duration_s: u64 },
    /// Nothing changes on screen.
    Idle { duration_s: u64 },
}

impl Phase {
    pub fn duration_s(&self) -> u64 {
        match self {
            Self::Editing { duration_s, .. }
            | Self::Reading { duration_s, .. }
            | Self::Chat { duration_s, .. }
            | Self::Switching { duration_s, .. }
            | Self::Dialogs { duration_s, .. }
            | Self::Media { duration_s }
            | Self::Idle { duration_s } => *duration_s,
        }
    }

    /// The kebab-case kind, as the script spells it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Editing { .. } => "editing",
            Self::Reading { .. } => "reading",
            Self::Chat { .. } => "chat",
            Self::Switching { .. } => "switching",
            Self::Dialogs { .. } => "dialogs",
            Self::Media { .. } => "media",
            Self::Idle { .. } => "idle",
        }
    }
}

/// A scripted session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityScript {
    pub format: String,
    pub name: String,
    pub seed: u64,
    pub duration_s: u64,
    pub display: DisplaySize,
    pub phases: Vec<Phase>,
}

impl ActivityScript {
    /// Parse and validate a script.
    pub fn parse(json: &str) -> Result<Self, FixtureError> {
        let script: Self = serde_json::from_str(json)?;
        script.validate()?;
        Ok(script)
    }

    /// The hour checked into the repository.
    pub fn hour() -> Result<Self, FixtureError> {
        Self::parse(HOUR_SCRIPT_JSON)
    }

    fn validate(&self) -> Result<(), FixtureError> {
        if self.format != SCRIPT_FORMAT {
            return Err(FixtureError::Format {
                found: self.format.clone(),
            });
        }
        let invalid = |msg: String| Err(FixtureError::Invalid(msg));
        if self.phases.is_empty() {
            return invalid("no phases".into());
        }
        if self.display.width == 0 || self.display.height == 0 {
            return invalid("display has no pixels".into());
        }
        let total: u64 = self.phases.iter().map(Phase::duration_s).sum();
        if total != self.duration_s {
            return invalid(format!(
                "phases last {total} s but the script says {} s",
                self.duration_s
            ));
        }
        for (i, phase) in self.phases.iter().enumerate() {
            if phase.duration_s() == 0 {
                return invalid(format!("phase {i} ({}) lasts 0 s", phase.kind()));
            }
            let range_ok = |r: &[u64; 2]| r[0] > 0 && r[0] <= r[1];
            let ok = match phase {
                Phase::Editing {
                    words_per_minute, ..
                } => (1..=600).contains(words_per_minute),
                Phase::Reading { scroll_every_s, .. } => range_ok(scroll_every_s),
                Phase::Chat {
                    message_every_s, ..
                } => range_ok(message_every_s),
                Phase::Switching { switch_every_s, .. } => range_ok(switch_every_s),
                Phase::Dialogs {
                    dialog_every_s,
                    dialog_open_s,
                    ..
                } => range_ok(dialog_every_s) && *dialog_open_s > 0,
                Phase::Media { .. } | Phase::Idle { .. } => true,
            };
            if !ok {
                return invalid(format!("phase {i} ({}) has an invalid rate", phase.kind()));
            }
        }
        Ok(())
    }
}

/// A page of the fixture app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Page {
    Editor,
    Reader,
    Chat,
    Media,
}

/// One thing the fixture app does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Action {
    /// Show a page (the window title follows it).
    Page { page: Page },
    /// Replace the editor's content with an empty document of this title.
    NewDocument { title: String },
    /// Append text to the editor (one word and its separator).
    Type { text: String },
    /// Replace the reader's document.
    Document {
        title: String,
        paragraphs: Vec<String>,
    },
    /// Scroll the reader to this fraction of its height, in thousandths.
    Scroll { permille: u32 },
    /// Append a message to the chat.
    Chat { author: String, text: String },
    /// Start or stop the animated surface.
    Media { playing: bool },
    /// Open a modal dialog with this text, or close the open one.
    Dialog { open: bool, text: String },
    /// The end of the session: the app records its replay summary.
    End,
}

/// An action at an offset from the replay's start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub t_ms: u64,
    #[serde(flatten)]
    pub action: Action,
}

/// The expanded, concrete session.
#[derive(Debug, Clone, PartialEq)]
pub struct Timeline {
    pub script_name: String,
    pub duration_ms: u64,
    pub display: DisplaySize,
    pub events: Vec<TimelineEvent>,
    /// Per phase: kind, start and length in ms (for the report).
    pub phases: Vec<(String, u64, u64)>,
}

/// The header line of a timeline file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineHeader {
    pub format: String,
    pub script: String,
    pub duration_ms: u64,
    pub display: DisplaySize,
    pub events: usize,
}

impl Timeline {
    /// The timeline as the fixture app reads it: a header line, then one
    /// event per line, in time order. Byte-identical for identical inputs.
    pub fn to_jsonl(&self) -> String {
        let header = TimelineHeader {
            format: TIMELINE_FORMAT.to_string(),
            script: self.script_name.clone(),
            duration_ms: self.duration_ms,
            display: self.display,
            events: self.events.len(),
        };
        let mut out = serde_json::to_string(&header).expect("header serializes");
        out.push('\n');
        for event in &self.events {
            out.push_str(&serde_json::to_string(event).expect("event serializes"));
            out.push('\n');
        }
        out
    }

    /// SHA-256 of [`Self::to_jsonl`], hex: the identity of the replayed
    /// session in every report.
    pub fn digest(&self) -> String {
        hex::encode(Sha256::digest(self.to_jsonl().as_bytes()))
    }

    /// Number of events per op name (for the report and tests).
    pub fn op_counts(&self) -> std::collections::BTreeMap<&'static str, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for event in &self.events {
            *counts.entry(op_name(&event.action)).or_insert(0) += 1;
        }
        counts
    }
}

/// The op tag of an action, as serialized.
pub fn op_name(action: &Action) -> &'static str {
    match action {
        Action::Page { .. } => "page",
        Action::NewDocument { .. } => "new-document",
        Action::Type { .. } => "type",
        Action::Document { .. } => "document",
        Action::Scroll { .. } => "scroll",
        Action::Chat { .. } => "chat",
        Action::Media { .. } => "media",
        Action::Dialog { .. } => "dialog",
        Action::End => "end",
    }
}

/// SplitMix64: a tiny deterministic generator, identical on every platform.
/// <https://prng.di.unimi.it/splitmix64.c>
#[derive(Debug, Clone)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..bound` (`bound > 0`). The modulo bias is irrelevant at
    /// these bounds and keeps the sequence trivially portable.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound.max(1)
    }

    /// Uniform in `lo..=hi`.
    pub fn between(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
}

/// Invented vocabulary for every generated text.
const WORDS: &[&str] = &[
    "harbor", "lantern", "meadow", "copper", "signal", "orchard", "ribbon", "summit", "vessel",
    "willow", "anchor", "basalt", "cobalt", "delta", "ember", "fjord", "garnet", "hollow", "inlet",
    "juniper", "kelp", "lagoon", "marble", "nectar", "onyx", "pebble", "quarry", "reef", "saffron",
    "tundra", "umber", "valley", "walnut", "yarrow", "zephyr", "the", "a", "of", "and", "to", "in",
    "for", "with", "on", "by", "draft", "review", "plan", "note", "build", "measure", "compare",
    "record", "frame", "window", "screen", "text", "change", "state", "budget", "archive", "index",
    "sample", "report", "result", "cost", "hour", "minute", "second", "byte", "pixel", "tile",
    "agent", "session", "desktop", "capture", "keyframe", "diff", "video", "tree", "label",
    "button", "field", "list", "page", "scroll", "dialog", "status", "ready", "quiet", "busy",
    "bright", "steady", "rapid", "careful", "simple", "small", "large", "early", "late", "next",
];

/// Invented chat participants.
const AUTHORS: &[&str] = &["Avery", "Rowan", "Quinn", "Sage", "Emery", "Linden"];

fn word(rng: &mut SplitMix64) -> &'static str {
    WORDS[rng.below(WORDS.len() as u64) as usize]
}

fn sentence(rng: &mut SplitMix64, lo: u64, hi: u64) -> String {
    let n = rng.between(lo, hi);
    let mut words: Vec<&str> = (0..n).map(|_| word(rng)).collect();
    let mut out = String::new();
    if let Some(first) = words.first_mut() {
        let mut chars = first.chars();
        if let Some(c) = chars.next() {
            out.extend(c.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    for w in words.iter().skip(1) {
        out.push(' ');
        out.push_str(w);
    }
    out.push('.');
    out
}

fn push(events: &mut Vec<TimelineEvent>, t_ms: u64, action: Action) {
    events.push(TimelineEvent { t_ms, action });
}

/// Show `page` unless it is already showing.
fn show(events: &mut Vec<TimelineEvent>, current: &mut Option<Page>, t_ms: u64, page: Page) {
    if *current != Some(page) {
        *current = Some(page);
        push(events, t_ms, Action::Page { page });
    }
}

/// The scaled length of every phase for a run of `duration_ms`, in integer
/// ms, the last phase absorbing the rounding so the lengths sum exactly to
/// `duration_ms`.
pub fn scaled_phase_lengths(script: &ActivityScript, duration_ms: u64) -> Vec<u64> {
    let script_ms = u128::from(script.duration_s) * 1000;
    let mut lengths: Vec<u64> = script
        .phases
        .iter()
        .map(|p| (u128::from(p.duration_s()) * 1000 * u128::from(duration_ms) / script_ms) as u64)
        .collect();
    let assigned: u64 = lengths.iter().sum();
    if let Some(last) = lengths.last_mut() {
        *last += duration_ms - assigned;
    }
    lengths
}

/// Expand `script` into the timeline of a run lasting `duration_ms`.
///
/// Deterministic: the same script and duration always give the same events
/// (and so the same [`Timeline::digest`]).
pub fn expand(script: &ActivityScript, duration_ms: u64) -> Timeline {
    let mut rng = SplitMix64::new(script.seed);
    let mut events = Vec::new();
    let mut phases = Vec::new();
    let mut start = 0u64;
    let mut documents = 0u32;
    let mut current_page: Option<Page> = None;

    for (phase, len) in script.phases.iter().zip(scaled_phase_lengths(script, duration_ms)) {
        let end = start + len;
        phases.push((phase.kind().to_string(), start, len));
        match phase {
            Phase::Editing {
                words_per_minute, ..
            } => {
                show(&mut events, &mut current_page, start, Page::Editor);
                documents += 1;
                push(
                    &mut events,
                    start,
                    Action::NewDocument {
                        title: format!("draft-{documents}.txt"),
                    },
                );
                // One word per event at the scripted rate, jittered ±30 %, a
                // line break roughly every dozen words.
                let base = 60_000 / *words_per_minute;
                let mut t = start + base;
                let mut in_line = 0u64;
                while t < end {
                    in_line += 1;
                    let separator = if in_line >= rng.between(9, 15) {
                        in_line = 0;
                        "\n"
                    } else {
                        " "
                    };
                    let text = format!("{}{separator}", word(&mut rng));
                    push(&mut events, t, Action::Type { text });
                    t += base * 7 / 10 + rng.below(base * 6 / 10 + 1);
                }
            }
            Phase::Reading { scroll_every_s, .. } => {
                show(&mut events, &mut current_page, start, Page::Reader);
                documents += 1;
                let paragraphs = (0..60).map(|_| sentence(&mut rng, 20, 45)).collect();
                push(
                    &mut events,
                    start,
                    Action::Document {
                        title: format!("notes-{documents}.md"),
                        paragraphs,
                    },
                );
                // Reading moves forward, with an occasional look back.
                let mut permille = 0u32;
                let mut t = start + rng.between(scroll_every_s[0], scroll_every_s[1]) * 1000;
                while t < end {
                    permille = if rng.below(5) == 0 {
                        permille.saturating_sub(rng.between(20, 80) as u32)
                    } else {
                        (permille + rng.between(15, 60) as u32).min(1000)
                    };
                    push(&mut events, t, Action::Scroll { permille });
                    t += rng.between(scroll_every_s[0], scroll_every_s[1]) * 1000;
                }
            }
            Phase::Chat {
                message_every_s, ..
            } => {
                show(&mut events, &mut current_page, start, Page::Chat);
                let mut t = start + rng.between(message_every_s[0], message_every_s[1]) * 1000;
                while t < end {
                    let author = AUTHORS[rng.below(AUTHORS.len() as u64) as usize].to_string();
                    let text = sentence(&mut rng, 4, 16);
                    push(&mut events, t, Action::Chat { author, text });
                    t += rng.between(message_every_s[0], message_every_s[1]) * 1000;
                }
            }
            Phase::Switching { switch_every_s, .. } => {
                let pages = [Page::Editor, Page::Reader, Page::Chat];
                let mut t = start;
                while t < end {
                    // Always a different page than the one showing.
                    let mut page = pages[rng.below(3) as usize];
                    if Some(page) == current_page {
                        page = pages[(pages.iter().position(|p| *p == page).unwrap_or(0) + 1) % 3];
                    }
                    show(&mut events, &mut current_page, t, page);
                    t += rng.between(switch_every_s[0], switch_every_s[1]) * 1000;
                }
            }
            Phase::Dialogs {
                dialog_every_s,
                dialog_open_s,
                ..
            } => {
                show(&mut events, &mut current_page, start, Page::Editor);
                let mut t = start + rng.between(dialog_every_s[0], dialog_every_s[1]) * 1000;
                while t < end {
                    let text = sentence(&mut rng, 5, 12);
                    push(&mut events, t, Action::Dialog { open: true, text });
                    let close = (t + dialog_open_s * 1000).min(end.saturating_sub(1).max(t));
                    push(
                        &mut events,
                        close,
                        Action::Dialog {
                            open: false,
                            text: String::new(),
                        },
                    );
                    t = close + rng.between(dialog_every_s[0], dialog_every_s[1]) * 1000;
                }
            }
            Phase::Media { .. } => {
                show(&mut events, &mut current_page, start, Page::Media);
                push(&mut events, start, Action::Media { playing: true });
                push(&mut events, end, Action::Media { playing: false });
            }
            Phase::Idle { .. } => {}
        }
        start = end;
    }
    push(&mut events, duration_ms, Action::End);
    // Stable: events at one offset keep their generation order.
    events.sort_by_key(|e| e.t_ms);

    Timeline {
        script_name: script.name.clone(),
        duration_ms,
        display: script.display,
        events,
        phases,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR_MS: u64 = 3_600_000;

    /// The digest of the checked-in hour at full length. Every report carries
    /// this value; changing the script or the expansion changes it, and then
    /// earlier measurements are no longer comparable with new ones. Update it
    /// only together with a re-measurement on every platform.
    const HOUR_DIGEST: &str = "273d1288db013ebb231f993dd6848879a87458f66ae6273f74d420bc83b13449";

    #[test]
    fn the_checked_in_hour_is_valid_and_an_hour_long() {
        let script = ActivityScript::hour().expect("valid script");
        assert_eq!(script.duration_s, 3600);
        assert!(script.phases.len() >= 6, "a mix of activities");
    }

    #[test]
    fn expansion_is_deterministic_and_pinned() {
        let script = ActivityScript::hour().unwrap();
        let a = expand(&script, HOUR_MS);
        let b = expand(&script, HOUR_MS);
        assert_eq!(a.to_jsonl(), b.to_jsonl(), "same input, same bytes");
        assert_eq!(a.digest(), HOUR_DIGEST);
    }

    #[test]
    fn timeline_is_ordered_and_ends_at_the_duration() {
        let script = ActivityScript::hour().unwrap();
        for duration in [10_000, 120_000, HOUR_MS] {
            let timeline = expand(&script, duration);
            assert!(timeline.events.windows(2).all(|w| w[0].t_ms <= w[1].t_ms));
            let last = timeline.events.last().unwrap();
            assert_eq!(last.action, Action::End);
            assert_eq!(last.t_ms, duration);
            assert!(timeline.events.iter().all(|e| e.t_ms <= duration));
            let lengths: u64 = timeline.phases.iter().map(|p| p.2).sum();
            assert_eq!(lengths, duration);
        }
    }

    #[test]
    fn shortening_keeps_the_mix_and_the_rates() {
        let script = ActivityScript::hour().unwrap();
        let full = expand(&script, HOUR_MS);
        let tenth = expand(&script, HOUR_MS / 10);
        // Same phases in the same order, each a tenth as long (±1 ms).
        assert_eq!(full.phases.len(), tenth.phases.len());
        for (f, t) in full.phases.iter().zip(&tenth.phases) {
            assert_eq!(f.0, t.0);
            assert!((f.2 / 10).abs_diff(t.2) <= 1, "{f:?} vs {t:?}");
        }
        // Rates are not scaled, so a tenth of the time holds about a tenth of
        // the typed words (within the jitter and the phase-edge rounding).
        let words = |t: &Timeline| t.op_counts().get("type").copied().unwrap_or(0) as f64;
        let ratio = words(&tenth) / words(&full);
        assert!((0.08..=0.12).contains(&ratio), "typed-word ratio {ratio}");
        // Every kind of activity still happens in a quarter-hour run (a
        // tenth of the 180 s dialog phase is shorter than the scripted gap
        // before the first dialog, so the tenth may legitimately have none).
        let quarter = expand(&script, HOUR_MS / 4);
        for op in [
            "page", "type", "scroll", "chat", "media", "dialog", "document",
        ] {
            assert!(quarter.op_counts().contains_key(op), "{op} missing");
        }
    }

    #[test]
    fn different_durations_are_distinguishable_by_digest() {
        let script = ActivityScript::hour().unwrap();
        assert_ne!(
            expand(&script, 60_000).digest(),
            expand(&script, 61_000).digest()
        );
    }

    #[test]
    fn switching_never_reselects_the_showing_page() {
        let script = ActivityScript::hour().unwrap();
        let timeline = expand(&script, HOUR_MS);
        let pages: Vec<Page> = timeline
            .events
            .iter()
            .filter_map(|e| match e.action {
                Action::Page { page } => Some(page),
                _ => None,
            })
            .collect();
        assert!(pages.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    fn dialogs_alternate_open_and_close() {
        let script = ActivityScript::hour().unwrap();
        let timeline = expand(&script, HOUR_MS);
        let opens: Vec<bool> = timeline
            .events
            .iter()
            .filter_map(|e| match &e.action {
                Action::Dialog { open, .. } => Some(*open),
                _ => None,
            })
            .collect();
        assert!(!opens.is_empty());
        assert!(opens.chunks(2).all(|c| c == [true, false]));
    }

    #[test]
    fn invalid_scripts_are_refused() {
        let base: serde_json::Value = serde_json::from_str(HOUR_SCRIPT_JSON).unwrap();
        type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("format", Box::new(|v| v["format"] = "other/1".into())),
            ("sum", Box::new(|v| v["duration_s"] = 3601.into())),
            (
                "rate",
                Box::new(|v| v["phases"][1]["scroll_every_s"] = serde_json::json!([9, 3])),
            ),
            (
                "zero",
                Box::new(|v| v["phases"][0]["words_per_minute"] = 0.into()),
            ),
            ("unknown", Box::new(|v| v["phases"][0]["extra"] = 1.into())),
        ];
        for (name, mutate) in cases {
            let mut v = base.clone();
            mutate(&mut v);
            assert!(
                ActivityScript::parse(&v.to_string()).is_err(),
                "{name} accepted"
            );
        }
    }

    #[test]
    fn generator_is_the_reference_splitmix64() {
        // First outputs for seed 0 from the reference implementation.
        let mut rng = SplitMix64::new(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
    }
}
