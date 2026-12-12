// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The marks the Agent Activity view shows on event text
//! (`specs/Clickable-Identifiers.md` § "Client rendering and hit-testing").
//!
//! The recorder's annotation stage marks the text of every session event it
//! annotates and sends the marks as event-text `IdentifierSpans` batches
//! (`SPAN_ACTIVITY`), each naming the event it annotates by its timestamp.
//! This module places those marks; it recognizes nothing. It keeps:
//!
//! - the annotated text of recent events, by timestamp
//!   ([`ah_rest_api_contract::link_map::annotated_event_text`], the text the
//!   stage annotated), so a batch can be applied to its event's text;
//! - the marks of each line of that text, keyed by the line's text. A mark
//!   never spans a newline (a newline separates tokens), and the marks of a
//!   line depend only on its text and the registry, so two cards showing the
//!   same line carry the same marks, as two terminal lines with the same text
//!   do (§ "Source-map format").
//!
//! A card shows a line of event text either as it is or with its start
//! changed (a markdown bullet drawn as `•`, a heading's `#`s dropped, a code
//! line indented, a log line prefixed with its level), and may truncate its
//! end. [`place_marks`] maps a line's marks onto the displayed text through
//! the part the display kept unchanged, so a mark on changed or truncated
//! text is dropped, never placed on other text.
//!
//! Every table is bounded ([`MAX_EVENT_TEXTS`], [`MAX_MARKED_LINES`]), the
//! oldest entry dropped first: the Activity view keeps a bounded number of
//! rows, and a line whose marks were dropped is shown unmarked.

use std::collections::{HashMap, HashSet, VecDeque};

use ah_rest_api_contract::link_map::annotated_event_text;
use ah_rest_api_contract::{
    IdentifierTarget, LinkSpan, SPAN_ACTIVITY, SessionEvent, SessionIdentifierSpansEvent,
};

/// How many events' texts are kept for batches that name them. A batch
/// follows its event (the stage writes it right after the event, or later
/// when a registry addition reaches a missed token), so this is a window of
/// recent events, larger than the Activity view's row bound.
pub const MAX_EVENT_TEXTS: usize = 4096;

/// How many distinct marked lines are kept.
pub const MAX_MARKED_LINES: usize = 4096;

/// One mark on a line of event text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventMark {
    /// First character (Unicode scalar value) of the mark in its line.
    pub start: u32,
    /// One past its last character.
    pub end: u32,
    /// The identifier kind (`file`, ...).
    pub id_kind: String,
    /// What the mark names, ranked.
    pub targets: Vec<IdentifierTarget>,
}

impl EventMark {
    /// Whether the mark names files (the kind the viewer opens).
    pub fn is_file(&self) -> bool {
        self.id_kind == "file"
    }

    /// The mark as an activity [`LinkSpan`] of its file targets, for the
    /// viewer's open routine (`click_to_open::resolve_open`), which the
    /// native view's file marks use too.
    pub fn to_link_span(&self) -> LinkSpan {
        LinkSpan::activity(
            self.start,
            self.end,
            self.targets.iter().map(IdentifierTarget::to_link_target).collect(),
        )
    }
}

/// Whether `event` is one [`EventTextMarks::observe`] uses: an event whose
/// text the annotation stage annotates, or an `IdentifierSpans` batch. A
/// bridge that converts the wire stream for the Agent Activity model sends
/// these to it unconverted as well
/// (`AgentSessionDependencies::live_mark_event_rx`).
pub fn is_mark_event(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::IdentifierSpans(_)) || annotated_event_text(event).is_some()
}

/// Deliver one event of a session's wire stream to a viewer, as a bridge
/// from the stream does: converted for the Agent Activity model on `events`
/// (`AgentSessionDependencies::live_session_event_rx`), except the span
/// batches, which have no card of their own; and unconverted on `marks`
/// (`AgentSessionDependencies::live_mark_event_rx`) when it is one
/// [`is_mark_event`] selects. Returns `false` when the viewer is gone.
pub fn deliver_wire_event(
    event: SessionEvent,
    events: &crossbeam_channel::Sender<ah_core::SessionEvent>,
    marks: Option<&crossbeam_channel::Sender<SessionEvent>>,
) -> bool {
    if let Some(marks) = marks {
        if is_mark_event(&event) && marks.send(event.clone()).is_err() {
            return false;
        }
    }
    if matches!(
        event,
        SessionEvent::LinkSpans(_) | SessionEvent::IdentifierSpans(_)
    ) {
        return true;
    }
    events.send(ah_core::session_event_from_contract(event)).is_ok()
}

/// A bounded map whose oldest key is dropped first.
#[derive(Clone, Debug, Default)]
struct BoundedMap<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    cap: usize,
}

impl<K: std::hash::Hash + Eq + Clone, V> BoundedMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
        }
    }

    fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.map.get(key)
    }

    /// The value at `key`, inserted with `default` when absent (dropping the
    /// oldest entry when the map is full).
    fn entry_or(&mut self, key: K, default: impl FnOnce() -> V) -> &mut V {
        if !self.map.contains_key(&key) {
            if self.map.len() >= self.cap {
                while let Some(oldest) = self.order.pop_front() {
                    if self.map.remove(&oldest).is_some() {
                        break;
                    }
                }
            }
            self.order.push_back(key.clone());
            self.map.insert(key.clone(), default());
        }
        self.map.get_mut(&key).expect("inserted above")
    }

    fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(|k, v| keep(k, v));
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
    }

    fn len(&self) -> usize {
        self.map.len()
    }
}

/// The event-text marks of one session, as the Agent Activity view shows
/// them.
#[derive(Clone, Debug)]
pub struct EventTextMarks {
    /// Annotated event text by the event's timestamp; `None` when two events
    /// with different texts share the timestamp, so a batch naming it cannot
    /// tell which text it counts characters of and is not placed.
    texts: BoundedMap<u64, Option<String>>,
    /// The marks of each marked line, by the line's text.
    lines: BoundedMap<String, Vec<EventMark>>,
}

impl Default for EventTextMarks {
    fn default() -> Self {
        Self {
            texts: BoundedMap::new(MAX_EVENT_TEXTS),
            lines: BoundedMap::new(MAX_MARKED_LINES),
        }
    }
}

impl EventTextMarks {
    /// Take one event of the session's stream, in stream order: an event
    /// with annotated text records it, an `IdentifierSpans` batch adds its
    /// event-text marks to the event it names and drops the targets it
    /// retracts. Returns whether the marks changed.
    pub fn observe(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::IdentifierSpans(batch) => self.apply(batch),
            other => {
                if let Some(text) = annotated_event_text(other) {
                    if !text.is_empty() {
                        let slot = self.texts.entry_or(other.timestamp(), || Some(text.clone()));
                        if slot.as_deref() != Some(text.as_str()) {
                            *slot = None;
                        }
                    }
                }
                false
            }
        }
    }

    /// Apply one `IdentifierSpans` batch. A grid batch's marks are the
    /// native view's, and are not kept here; its retractions apply.
    pub fn apply(&mut self, batch: &SessionIdentifierSpansEvent) -> bool {
        let mut changed = self.retract(&batch.retracted);
        if batch.source != SPAN_ACTIVITY || batch.spans.is_empty() {
            return changed;
        }
        // The batch counts characters of the text it carries (a `Log`
        // event's, whose millisecond timestamp other events can share), else
        // of its event's text; a batch for an event this view has not seen
        // (or no longer holds) is not placed (`specs/Clickable-Identifiers.md`
        // § "Source-map format").
        let text = if batch.line_text.is_empty() {
            let Some(Some(text)) = self.texts.get(&batch.event_timestamp).cloned() else {
                return changed;
            };
            text
        } else {
            String::from_utf8_lossy(&batch.line_text).into_owned()
        };
        let lines = split_lines(&text);
        for span in &batch.spans {
            let (start, end) = (span.start as usize, span.end as usize);
            let Some(line) = lines.iter().find(|l| l.start <= start && end <= l.end) else {
                // A mark across a line break, or out of the text: not placed.
                continue;
            };
            let mark = EventMark {
                start: (start - line.start) as u32,
                end: (end - line.start) as u32,
                id_kind: span.id_kind_str(),
                targets: span.targets.clone(),
            };
            let marks = self.lines.entry_or(line.text.clone(), Vec::new);
            // The batch adds to the event's marks; a mark it repeats (the
            // same range) takes the batch's targets.
            if let Some(existing) =
                marks.iter_mut().find(|m| m.start == mark.start && m.end == mark.end)
            {
                if *existing != mark {
                    *existing = mark;
                    changed = true;
                }
            } else {
                marks.push(mark);
                marks.sort_by_key(|m| (m.start, m.end));
                changed = true;
            }
        }
        changed
    }

    /// Drop the targets whose key is in `keys`, and the marks left with none.
    fn retract(&mut self, keys: &[Vec<u8>]) -> bool {
        if keys.is_empty() {
            return false;
        }
        let keys: HashSet<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let mut changed = false;
        self.lines.retain(|_, marks| {
            for mark in marks.iter_mut() {
                let before = mark.targets.len();
                mark.targets.retain(|t| !keys.contains(t.key.as_slice()));
                changed |= mark.targets.len() != before;
            }
            marks.retain(|m| !m.targets.is_empty());
            !marks.is_empty()
        });
        changed
    }

    /// The marks of a line of event text with exactly this text.
    pub fn marks_on_line(&self, line: &str) -> &[EventMark] {
        self.lines.get(line).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether any line carries marks.
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 0
    }
}

/// A line of a text: its text and its character range in the whole text.
struct TextLine {
    text: String,
    start: usize,
    end: usize,
}

/// The lines of `text` as [`str::lines`] splits them (at `\n`, a trailing
/// `\r` dropped), with their character ranges.
fn split_lines(text: &str) -> Vec<TextLine> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for raw in text.split('\n') {
        let chars = raw.chars().count();
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        out.push(TextLine {
            text: line.to_string(),
            start,
            end: start + line.chars().count(),
        });
        start += chars + 1;
    }
    out
}

/// A mark placed on displayed text: its character range in the displayed
/// text and its index in the line's marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedMark {
    /// First displayed character of the mark.
    pub start: usize,
    /// One past its last displayed character.
    pub end: usize,
    /// Index into the marks of the source line.
    pub mark: usize,
}

/// Place the marks of the event-text line `source` on `displayed`, the text
/// a card draws for it, of which the first `shown` characters are on screen
/// (the rest are cut off or replaced by an ellipsis).
///
/// The display may change the start of the line and keeps the rest: the
/// common suffix of the two texts is the unchanged part. A mark inside it is
/// placed at the same distance from the end; a mark that reaches into the
/// changed start, or past `shown`, is not placed.
pub fn place_marks(
    source: &str,
    displayed: &str,
    shown: usize,
    marks: &[EventMark],
) -> Vec<PlacedMark> {
    if marks.is_empty() {
        return Vec::new();
    }
    let src: Vec<char> = source.chars().collect();
    let disp: Vec<char> = displayed.chars().collect();
    let common = src.iter().rev().zip(disp.iter().rev()).take_while(|(a, b)| a == b).count();
    let src_kept = src.len() - common;
    let disp_kept = disp.len() - common;
    let mut out = Vec::new();
    for (index, mark) in marks.iter().enumerate() {
        let (start, end) = (mark.start as usize, mark.end as usize);
        if start < src_kept || end > src.len() || start >= end {
            continue;
        }
        let placed_start = start - src_kept + disp_kept;
        let placed_end = end - src_kept + disp_kept;
        if placed_end > shown {
            continue;
        }
        out.push(PlacedMark {
            start: placed_start,
            end: placed_end,
            mark: index,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{IdentifierSpan, SessionThoughtEvent};

    fn file_target(path: &str) -> IdentifierTarget {
        IdentifierTarget {
            key: format!("file:{path}").into_bytes(),
            path: path.as_bytes().to_vec(),
            exists: true,
            line: ah_rest_api_contract::link_map::NO_POS,
            col: ah_rest_api_contract::link_map::NO_POS,
            ..IdentifierTarget::default()
        }
    }

    fn thought(text: &str, timestamp: u64) -> SessionEvent {
        SessionEvent::Thought(SessionThoughtEvent {
            thought: text.as_bytes().to_vec(),
            reasoning: None,
            timestamp,
        })
    }

    fn batch(event_timestamp: u64, spans: &[(u32, u32, &str)]) -> SessionEvent {
        SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
            source: SPAN_ACTIVITY,
            spans: spans
                .iter()
                .map(|(start, end, path)| IdentifierSpan {
                    kind: SPAN_ACTIVITY,
                    start: *start,
                    end: *end,
                    id_kind: b"file".to_vec(),
                    targets: vec![file_target(path)],
                })
                .collect(),
            timestamp: event_timestamp + 1,
            event_timestamp,
            ..SessionIdentifierSpansEvent::default()
        })
    }

    #[test]
    fn a_batch_marks_the_lines_of_the_event_it_names() {
        let mut marks = EventTextMarks::default();
        let text = "First line.\nSee src/foo.rs here.";
        marks.observe(&thought(text, 10));
        marks.observe(&thought("Another event, src/foo.rs", 11));
        // "src/foo.rs" is characters 16..26 of the whole text (line 2 starts
        // at 12).
        assert!(marks.observe(&batch(10, &[(16, 26, "src/foo.rs")])));
        let on_line = marks.marks_on_line("See src/foo.rs here.");
        assert_eq!(on_line.len(), 1);
        assert_eq!((on_line[0].start, on_line[0].end), (4, 14));
        assert!(marks.marks_on_line("First line.").is_empty());
        // The other event's text is not marked by a batch naming event 10.
        assert!(marks.marks_on_line("Another event, src/foo.rs").is_empty());
    }

    #[test]
    fn a_batch_for_an_unseen_event_or_across_lines_places_nothing() {
        let mut marks = EventTextMarks::default();
        assert!(!marks.observe(&batch(99, &[(0, 3, "a.rs")])));
        marks.observe(&thought("ab\ncd", 1));
        assert!(!marks.observe(&batch(1, &[(1, 4, "x.rs")])));
        assert!(marks.is_empty());
    }

    #[test]
    fn a_batch_naming_a_timestamp_two_texts_share_places_nothing() {
        let mut marks = EventTextMarks::default();
        marks.observe(&thought("src/foo.rs first", 5));
        marks.observe(&thought("other src/foo.rs", 5));
        assert!(!marks.observe(&batch(5, &[(0, 10, "src/foo.rs")])));
        assert!(marks.is_empty());
        // The same text twice is one text.
        marks.observe(&thought("src/foo.rs", 6));
        marks.observe(&thought("src/foo.rs", 6));
        assert!(marks.observe(&batch(6, &[(0, 10, "src/foo.rs")])));
    }

    #[test]
    fn a_batch_carrying_its_text_is_placed_on_it_when_its_timestamp_is_shared() {
        // Two output chunks of one command, logged in one millisecond: the
        // batch's `event_timestamp` names both, and the text it carries says
        // which one its characters count.
        let mut marks = EventTextMarks::default();
        let log = |text: &str| {
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                text.to_string(),
                Some("7".to_string()),
                5,
            )
        };
        marks.observe(&log("running tests"));
        marks.observe(&log("failure in src/lib.rs"));
        let SessionEvent::IdentifierSpans(mut carried) = batch(5, &[(11, 21, "src/lib.rs")]) else {
            unreachable!("batch builds an IdentifierSpans event");
        };
        assert!(!marks.observe(&SessionEvent::IdentifierSpans(carried.clone())));
        carried.line_text = b"failure in src/lib.rs".to_vec();
        assert!(marks.observe(&SessionEvent::IdentifierSpans(carried)));
        let on_line = marks.marks_on_line("failure in src/lib.rs");
        assert_eq!(on_line.len(), 1);
        assert_eq!((on_line[0].start, on_line[0].end), (11, 21));
    }

    #[test]
    fn a_retraction_drops_its_targets_and_empty_marks() {
        let mut marks = EventTextMarks::default();
        marks.observe(&thought("src/foo.rs", 1));
        marks.observe(&batch(1, &[(0, 10, "src/foo.rs")]));
        assert!(!marks.is_empty());
        let retraction = SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
            retracted: vec![b"file:src/foo.rs".to_vec()],
            ..SessionIdentifierSpansEvent::default()
        });
        assert!(marks.observe(&retraction));
        assert!(marks.marks_on_line("src/foo.rs").is_empty());
    }

    #[test]
    fn marks_are_placed_through_the_unchanged_part_of_the_line() {
        let mark = |start, end| EventMark {
            start,
            end,
            id_kind: "file".into(),
            targets: vec![file_target("src/foo.rs")],
        };
        // Unchanged line.
        let placed = place_marks("see src/foo.rs", "see src/foo.rs", 100, &[mark(4, 14)]);
        assert_eq!(
            placed,
            vec![PlacedMark {
                start: 4,
                end: 14,
                mark: 0
            }]
        );
        // A bullet drawn as "• ": the content keeps its place from the end.
        let placed = place_marks("- src/foo.rs ok", "• src/foo.rs ok", 100, &[mark(2, 12)]);
        assert_eq!(
            placed,
            vec![PlacedMark {
                start: 2,
                end: 12,
                mark: 0
            }]
        );
        // A heading's "## " dropped, a prefix added.
        let placed = place_marks("## src/foo.rs", "  src/foo.rs", 100, &[mark(3, 13)]);
        assert_eq!(
            placed,
            vec![PlacedMark {
                start: 2,
                end: 12,
                mark: 0
            }]
        );
        // A mark reaching into the changed start is not placed.
        assert!(place_marks("xsrc/a.rs", "ysrc/a.rs", 100, &[mark(0, 9)]).is_empty());
        // A mark past the shown characters (truncated line) is not placed.
        assert!(place_marks("see src/foo.rs", "see src/foo.rs", 10, &[mark(4, 14)]).is_empty());
    }

    /// Accepted limit (`specs/Clickable-Identifiers.md` § "Identifiers a
    /// view leaves unmarked"): a mark that reaches into the start a card
    /// draws differently from the line is not drawn, while one wholly in
    /// the unchanged part is.
    #[test]
    fn a_mark_reaching_into_a_changed_start_is_not_drawn() {
        let mark = |start, end| EventMark {
            start,
            end,
            id_kind: "file".into(),
            targets: vec![file_target("a.rs")],
        };
        // "## a.rs b.rs" drawn as "  a.rs b.rs": the heading marker is the
        // changed start.
        assert!(place_marks("## a.rs b.rs", "  a.rs b.rs", 100, &[mark(1, 7)]).is_empty());
        assert_eq!(
            place_marks("## a.rs b.rs", "  a.rs b.rs", 100, &[mark(8, 12)]).len(),
            1,
            "a mark in the unchanged part is drawn"
        );
    }

    /// Accepted limit (`specs/Clickable-Identifiers.md` § "Identifiers a
    /// view leaves unmarked"): a mark that reaches past the characters a
    /// card shows of a line it cuts at its width is not drawn, while one
    /// wholly within them is.
    #[test]
    fn a_mark_reaching_past_the_cut_off_end_is_not_drawn() {
        let mark = |start, end| EventMark {
            start,
            end,
            id_kind: "file".into(),
            targets: vec![file_target("src/foo.rs")],
        };
        let line = "a.rs then src/foo.rs";
        // The card shows 14 characters: "a.rs then src/", the path cut off.
        assert!(place_marks(line, line, 14, &[mark(10, 20)]).is_empty());
        assert_eq!(
            place_marks(line, line, 14, &[mark(0, 4)]).len(),
            1,
            "a mark within the shown characters is drawn"
        );
    }

    #[test]
    fn the_tables_are_bounded() {
        let mut marks = EventTextMarks::default();
        for i in 0..(MAX_EVENT_TEXTS as u64 + 10) {
            marks.observe(&thought(&format!("line {i} a.rs"), i));
        }
        assert_eq!(marks.texts.len(), MAX_EVENT_TEXTS);
        // The oldest texts went first: a batch for event 0 places nothing,
        // one for the newest does.
        assert!(!marks.observe(&batch(0, &[(7, 11, "a.rs")])));
        let newest = MAX_EVENT_TEXTS as u64 + 9;
        let text = format!("line {newest} a.rs");
        let at = text.chars().count() as u32;
        assert!(marks.observe(&batch(newest, &[(at - 4, at, "a.rs")])));
        for i in 0..(MAX_MARKED_LINES + 5) {
            let line = format!("l{i} a.rs");
            marks.observe(&thought(&line, 1_000_000 + i as u64));
            let at = line.chars().count() as u32;
            marks.observe(&batch(1_000_000 + i as u64, &[(at - 4, at, "a.rs")]));
        }
        assert_eq!(marks.lines.len(), MAX_MARKED_LINES);
    }
}
