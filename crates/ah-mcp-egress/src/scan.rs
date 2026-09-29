// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **irreversible, stateful streaming** secret scan at the relay boundary.
//!
//! TPWI M16 deliverable 3, from `platform/specs/Third-Party-Web-Integration.md`
//! lines 2213-2218 and `specs/LLM-Request-Capture.md` →
//! "Defense-in-depth at the MCP-relay boundary (still required)".
//!
//! # Irreversible, and why that is a type property
//!
//! Every match is replaced by the **same** constant
//! [`REDACTION_MARKER_STR`], whatever matched. That destroys the value *and its
//! length*, and there is no reverse map anywhere in this module: the scanner
//! holds patterns, never a marker→value table, and exposes no accessor that
//! hands a pattern's bytes back out. Compare
//! `llm_api_proxy::response_rehydrate::ResponseRehydrator`, which is the
//! *reversible* transform and which M16 makes unavailable to a third-party
//! session (see [`crate::broker`]).
//!
//! [`ScanReport`] carries pattern **ids** and counts. It never carries a matched
//! value, which is `specs/Outbound-Secret-Shielding.md` → "Security and audit"'s
//! requirement that an observability event carry a static safe id.
//!
//! # Stateful, and why the buffer bound is the whole point
//!
//! A stateless per-chunk check forwards `sk-ant-12` ‖ `3456789` untouched. So the
//! streaming scan retains a rolling tail of exactly
//! [`IrreversibleShieldScanner::carry_len`] = `longest − 1` bytes, which means
//! every position it *decides* is decided with a full `longest`-byte window —
//! "a rolling buffer ≥ the longest secret", expressed as the window rather than
//! as the tail so the arithmetic cannot be off by one silently.
//!
//! Two properties are asserted rather than argued:
//!
//! - **Equivalence.** `stream(any chunking of B) == scan_all(B)`, swept over
//!   every single-split point of several inputs and over pseudo-random
//!   chunkings. The non-streaming [`IrreversibleShieldScanner::scan_all`] is the
//!   independent model; a streaming bug shows up as a disagreement rather than
//!   as a missing assertion.
//! - **Bounded state.** `pending_len() <= carry_len()` after **every** `push`.
//!   The naive reading of "delay emission until no partial-match state is
//!   pending" buffers without bound on a stream of near-misses
//!   (`sk-ant-sk-ant-sk-ant…`), which is an attacker-controlled memory DoS on a
//!   path that runs before anything else gets a say.

use std::collections::BTreeMap;

/// What replaces every match, whatever matched.
///
/// One constant for all patterns: the replacement is the same bytes for a
/// 16-byte secret and a 4096-byte one, so neither the value nor its length
/// survives. This is what makes the scan irreversible rather than a second
/// tokenizer.
pub const REDACTION_MARKER_STR: &str = "[AH_EGRESS_REDACTED]";

/// [`REDACTION_MARKER_STR`] as bytes.
pub const REDACTION_MARKER: &[u8] = REDACTION_MARKER_STR.as_bytes();

/// The most patterns one scanner will accept.
///
/// The scan is `O(bytes × patterns)` in the worst case, and the pattern set is
/// operator-supplied while the *bytes* are attacker-supplied — so the product is
/// what an attacker can amplify. Bounding the set keeps the per-byte cost a
/// constant of the deployment rather than something a hostile stream multiplies.
pub const MAX_PATTERNS: usize = 4096;

/// The longest single pattern one scanner will accept.
///
/// Also the ceiling on [`IrreversibleShieldScanner::carry_len`], hence on the
/// streaming scan's retained state.
pub const MAX_PATTERN_BYTES: usize = 8192;

/// A stable, safe handle for one pattern: its index in the set the scanner was
/// built from.
///
/// Deliberately opaque and deliberately **not** derived from the pattern's
/// bytes: an id derived from the secret would put the secret's fingerprint into
/// every audit record.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PatternId(usize);

impl PatternId {
    /// The index this id refers to.
    pub const fn index(self) -> usize {
        self.0
    }
}

impl std::fmt::Display for PatternId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "pattern:{}", self.0)
    }
}

/// Why a scanner could not be built.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScannerError {
    /// A zero-length pattern was supplied. It would match at every position and
    /// redact the entire stream, so it is refused rather than accepted as a
    /// pathological but "safe" setting.
    EmptyPattern {
        /// Which supplied pattern was empty.
        index: usize,
    },
    /// More than [`MAX_PATTERNS`] patterns were supplied.
    TooManyPatterns {
        /// How many were supplied.
        supplied: usize,
    },
    /// A pattern longer than [`MAX_PATTERN_BYTES`] was supplied.
    PatternTooLong {
        /// Which supplied pattern was too long.
        index: usize,
        /// Its length in bytes.
        len: usize,
    },
}

impl std::fmt::Display for ScannerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyPattern { index } => {
                write!(
                    f,
                    "shield pattern {index} is empty; it would match everywhere"
                )
            }
            Self::TooManyPatterns { supplied } => write!(
                f,
                "{supplied} shield patterns supplied; the ceiling is {MAX_PATTERNS}"
            ),
            Self::PatternTooLong { index, len } => write!(
                f,
                "shield pattern {index} is {len} bytes; the ceiling is {MAX_PATTERN_BYTES}"
            ),
        }
    }
}

impl std::error::Error for ScannerError {}

/// What one scan did. Counts and ids only — never a matched value.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanReport {
    /// pattern index → occurrences.
    per_pattern: BTreeMap<usize, usize>,
    /// How many subtrees were cut for exceeding a structural bound rather than
    /// scanned. A non-zero count means bytes were dropped, not forwarded.
    depth_cuts: usize,
}

impl ScanReport {
    /// Total redactions across all patterns.
    pub fn total_redactions(&self) -> usize {
        self.per_pattern.values().copied().sum()
    }

    /// Redactions attributed to one pattern.
    pub fn redactions_for(&self, id: PatternId) -> usize {
        self.per_pattern.get(&id.index()).copied().unwrap_or(0)
    }

    /// Every pattern that matched at least once, in index order.
    pub fn matched_patterns(&self) -> Vec<PatternId> {
        self.per_pattern.keys().copied().map(PatternId).collect()
    }

    /// How many subtrees were cut for depth rather than scanned.
    pub fn depth_cuts(&self) -> usize {
        self.depth_cuts
    }

    /// Record one structural cut.
    pub fn note_depth_cut(&mut self) {
        self.depth_cuts += 1;
    }

    /// Record one redaction of `pattern`.
    fn note(&mut self, pattern: usize) {
        *self.per_pattern.entry(pattern).or_insert(0) += 1;
    }

    /// Fold another report into this one.
    pub fn absorb(&mut self, other: &Self) {
        for (pattern, count) in &other.per_pattern {
            *self.per_pattern.entry(*pattern).or_insert(0) += count;
        }
        self.depth_cuts += other.depth_cuts;
    }
}

/// A multi-pattern, leftmost-longest, **irreversible** byte scanner.
///
/// Holds no reverse map and exposes no accessor for a pattern's bytes, so a
/// redacted stream cannot be restored from anything this type offers.
#[derive(Debug)]
pub struct IrreversibleShieldScanner {
    /// Patterns in the caller's order. [`PatternId`] indexes this.
    patterns: Vec<Vec<u8>>,
    /// Indices into `patterns`, ordered longest-first, then by bytes — the order
    /// [`Self::match_at`] tries them in, which is what makes the match
    /// **leftmost-longest** and therefore deterministic when one pattern is a
    /// prefix of another.
    by_len_desc: Vec<usize>,
    /// `patterns.iter().map(Vec::len).max().unwrap_or(0)`, cached because every
    /// `push` needs it.
    longest: usize,
}

impl IrreversibleShieldScanner {
    /// Build a scanner over `patterns`.
    ///
    /// Duplicates are collapsed, keeping the **first** occurrence's index so a
    /// caller's ids stay meaningful. An empty set is accepted and yields a
    /// [`Self::is_noop`] scanner: "this deployment declared no secrets" is a
    /// legitimate state, distinct from "a pattern was malformed".
    pub fn new(patterns: Vec<Vec<u8>>) -> Result<Self, ScannerError> {
        if patterns.len() > MAX_PATTERNS {
            return Err(ScannerError::TooManyPatterns {
                supplied: patterns.len(),
            });
        }
        for (index, pattern) in patterns.iter().enumerate() {
            if pattern.is_empty() {
                return Err(ScannerError::EmptyPattern { index });
            }
            if pattern.len() > MAX_PATTERN_BYTES {
                return Err(ScannerError::PatternTooLong {
                    index,
                    len: pattern.len(),
                });
            }
        }

        // Collapse duplicates by keeping the first index for each distinct
        // pattern, then match over the distinct set only.
        let mut distinct: Vec<usize> = Vec::with_capacity(patterns.len());
        for index in 0..patterns.len() {
            if !distinct.iter().any(|&kept| patterns[kept] == patterns[index]) {
                distinct.push(index);
            }
        }

        let mut by_len_desc = distinct;
        by_len_desc.sort_by(|&a, &b| {
            patterns[b]
                .len()
                .cmp(&patterns[a].len())
                .then_with(|| patterns[a].cmp(&patterns[b]))
        });
        let longest = patterns.iter().map(Vec::len).max().unwrap_or(0);

        Ok(Self {
            patterns,
            by_len_desc,
            longest,
        })
    }

    /// True when this scanner would never redact anything.
    pub fn is_noop(&self) -> bool {
        self.by_len_desc.is_empty()
    }

    /// The number of patterns the scanner was built from, duplicates included.
    pub fn pattern_count(&self) -> usize {
        self.patterns.len()
    }

    /// The longest pattern's length in bytes.
    pub fn longest_pattern_len(&self) -> usize {
        self.longest
    }

    /// The trailing bytes a streaming scan retains across a chunk boundary.
    ///
    /// `longest − 1`, so every position the scan *decides* is decided against a
    /// full `longest`-byte window. A tail of `longest` would be one byte more
    /// than necessary; a tail of `longest − 2` would miss a secret split one
    /// byte from its end, which is exactly the case
    /// `t_split_inside_every_secret_at_every_position` sweeps.
    pub fn carry_len(&self) -> usize {
        self.longest.saturating_sub(1)
    }

    /// The pattern matching at `pos`, longest first.
    ///
    /// Returns `(pattern index, matched length)`. Tried longest-first so a
    /// pattern that is a prefix of another never wins: without that, declaring
    /// both `sk-ant` and `sk-ant-123456` would redact six bytes and forward the
    /// rest of the secret.
    fn match_at(&self, data: &[u8], pos: usize) -> Option<(usize, usize)> {
        let rest = &data[pos..];
        self.by_len_desc
            .iter()
            .copied()
            .find(|&index| rest.starts_with(&self.patterns[index]))
            .map(|index| (index, self.patterns[index].len()))
    }

    /// Scan a complete buffer. The reference implementation the streaming scan
    /// is differentially compared against.
    pub fn scan_all(&self, data: &[u8]) -> (Vec<u8>, ScanReport) {
        let mut report = ScanReport::default();
        if self.is_noop() {
            return (data.to_vec(), report);
        }
        let mut out = Vec::with_capacity(data.len());
        let mut cursor = 0usize;
        while cursor < data.len() {
            match self.match_at(data, cursor) {
                Some((index, len)) => {
                    out.extend_from_slice(REDACTION_MARKER);
                    report.note(index);
                    cursor += len;
                }
                None => {
                    out.push(data[cursor]);
                    cursor += 1;
                }
            }
        }
        (out, report)
    }

    /// Scan one string.
    ///
    /// The scan is over **bytes**, because a secret is a byte string and a
    /// pattern can in principle straddle a multi-byte character's boundary. When
    /// a redaction cuts a character in half the surviving fragment is not valid
    /// UTF-8; it is replaced by the Unicode replacement character rather than
    /// being restored, which errs toward *more* redaction. A fixture covers that
    /// case so the behaviour is chosen rather than discovered.
    pub fn scan_str(&self, text: &str) -> (String, ScanReport) {
        let (bytes, report) = self.scan_all(text.as_bytes());
        match String::from_utf8(bytes) {
            Ok(s) => (s, report),
            Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), report),
        }
    }

    /// Begin a streaming scan.
    pub fn stream(&self) -> StreamingShieldScan<'_> {
        StreamingShieldScan {
            scanner: self,
            pending: Vec::new(),
            report: ScanReport::default(),
        }
    }

    /// Build the redacted copy of a JSON value, scanning every string it
    /// reaches — object **keys** as well as values, at every depth, inside
    /// arrays.
    ///
    /// Deny-by-default over the payload: nothing is skipped on the strength of a
    /// field name, so a field nobody enumerated is covered. Shared by
    /// [`crate::surface::ThirdPartyRoutedFrame`] and
    /// [`crate::sinks::ShieldedSessionEvent`], because two walks would be two
    /// places for a field to be missed.
    ///
    /// Recursion is bounded by [`MAX_JSON_DEPTH`]. A subtree below the bound is
    /// **not visited at all** — neither cloned nor walked — so a hostile nesting
    /// depth cannot abort the process, and the un-walked bytes are replaced
    /// rather than forwarded.
    pub fn redact_json(&self, value: &serde_json::Value) -> (serde_json::Value, ScanReport) {
        let mut report = ScanReport::default();
        let out = self.redact_json_at(value, &mut report, 0);
        (out, report)
    }

    fn redact_json_at(
        &self,
        value: &serde_json::Value,
        report: &mut ScanReport,
        depth: usize,
    ) -> serde_json::Value {
        use serde_json::Value;
        if depth >= MAX_JSON_DEPTH {
            // Fail closed: anything we did not walk is not forwarded.
            report.note_depth_cut();
            return Value::String(REDACTION_MARKER_STR.to_string());
        }
        match value {
            Value::String(s) => {
                let (redacted, sub) = self.scan_str(s);
                report.absorb(&sub);
                Value::String(redacted)
            }
            Value::Array(items) => Value::Array(
                items.iter().map(|item| self.redact_json_at(item, report, depth + 1)).collect(),
            ),
            Value::Object(map) => {
                let mut rebuilt = serde_json::Map::with_capacity(map.len());
                for (key, child) in map {
                    let redacted_child = self.redact_json_at(child, report, depth + 1);
                    let (redacted_key, sub) = self.scan_str(key);
                    report.absorb(&sub);
                    // Two distinct keys can redact to the same marker. Keeping
                    // the LAST would silently drop a sibling; instead
                    // disambiguate, so the payload stays well-formed and the
                    // count stays honest.
                    let mut unique = redacted_key.clone();
                    let mut suffix = 1usize;
                    while rebuilt.contains_key(&unique) {
                        unique = format!("{redacted_key}#{suffix}");
                        suffix += 1;
                    }
                    rebuilt.insert(unique, redacted_child);
                }
                Value::Object(rebuilt)
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        }
    }
}

/// The deepest JSON nesting this crate will walk.
///
/// A value nested deeper is replaced wholesale by [`REDACTION_MARKER_STR`] —
/// fail closed, since the bytes below the cut are exactly the bytes that were
/// not scanned. Stricter than `serde_json`'s own 128-level parse limit, so a
/// payload that arrived over the wire cannot reach this bound at all; the bound
/// exists for a value a caller built programmatically.
///
/// # A hazard this bound does NOT remove
///
/// `serde_json::Value`'s `Drop` is recursive, so a sufficiently deep `Value`
/// aborts the process while being **torn down** — before or after any code here
/// runs, and regardless of what that code does. `redact_json` therefore bounds
/// the *walk*, and the parser bounds what can exist: a frame off the wire is
/// refused by `from_slice`'s 128-level limit, and a `Value` built in memory is a
/// hazard its builder owns. `surface::tests::t_deeply_nested_params_do_not_abort`
/// records how this was found — a 4 000-level fixture that killed the test in the
/// fixture rather than in the code under test.
pub const MAX_JSON_DEPTH: usize = 64;

/// `serde_json`'s own maximum nesting depth when parsing.
///
/// Named rather than written inline so the relationship below reads as a claim
/// about the parser. That the parser really behaves this way is *proved* — not
/// cited — by `surface::tests::t_params_depth_is_bounded_at_and_past_the_bound`,
/// which hands `from_str` a 127-deep document (must parse) and a 129-deep one
/// (must be refused).
pub const SERDE_JSON_PARSE_DEPTH_LIMIT: usize = 128;

/// The walk bound must stay strictly below the parse bound, so a params value that
/// arrived over the wire cannot reach [`MAX_JSON_DEPTH`] at all.
///
/// A **compile-time** assertion, so widening `MAX_JSON_DEPTH` past the parser's
/// limit fails the build rather than a test. Census row SC17 showed the number was
/// unpinned — both depth fixtures are derived from the constant, so moving it moved
/// them — and a build failure outranks any test as a way to pin it: a test can be
/// deleted, this cannot be satisfied by anything except a correct constant.
const _: () = assert!(
    MAX_JSON_DEPTH < SERDE_JSON_PARSE_DEPTH_LIMIT,
    "MAX_JSON_DEPTH must stay strictly below serde_json's parse limit, or a frame \
     off the wire could reach the walk bound"
);

/// A stateful streaming scan over one stream.
///
/// Feed chunks to [`Self::push`] and call [`Self::finish`] at end of stream.
/// Emission is delayed only as far as necessary: the retained tail is exactly
/// [`IrreversibleShieldScanner::carry_len`] bytes, never more, whatever the
/// stream contains.
pub struct StreamingShieldScan<'a> {
    scanner: &'a IrreversibleShieldScanner,
    /// Bytes held back because they could begin a pattern completed by a later
    /// chunk. Invariant, checked by `t_pending_state_is_bounded_on_a_hostile_stream`:
    /// `pending.len() <= scanner.carry_len()` after every `push` returns.
    pending: Vec<u8>,
    report: ScanReport,
}

impl StreamingShieldScan<'_> {
    /// Feed the next chunk; returns the bytes now safe to forward.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.scanner.is_noop() {
            return chunk.to_vec();
        }
        self.pending.extend_from_slice(chunk);

        // A position `p` is decidable only once `p + longest <= pending.len()`,
        // i.e. while `p < pending.len() - (longest - 1)`. Everything from there
        // on could still be the start of a pattern the next chunk completes.
        let decidable_end = self.pending.len().saturating_sub(self.scanner.carry_len());
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while cursor < decidable_end {
            match self.scanner.match_at(&self.pending, cursor) {
                Some((index, len)) => {
                    out.extend_from_slice(REDACTION_MARKER);
                    self.report.note(index);
                    // A complete match may reach past `decidable_end`; that is
                    // fine, it is complete, and the loop then exits.
                    cursor += len;
                }
                None => {
                    out.push(self.pending[cursor]);
                    cursor += 1;
                }
            }
        }
        self.pending.drain(..cursor);
        out
    }

    /// Bytes currently held back. Never exceeds
    /// [`IrreversibleShieldScanner::carry_len`] once [`Self::push`] has
    /// returned.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// The report so far.
    pub fn report(&self) -> &ScanReport {
        &self.report
    }

    /// Flush the tail at end of stream.
    ///
    /// The stream is over, so every remaining position is decidable: what is
    /// held back cannot grow.
    pub fn finish(mut self) -> (Vec<u8>, ScanReport) {
        if self.scanner.is_noop() {
            return (std::mem::take(&mut self.pending), self.report);
        }
        let pending = std::mem::take(&mut self.pending);
        let (out, tail_report) = self.scanner.scan_all(&pending);
        self.report.absorb(&tail_report);
        (out, self.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three declared secrets of deliberately different lengths, one of which is
    /// a strict prefix of another so the longest-first rule has something to
    /// decide. The lengths are asserted rather than commented, so the fixtures
    /// below cannot drift away from the bound they exist to probe.
    fn secrets() -> Vec<Vec<u8>> {
        vec![
            b"sk-ant-api03-LONGEST-SECRET-VALUE-0001".to_vec(), // 38
            b"ghp_MEDIUM1234".to_vec(),                         // 14
            b"ghp_MED".to_vec(),                                // 7, a prefix of the above
        ]
    }

    fn scanner() -> IrreversibleShieldScanner {
        IrreversibleShieldScanner::new(secrets()).expect("valid patterns")
    }

    /// Byte-slice `contains`, written out because `[u8]` has no `contains`
    /// for a sub-slice. Calibrated by the two assertions in
    /// `t_the_contains_helper_is_not_vacuous` below — a helper that always
    /// returned `false` would make every "the plaintext survived" assertion in
    /// this module pass vacuously, which is the instrument-calibration rule.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() || needle.len() > haystack.len() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn t_the_contains_helper_is_not_vacuous() {
        assert!(contains(b"abcdef", b"cde"));
        assert!(contains(b"abcdef", b"abcdef"));
        assert!(contains(b"abcdef", b"a"));
        assert!(contains(b"abcdef", b"f"));
        assert!(!contains(b"abcdef", b"cdf"));
        assert!(!contains(b"abc", b"abcd"));
        assert!(!contains(b"abcdef", b""));
    }

    #[test]
    fn t_fixture_lengths_are_what_the_bound_tests_assume() {
        let s = secrets();
        assert_eq!(s[0].len(), 38);
        assert_eq!(s[1].len(), 14);
        assert_eq!(s[2].len(), 7);
        let sc = scanner();
        assert_eq!(sc.longest_pattern_len(), 38);
        assert_eq!(sc.carry_len(), 37);
        assert!(
            s[1].starts_with(&s[2]),
            "the prefix relation the longest-first rule needs"
        );
    }

    /// Malformed pattern sets are refused, and the boundary cases sit exactly AT
    /// and exactly ONE PAST each numeric ceiling, built from the constants.
    #[test]
    fn t_scanner_construction_bounds() {
        // Empty pattern: refused, with the offending index.
        assert_eq!(
            IrreversibleShieldScanner::new(vec![b"ok".to_vec(), Vec::new()]).unwrap_err(),
            ScannerError::EmptyPattern { index: 1 }
        );

        // Pattern length: exactly at the ceiling is accepted, one past refused.
        let at = vec![b'x'; MAX_PATTERN_BYTES];
        assert_eq!(at.len(), MAX_PATTERN_BYTES);
        assert!(IrreversibleShieldScanner::new(vec![at.clone()]).is_ok());
        let past = {
            let mut v = at;
            v.push(b'x');
            v
        };
        assert_eq!(past.len(), MAX_PATTERN_BYTES + 1);
        assert_eq!(
            IrreversibleShieldScanner::new(vec![past]).unwrap_err(),
            ScannerError::PatternTooLong {
                index: 0,
                len: MAX_PATTERN_BYTES + 1
            }
        );

        // Pattern count: exactly at the ceiling accepted, one past refused.
        let at_count: Vec<Vec<u8>> =
            (0..MAX_PATTERNS).map(|i| format!("p{i:08}").into_bytes()).collect();
        assert_eq!(at_count.len(), MAX_PATTERNS);
        assert!(IrreversibleShieldScanner::new(at_count.clone()).is_ok());
        let past_count = {
            let mut v = at_count;
            v.push(b"one-more".to_vec());
            v
        };
        assert_eq!(past_count.len(), MAX_PATTERNS + 1);
        assert_eq!(
            IrreversibleShieldScanner::new(past_count).unwrap_err(),
            ScannerError::TooManyPatterns {
                supplied: MAX_PATTERNS + 1
            }
        );

        // An empty set is a legitimate no-op, not an error.
        let empty = IrreversibleShieldScanner::new(Vec::new()).expect("empty set is legal");
        assert!(empty.is_noop());
        assert_eq!(empty.carry_len(), 0);
        let (out, report) = empty.scan_all(b"sk-ant-api03-LONGEST-SECRET-VALUE-0001");
        assert_eq!(out, b"sk-ant-api03-LONGEST-SECRET-VALUE-0001");
        assert_eq!(report.total_redactions(), 0);
    }

    /// Longest-first: `ghp_MEDIUM1234` must be redacted as ONE match, not as
    /// `ghp_MED` plus a forwarded `IUM1234` tail. This is the whole reason the
    /// match order is by descending length.
    #[test]
    fn t_longest_pattern_wins_over_its_own_prefix() {
        let sc = scanner();
        let (out, report) = sc.scan_all(b"x ghp_MEDIUM1234 y");
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, format!("x {REDACTION_MARKER_STR} y"));
        assert_eq!(report.total_redactions(), 1);
        assert_eq!(
            report.redactions_for(PatternId(1)),
            1,
            "the 14-byte pattern must own it"
        );
        assert_eq!(
            report.redactions_for(PatternId(2)),
            0,
            "the 7-byte prefix must not fire"
        );
        // Control: the short pattern alone still matches when the long one is
        // absent, so the assertion above is about precedence and not about the
        // short pattern being dead.
        let (out, report) = sc.scan_all(b"x ghp_MEDXX y");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("x {REDACTION_MARKER_STR}XX y")
        );
        assert_eq!(report.redactions_for(PatternId(2)), 1);
    }

    /// **The chunk-split sweep.** For every secret and every split position
    /// strictly inside it, a two-chunk stream must produce byte-identical output
    /// to the whole-buffer scan, and the plaintext must not appear in the
    /// concatenated stream output.
    ///
    /// The split positions are `1..len` by construction — derived from the
    /// pattern itself, so a pattern whose length changes re-derives its own
    /// probe set. The interesting ones are 1 (one byte before the first) and
    /// `len - 1` (one byte before the last), and both are in the range rather
    /// than hand-picked.
    #[test]
    fn t_split_inside_every_secret_at_every_position() {
        let sc = scanner();
        let mut positions_probed = 0usize;
        for secret in secrets() {
            let body = {
                let mut v = b"prefix ".to_vec();
                v.extend_from_slice(&secret);
                v.extend_from_slice(b" suffix");
                v
            };
            let (whole, whole_report) = sc.scan_all(&body);
            assert!(whole_report.total_redactions() >= 1);

            for split in 1..body.len() {
                let mut stream = sc.stream();
                let mut got = stream.push(&body[..split]);
                // The invariant, checked between the two halves of a split
                // secret — i.e. exactly when partial-match state is live.
                assert!(
                    stream.pending_len() <= sc.carry_len(),
                    "pending {} exceeded carry {} at split {split}",
                    stream.pending_len(),
                    sc.carry_len()
                );
                got.extend_from_slice(&stream.push(&body[split..]));
                let (tail, report) = stream.finish();
                got.extend_from_slice(&tail);
                assert_eq!(
                    got, whole,
                    "streaming disagreed with the whole-buffer scan at split {split}"
                );
                assert_eq!(report, whole_report, "report disagreed at split {split}");
                assert!(
                    !contains(&got, &secret),
                    "the plaintext survived a split at {split}"
                );
                positions_probed += 1;
            }
        }
        // A floor would be satisfied by the count after a deletion, so assert
        // the exact total. Derivation, transcribed independently of the
        // expression above: each body is `"prefix "` (7) + the secret (L) +
        // `" suffix"` (7), and the split range `1..body.len()` has
        // `body.len() - 1 = L + 13` members. So
        // (38 + 13) + (14 + 13) + (7 + 13) = 51 + 27 + 20 = 98.
        let expected: usize = secrets().iter().map(|s| 7 + s.len() + 7 - 1).sum();
        assert_eq!(positions_probed, expected);
        assert_eq!(expected, 98, "the split sweep lost rows");
    }

    /// A three-chunk split that puts a **single byte** in the middle of a
    /// secret, so two boundaries fall inside one pattern at once.
    #[test]
    fn t_secret_split_across_three_chunks() {
        let sc = scanner();
        let secret = &secrets()[0];
        let body = {
            let mut v = b"a".to_vec();
            v.extend_from_slice(secret);
            v.extend_from_slice(b"z");
            v
        };
        let (whole, _) = sc.scan_all(&body);
        for i in 1..body.len() - 1 {
            let mut stream = sc.stream();
            let mut got = stream.push(&body[..i]);
            got.extend_from_slice(&stream.push(&body[i..i + 1]));
            got.extend_from_slice(&stream.push(&body[i + 1..]));
            let (tail, _) = stream.finish();
            got.extend_from_slice(&tail);
            assert_eq!(got, whole, "three-chunk split at {i} disagreed");
        }
    }

    /// One byte at a time — the worst chunking there is — over a buffer holding
    /// every secret, adjacent secrets, and a near-miss.
    #[test]
    fn t_one_byte_chunks_agree_with_the_whole_buffer_scan() {
        let sc = scanner();
        let mut body = Vec::new();
        for s in secrets() {
            body.extend_from_slice(&s);
        }
        body.extend_from_slice(b"|");
        body.extend_from_slice(&secrets()[0][..secrets()[0].len() - 1]); // near-miss
        body.extend_from_slice(b"|ghp_MEDghp_MEDIUM1234|");
        let (whole, whole_report) = sc.scan_all(&body);

        let mut stream = sc.stream();
        let mut got = Vec::new();
        for byte in &body {
            got.extend_from_slice(&stream.push(&[*byte]));
            assert!(stream.pending_len() <= sc.carry_len());
        }
        let (tail, report) = stream.finish();
        got.extend_from_slice(&tail);
        assert_eq!(got, whole);
        assert_eq!(report, whole_report);
    }

    /// A pseudo-random chunking sweep. Deterministically seeded so a failure is
    /// reproducible, and differential against `scan_all` so the expectation is a
    /// second formulation rather than a transcription.
    #[test]
    fn t_random_chunkings_agree_with_the_whole_buffer_scan() {
        let sc = scanner();
        let mut body = Vec::new();
        for (i, s) in secrets().iter().enumerate() {
            body.extend_from_slice(format!("field{i}=").as_bytes());
            body.extend_from_slice(s);
            body.extend_from_slice(b";");
            // A near-miss: the secret with its last byte changed.
            let mut near = s.clone();
            *near.last_mut().unwrap() ^= 1;
            body.extend_from_slice(&near);
            body.extend_from_slice(b";");
        }
        let (whole, whole_report) = sc.scan_all(&body);

        // A 64-bit xorshift: no `rand` dependency, and fully reproducible.
        let mut state: u64 = 0x5DEE_CE66_D16D_16A1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for trial in 0..200 {
            let mut stream = sc.stream();
            let mut got = Vec::new();
            let mut at = 0usize;
            while at < body.len() {
                let take = 1 + (next() as usize % 9);
                let end = (at + take).min(body.len());
                got.extend_from_slice(&stream.push(&body[at..end]));
                assert!(stream.pending_len() <= sc.carry_len());
                at = end;
            }
            let (tail, report) = stream.finish();
            got.extend_from_slice(&tail);
            assert_eq!(got, whole, "random chunking trial {trial} disagreed");
            assert_eq!(
                report, whole_report,
                "random chunking trial {trial} report disagreed"
            );
        }
    }

    /// **The bounded-state probe.** A 1 MiB stream of near-matches keeps partial
    /// state live at almost every position. `pending_len()` must stay at or
    /// below `carry_len()` throughout, and the total emitted must equal the
    /// input (nothing matches, so nothing is redacted).
    ///
    /// This is the probe that distinguishes "retain a fixed tail" from "delay
    /// emission until no partial-match state is pending" — the latter buffers the
    /// whole megabyte.
    #[test]
    fn t_pending_state_is_bounded_on_a_hostile_stream() {
        let sc = scanner();
        // The longest secret minus its final byte, repeated: every repetition
        // starts a fresh partial match that never completes.
        let longest = secrets()[0].clone();
        let near = &longest[..longest.len() - 1];
        let mut stream = sc.stream();
        let mut emitted = 0usize;
        let mut fed = 0usize;
        let mut worst_pending = 0usize;
        while fed < 1024 * 1024 {
            emitted += stream.push(near).len();
            fed += near.len();
            worst_pending = worst_pending.max(stream.pending_len());
            assert!(
                stream.pending_len() <= sc.carry_len(),
                "pending {} exceeded carry {}",
                stream.pending_len(),
                sc.carry_len()
            );
        }
        let (tail, report) = stream.finish();
        emitted += tail.len();
        assert_eq!(emitted, fed, "bytes were lost or duplicated");
        assert_eq!(report.total_redactions(), 0, "a near-miss must not redact");
        // Positive control on the same axis: the probe really did keep state
        // live. If `worst_pending` were 0 the bound above would be satisfied by
        // a scan that buffers nothing, which would prove nothing.
        assert!(
            worst_pending > 0,
            "no partial-match state was ever live, so the bound was not exercised"
        );
    }

    /// A secret that appears twice, back to back, with a split between the two —
    /// the case where the tail carried from chunk 1 must both complete one match
    /// and begin the next.
    #[test]
    fn t_adjacent_repeats_of_one_secret() {
        let sc = scanner();
        let s = &secrets()[1];
        let mut body = s.clone();
        body.extend_from_slice(s);
        let (whole, whole_report) = sc.scan_all(&body);
        assert_eq!(whole_report.total_redactions(), 2);
        for split in 1..body.len() {
            let mut stream = sc.stream();
            let mut got = stream.push(&body[..split]);
            got.extend_from_slice(&stream.push(&body[split..]));
            let (tail, report) = stream.finish();
            got.extend_from_slice(&tail);
            assert_eq!(got, whole, "split {split}");
            assert_eq!(report.total_redactions(), 2, "split {split}");
        }
    }

    /// A pattern that straddles a multi-byte character's boundary. The redaction
    /// cuts the character; the surviving fragment is replaced rather than
    /// restored, which is the safe direction and is chosen here deliberately.
    #[test]
    fn t_pattern_straddling_a_multibyte_character() {
        // 'é' is 0xC3 0xA9. The pattern starts at its second byte.
        let sc = IrreversibleShieldScanner::new(vec![vec![0xA9, b'X', b'Y']]).unwrap();
        let text = "aéXYb";
        let (out, report) = sc.scan_str(text);
        assert_eq!(report.total_redactions(), 1);
        assert!(!out.contains("XY"), "the pattern survived: {out}");
        // The 0xC3 lead byte is now orphaned and appears as U+FFFD.
        assert!(
            out.contains('\u{fffd}'),
            "expected a replacement character in {out}"
        );
        assert!(out.starts_with('a') && out.ends_with('b'));
    }

    /// The report is the audit record, so it must carry ids and counts and
    /// nothing else. Asserted through `Debug`, which is what a log line renders.
    #[test]
    fn t_report_carries_no_plaintext() {
        let sc = scanner();
        let (_, report) = sc.scan_all(b"x sk-ant-api03-LONGEST-SECRET-VALUE-0001 y ghp_MEDIUM1234");
        let rendered = format!("{report:?}");
        for secret in secrets() {
            let as_text = String::from_utf8(secret).unwrap();
            assert!(
                !rendered.contains(&as_text),
                "the report rendered a secret value: {rendered}"
            );
        }
        assert_eq!(report.total_redactions(), 2);
        assert_eq!(report.matched_patterns(), vec![PatternId(0), PatternId(1)]);
        // A PatternId renders as an index, never as bytes.
        assert_eq!(PatternId(3).to_string(), "pattern:3");
    }

    /// Duplicate patterns collapse to the first index, so a caller that lists
    /// the same value twice does not get double counts.
    #[test]
    fn t_duplicate_patterns_collapse_to_the_first_index() {
        let sc = IrreversibleShieldScanner::new(vec![
            b"dup".to_vec(),
            b"other".to_vec(),
            b"dup".to_vec(),
        ])
        .unwrap();
        assert_eq!(sc.pattern_count(), 3);
        let (_, report) = sc.scan_all(b"dup dup");
        assert_eq!(report.total_redactions(), 2);
        assert_eq!(report.redactions_for(PatternId(0)), 2);
        assert_eq!(report.redactions_for(PatternId(2)), 0);
    }

    /// The marker is the same for every pattern, so the output cannot be used to
    /// tell which secret was there or how long it was. This is what "irreversible"
    /// means operationally.
    #[test]
    fn t_marker_destroys_value_and_length() {
        let sc = scanner();
        let (short, _) = sc.scan_all(&secrets()[2]);
        let (long, _) = sc.scan_all(&secrets()[0]);
        assert_eq!(
            short, long,
            "two secrets of different lengths must redact identically"
        );
        assert_eq!(short, REDACTION_MARKER);
    }
}
