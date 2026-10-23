// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The field path builder (`specs/Breakage-Ingestion-API.md` § Field paths,
//! "Client-side collapsing"; § Builder).
//!
//! A parser that fails builds the path of the member it expected segment by
//! segment, from its own knowledge of the document: [`FieldPath::push_key`]
//! for a member it names, [`FieldPath::push_dynamic`] for a position its
//! schema declares dynamic (a map keyed by model, bucket or account) and
//! [`FieldPath::push_array`] for "any element of this array". There is
//! deliberately **no constructor from an arbitrary string**: a path is never
//! parsed out of, or copied from, the document. [`FieldPath::push_key`] takes
//! a `&'static str` for the same reason: a member name from the parser's
//! source or its static header table compiles, a key read out of a response
//! does not (spec § Field paths, rule 3: every path comes from AH's own
//! source code).
//!
//! The collapsing rules make the builder unable to produce a path the
//! validator refuses:
//!
//! 1. array indexes do not exist here at all, only [`FieldPath::push_array`]
//!    (`[]`);
//! 2. a key that fails the identifier grammar or any per-segment detector
//!    ([`crate::detectors::scan_segment`]) becomes `*`;
//! 3. a key that passes on its own but makes the whole path trip a detector
//!    ([`crate::detectors::scan_path`]: a secret split across segments, a
//!    host-like pair, a credential word followed by a segment, too many
//!    digits in total) becomes `*` too, and if the path still trips one,
//!    earlier named segments become `*` from the nearest backwards. A path
//!    made only of `*` and `[]` trips no detector, so this always ends;
//! 4. a push that would exceed the 8-segment or 160-byte bound is dropped,
//!    and the path keeps naming the deepest ancestor that fits
//!    ([`FieldPath::is_truncated`] says so). A key is first tried as `*`
//!    (one byte) before it is dropped.
//!
//! Collapsing only ever removes information, so every rule errs towards
//! privacy. The grammar itself lives in [`crate::field_path`].

use crate::detectors::{scan_path, scan_segment};
use crate::field_path::{self, ARRAY_MARKER, DYNAMIC_KEY};
use crate::schema::{MAX_FIELD_PATH_BYTES, MAX_FIELD_PATH_SEGMENTS};

/// The base of one segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Base {
    /// An identifier the parser named, already checked by the grammar and the
    /// per-segment detectors.
    Named(&'static str),
    /// `*`: a dynamic map key, or a key that was collapsed.
    Dynamic,
    /// Nothing: only the first segment of a document that is itself an array,
    /// and only with at least one `[]` marker.
    Root,
}

/// One segment: a base and its `[]` markers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Segment {
    base: Base,
    markers: usize,
}

impl Segment {
    fn rendered_len(&self) -> usize {
        let base = match &self.base {
            Base::Named(name) => name.len(),
            Base::Dynamic => DYNAMIC_KEY.len(),
            Base::Root => 0,
        };
        base + self.markers * ARRAY_MARKER.len()
    }

    fn render_into(&self, out: &mut String) {
        match &self.base {
            Base::Named(name) => out.push_str(name),
            Base::Dynamic => out.push_str(DYNAMIC_KEY),
            Base::Root => {}
        }
        for _ in 0..self.markers {
            out.push_str(ARRAY_MARKER);
        }
    }
}

/// A structural field path, built segment by segment from a parser's own
/// knowledge (see the [module documentation](self) for the collapsing rules).
///
/// The empty path ([`FieldPath::root`]) names the document itself; it is not
/// a valid report path, and the [builder](crate::BreakageEvent::builder)
/// refuses a changed field that has it. Every non-empty `FieldPath` renders
/// to a string that passes the field path grammar and every disguised data
/// detector.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct FieldPath {
    segments: Vec<Segment>,
    truncated: bool,
}

impl FieldPath {
    /// The document root: no segment yet.
    pub fn root() -> Self {
        Self::default()
    }

    /// Descend into the member the parser expects under the name `key`.
    ///
    /// `key` is the parser's own member name (a string literal of its source,
    /// or a header name from its static table). It is `&'static str` so that
    /// a member name the provider chose, read out of the document at run
    /// time, cannot be passed by accident; such a position is
    /// [`FieldPath::push_dynamic`]. It becomes `*` when it fails the
    /// identifier grammar or a detector, alone or together with the rest of
    /// the path, and the push is dropped when even `*` does not fit the
    /// bounds.
    ///
    /// A key taken from the document does not compile:
    ///
    /// ```compile_fail,E0597
    /// use ah_breakage_report::FieldPath;
    ///
    /// let member_from_response = String::from("acme_platform");
    /// let _ = FieldPath::root().push_key(&member_from_response);
    /// ```
    #[must_use]
    pub fn push_key(mut self, key: &'static str) -> Self {
        let named = field_path::is_identifier(key) && scan_segment(key).is_none();
        let base = if named {
            Base::Named(key)
        } else {
            Base::Dynamic
        };
        // A long name may not fit where `*` still does.
        let pushed = self.try_push_segment(base) || (named && self.try_push_segment(Base::Dynamic));
        if !pushed {
            self.truncated = true;
        }
        self
    }

    /// Descend into a position the parser's schema declares dynamic: a map
    /// keyed by model, bucket, account or anything else the provider chooses.
    #[must_use]
    pub fn push_dynamic(mut self) -> Self {
        if !self.try_push_segment(Base::Dynamic) {
            self.truncated = true;
        }
        self
    }

    /// Descend into any element of the array at the current position. At the
    /// root this is a document that is itself an array (`[]`).
    #[must_use]
    pub fn push_array(mut self) -> Self {
        // At the root the marker opens the empty first segment (`[]`); either
        // way it adds two bytes and no segment.
        if self.rendered_len().saturating_add(ARRAY_MARKER.len()) > MAX_FIELD_PATH_BYTES {
            self.truncated = true;
            return self;
        }
        match self.segments.last_mut() {
            Some(last) => last.markers += 1,
            None => self.segments.push(Segment {
                base: Base::Root,
                markers: 1,
            }),
        }
        // A marker never makes a path trip a detector (it turns a segment into
        // a structural position, which DS6 ignores), but settling here keeps
        // the invariant independent of that reasoning.
        self.settle();
        self
    }

    /// Whether no segment has been pushed (the document root).
    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    /// The number of `.`-separated segments.
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Whether a push was dropped because the path was at its segment or byte
    /// bound. The path then names an ancestor of the location.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Whether the path is a single named segment with no `[]` and no `*`:
    /// the only shape `proxy_header` and `agent_output` accept.
    pub fn is_single_name(&self) -> bool {
        matches!(
            self.segments.as_slice(),
            [Segment {
                base: Base::Named(_),
                markers: 0
            }]
        )
    }

    /// The rendered path (`five_hour.utilization`, `limits[].resets_at`,
    /// `*.remaining`; the empty string for the root).
    pub fn as_string(&self) -> String {
        let mut out = String::with_capacity(self.rendered_len());
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                out.push('.');
            }
            segment.render_into(&mut out);
        }
        out
    }

    /// The rendered length in bytes.
    fn rendered_len(&self) -> usize {
        let separators = self.segments.len().saturating_sub(1);
        self.segments.iter().map(Segment::rendered_len).sum::<usize>() + separators
    }

    /// Append a segment with `base` if the bounds allow; on success, settle
    /// the whole-path detectors. Returns whether the segment was appended;
    /// the caller decides whether a refusal truncates the path.
    fn try_push_segment(&mut self, base: Base) -> bool {
        let segment = Segment { base, markers: 0 };
        let separator = usize::from(!self.segments.is_empty());
        let fits = self.segments.len() < MAX_FIELD_PATH_SEGMENTS
            && self.rendered_len() + separator + segment.rendered_len() <= MAX_FIELD_PATH_BYTES;
        if !fits {
            return false;
        }
        self.segments.push(segment);
        self.settle();
        true
    }

    /// Collapse named segments to `*`, nearest first, until the whole path
    /// trips no detector. Only named segments can trip one: `*`, `[]` and
    /// the empty root base are structural, so a path of nothing else passes
    /// (`tests::structural_paths_trip_nothing` pins this), and the loop ends
    /// after at most one step per segment.
    fn settle(&mut self) {
        while scan_path(&self.as_string()).is_some() {
            let Some(segment) = self
                .segments
                .iter_mut()
                .rev()
                .find(|segment| matches!(segment.base, Base::Named(_)))
            else {
                // Unreachable by the invariant above. Should it ever be
                // reached, emit nothing rather than a refusable path.
                self.segments.clear();
                self.truncated = true;
                return;
            };
            segment.base = Base::Dynamic;
        }
    }
}

impl std::fmt::Display for FieldPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.as_string())
    }
}

impl From<FieldPath> for String {
    fn from(path: FieldPath) -> Self {
        path.as_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(keys: &[&'static str]) -> FieldPath {
        keys.iter().fold(FieldPath::root(), |path, key| path.push_key(key))
    }

    #[test]
    fn names_expected_members() {
        assert_eq!(
            keys(&["five_hour", "utilization"]).as_string(),
            "five_hour.utilization"
        );
        assert_eq!(
            keys(&["limits"]).push_array().push_key("resets_at").as_string(),
            "limits[].resets_at"
        );
        assert_eq!(
            FieldPath::root().push_array().push_key("name").as_string(),
            "[].name"
        );
        assert_eq!(
            keys(&["matrix"]).push_array().push_array().as_string(),
            "matrix[][]"
        );
        assert_eq!(
            FieldPath::root().push_dynamic().push_key("remaining").as_string(),
            "*.remaining"
        );
        assert_eq!(FieldPath::root().as_string(), "");
        assert!(FieldPath::root().is_root());
    }

    #[test]
    fn collapses_keys_that_are_not_member_names() {
        for key in [
            "",
            "user@example.com",
            "2026-10-23",
            "deadbeef1234",
            "acct_ab12cd",
            "xQwErTy",
            "caf\u{e9}",
            "a b",
            "limits[0]",
            "1abc",
            "*",
        ] {
            assert_eq!(keys(&["models", key]).as_string(), "models.*", "{key:?}");
        }
    }

    #[test]
    fn collapses_whole_path_detector_hits() {
        // DS6: a host-like pair; the second segment collapses.
        assert_eq!(keys(&["example", "com"]).as_string(), "example.*");
        // DS7: a credential word followed by anything collapses the word too.
        assert_eq!(keys(&["token", "expires_at"]).as_string(), "*.*");
        assert_eq!(keys(&["token"]).push_dynamic().as_string(), "*.*");
        // DS1 over the whole path: 8 digits spread over segments.
        // The newest segment collapses first.
        assert_eq!(
            keys(&["a12", "b34", "c56", "d78"]).as_string(),
            "a12.b34.c56.*"
        );
    }

    #[test]
    fn respects_the_bounds() {
        let deep = (0..10).fold(FieldPath::root(), |path, _| path.push_key("level"));
        assert_eq!(deep.segment_count(), MAX_FIELD_PATH_SEGMENTS);
        assert!(deep.is_truncated());

        // 64 bytes (`"a_"` 31 times, then `"ab"`), a valid identifier.
        const LONG_NAME: &str = "a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_a_ab";
        assert_eq!(LONG_NAME.len(), 64);
        assert!(field_path::is_identifier(LONG_NAME));
        let mut wide = FieldPath::root();
        for _ in 0..8 {
            wide = wide.push_key(LONG_NAME);
        }
        let rendered = wide.as_string();
        assert!(rendered.len() <= MAX_FIELD_PATH_BYTES, "{}", rendered.len());
        // Two names fit (129 bytes); every further segment collapses to `*`.
        assert_eq!(rendered, format!("{LONG_NAME}.{LONG_NAME}.*.*.*.*.*.*"));
        assert!(!wide.is_truncated());

        let mut markers = FieldPath::root().push_key("m");
        for _ in 0..100 {
            markers = markers.push_array();
        }
        assert!(markers.as_string().len() <= MAX_FIELD_PATH_BYTES);
        assert!(markers.is_truncated());
    }

    #[test]
    fn structural_paths_trip_nothing() {
        // Every shape made only of `*`, `[]` and the root base, up to the
        // bounds, passes the grammar and every detector: the invariant
        // `settle` relies on to terminate with a valid path.
        for segments in 1..=MAX_FIELD_PATH_SEGMENTS {
            for markers in 0..=2usize {
                let mut path = FieldPath::root();
                for _ in 0..segments {
                    path = path.push_dynamic();
                    for _ in 0..markers {
                        path = path.push_array();
                    }
                }
                let rendered = path.as_string();
                assert_eq!(field_path::check_grammar(&rendered), Ok(()), "{rendered}");
                assert_eq!(scan_path(&rendered), None, "{rendered}");
                let rooted = FieldPath::root().push_array().push_dynamic().as_string();
                assert_eq!(scan_path(&rooted), None, "{rooted}");
            }
        }
    }

    #[test]
    fn single_name_shape() {
        assert!(keys(&["anthropic-ratelimit-unified-5h-utilization"]).is_single_name());
        assert!(!keys(&["a", "b"]).is_single_name());
        assert!(!keys(&["a"]).push_array().is_single_name());
        assert!(!FieldPath::root().push_dynamic().is_single_name());
        assert!(!FieldPath::root().is_single_name());
    }
}
