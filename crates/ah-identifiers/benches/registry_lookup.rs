// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLK-AREQ5: deciding whether a token is a known identifier does not grow
//! with the number of registered identifiers.
//!
//! `bench_registry_lookup_is_independent_of_registry_size` holds one 200x60
//! screen of agent output fixed (its candidate tokens are extracted once)
//! and resolves every token against registries of 1 000, 10 000, 100 000,
//! 1 000 000 and 10 000 000 entries (the kinds in the proportions of the
//! realistic full size, `fixtures::RegistrySizes::FULL`). Every registry
//! holds the screen's identifiers, and its filler never changes what a screen
//! token names, so the screen's marks must be identical at every size (the
//! vacuity guard: they are also required to be non-empty and to include
//! every registry-backed kind). The test fails when the best per-token time
//! at any size exceeds the smallest registry's by more than
//! [`FLATNESS_LIMIT`].
//!
//! The negative control,
//! `bench_registry_lookup_negative_control_linear_scan_grows`, runs the same
//! measurement and the same check over a linear scan of the same entries,
//! which is the design CLK-AREQ5 rules out, and requires the check to reject
//! it. It first proves that the scan marks exactly what the registry marks,
//! so the two differ only in how they search.
//!
//! The main test also logs, without asserting, the commit lookups of the
//! registry's hashed fixed-length prefix against a sorted array searched by
//! binary search (the alternative prefix structure), for the screen's commit
//! tokens and for random registered prefixes that miss the cache.
//!
//! Run:
//!
//! ```text
//! just test-rust-package ah-identifiers          # with the crate's other tests
//! just test-rust-package-focused ah-identifiers --bench registry_lookup
//! scripts/run-test-suite.sh cargo nextest run -p ah-identifiers \
//!     --cargo-profile release --profile single --bench registry_lookup   # optimized
//! ```
//!
//! Each test writes its measurements to a log under `CARGO_TARGET_TMPDIR`
//! and names it in its failure message.

mod common;

use std::time::Duration;

use ah_identifiers::fixtures::{
    FixtureEntry, RegistrySizes, ScreenIdentifiers, WORKSPACE_ROOT, for_each_entry, hex,
    realistic_screen,
};
use ah_identifiers::hex_prefix::{HexPrefixIndex, HexToken};
use ah_identifiers::registry::{MIN_COMMIT_DIGITS, MIN_SESSION_DIGITS, normalize_session_spelling};
use ah_identifiers::token::{self, Candidate};
use ah_identifiers::{Kind, LookupContext, Registry, Scratch, fixtures};
use common::{BenchLog, best_of, fmt_ns};

/// Screen size of the benchmarks: a wide terminal full of output.
const COLS: usize = 200;
const ROWS: usize = 60;
const SEED: u64 = 0xC1C1;

/// The largest accepted ratio of the per-token time at any registry size to
/// the time at the smallest one. Set from measurement (see the spec's
/// "Measurements" section): the hashed lookups vary by at most 5 % between
/// 1 000 and 10 000 000 entries, even on a loaded host, while a scan grows
/// about sixfold from 1 000 to 10 000 entries and a binary search by its depth.
const FLATNESS_LIMIT: f64 = 1.25;

/// Interleaved measurement rounds (one screen pass per size per round). More
/// rounds lower the noise floor of each size's minimum.
const RUNS: usize = 200;

/// Anything that answers "which entries does this token name?".
trait Resolve {
    /// Resolve every candidate; return (tokens marked, entries named) as a
    /// checksum that two implementations must agree on.
    fn resolve_all(&self, candidates: &[Candidate<'_>]) -> (usize, usize);
}

impl Resolve for Registry {
    fn resolve_all(&self, candidates: &[Candidate<'_>]) -> (usize, usize) {
        let ctx = LookupContext::default();
        let mut scratch = Scratch::default();
        let mut entries = Vec::new();
        let (mut marked, mut named) = (0, 0);
        for candidate in candidates {
            entries.clear();
            if self.resolve(candidate, &ctx, &mut scratch, &mut entries).is_some() {
                marked += 1;
                named += entries.len();
            }
        }
        (marked, named)
    }
}

/// The design CLK-AREQ5 rules out: every lookup walks every entry. It applies
/// the registry's own token rules, so it marks exactly what the registry
/// marks (checked by the negative control) and differs only in the search.
#[derive(Default)]
struct LinearScan {
    files: Vec<String>,
    docs: Vec<(Kind, String)>,
    /// Lowercase hex of each commit.
    commits: Vec<String>,
    /// Lowercase hex of each session id, and its normalized spellings.
    sessions: Vec<(String, Vec<String>)>,
}

impl LinearScan {
    fn build(sizes: RegistrySizes, screen: &ScreenIdentifiers) -> Self {
        let mut scan = LinearScan::default();
        for_each_entry(sizes, screen, SEED, |entry| match entry {
            FixtureEntry::File(path) => scan.files.push(path.to_string()),
            FixtureEntry::Doc(kind, doc) => scan.docs.push((kind, doc.id.to_string())),
            FixtureEntry::Commit(id) => scan.commits.push(hex(id)),
            FixtureEntry::Session(id, spellings) => scan.sessions.push((
                hex(id),
                spellings
                    .iter()
                    .map(|s| {
                        let mut key = String::new();
                        normalize_session_spelling(s, &mut key);
                        key
                    })
                    .collect(),
            )),
        });
        scan
    }

    fn resolve(&self, candidate: &Candidate<'_>) -> usize {
        if candidate.url {
            return usize::MAX; // marked, no entries
        }
        let text = candidate.text;
        if text.contains([':', '@']) {
            let mut key = String::new();
            normalize_session_spelling(text, &mut key);
            let n = self.sessions.iter().filter(|(_, sp)| sp.contains(&key)).count();
            if n > 0 {
                return n;
            }
        }
        let (core, _) = token::split_location(text);
        if token::looks_like_path(core) {
            let mut norm = String::new();
            let full = if let Some(abs) = core.strip_prefix(WORKSPACE_ROOT) {
                abs.strip_prefix('/').map(|rel| token::normalize_rel_into(rel, &mut norm))
            } else if core.starts_with('/') || core.starts_with('~') {
                Some(false)
            } else if core.starts_with("./") || core.starts_with("../") {
                Some(token::normalize_rel_into(core, &mut norm))
            } else {
                None
            };
            let n = match full {
                Some(true) => self.files.iter().filter(|p| **p == norm).count(),
                Some(false) => 0,
                None if token::normalize_rel_into(core, &mut norm) => {
                    let suffix = |key: &str| {
                        let tail = format!("/{key}");
                        self.files.iter().filter(|p| **p == key || p.ends_with(&tail)).count()
                    };
                    match suffix(&norm) {
                        0 => norm
                            .strip_prefix("a/")
                            .or_else(|| norm.strip_prefix("b/"))
                            .map(suffix)
                            .unwrap_or(0),
                        n => n,
                    }
                }
                None => 0,
            };
            if n > 0 {
                return n;
            }
        }
        for (kind, shape) in [
            (
                Kind::Requirement,
                token::is_requirement_id as fn(&str) -> bool,
            ),
            (Kind::Milestone, token::is_milestone_id),
            (Kind::Issue, token::is_issue_id),
        ] {
            if shape(text) {
                let n = self.docs.iter().filter(|(k, id)| *k == kind && id == text).count();
                if n > 0 {
                    return n;
                }
            }
        }
        if text.len() >= MIN_COMMIT_DIGITS
            && text.len() <= 40
            && text.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let lower = text.to_ascii_lowercase();
            let n = self.commits.iter().filter(|c| c.starts_with(&lower)).count();
            if n > 0 {
                return n;
            }
        }
        if token::is_session_id_prefix(text, MIN_SESSION_DIGITS) {
            let digits: String =
                text.chars().filter(|c| *c != '-').collect::<String>().to_ascii_lowercase();
            return self.sessions.iter().filter(|(id, _)| id.starts_with(&digits)).count();
        }
        0
    }
}

impl Resolve for LinearScan {
    fn resolve_all(&self, candidates: &[Candidate<'_>]) -> (usize, usize) {
        let (mut marked, mut named) = (0, 0);
        for candidate in candidates {
            match self.resolve(candidate) {
                0 => {}
                usize::MAX => marked += 1,
                n => {
                    marked += 1;
                    named += n;
                }
            }
        }
        (marked, named)
    }
}

/// The fixed screen and its candidate tokens.
fn screen() -> (Vec<String>, ScreenIdentifiers) {
    realistic_screen(COLS, ROWS, SEED)
}

fn candidates(lines: &[String]) -> Vec<Candidate<'_>> {
    let mut out = Vec::new();
    for line in lines {
        token::candidates(line, &mut out);
    }
    out
}

/// One measured registry size.
struct Point {
    entries: usize,
    per_token_ns: f64,
    checksum: (usize, usize),
}

/// Measure `resolver` built at each size; `build` makes it.
///
/// Every size is built first, then measured in `rounds` interleaved rounds
/// (one pass over the screen per size per round), keeping each size's best
/// pass. Interleaving exposes every size to the same host conditions: a
/// burst of load, or the scheduler moving the thread to a slower core of a
/// hybrid CPU, then slows one round of every size instead of all of one
/// size's passes, which would fake growth (or hide it).
fn measure<R: Resolve>(
    sizes: &[usize],
    rounds: usize,
    candidates: &[Candidate<'_>],
    log: &mut BenchLog,
    label: &str,
    mut build: impl FnMut(RegistrySizes) -> R,
) -> Vec<Point> {
    let resolvers: Vec<R> =
        sizes.iter().map(|&total| build(RegistrySizes::scaled_to(total))).collect();
    let checksums: Vec<(usize, usize)> =
        resolvers.iter().map(|r| r.resolve_all(candidates)).collect();
    let mut best = vec![Duration::MAX; sizes.len()];
    for _ in 0..rounds {
        for (resolver, best) in resolvers.iter().zip(best.iter_mut()) {
            *best = (*best).min(best_of(1, || {
                std::hint::black_box(resolver.resolve_all(std::hint::black_box(candidates)));
            }));
        }
    }
    let mut points = Vec::new();
    for ((&total, best), checksum) in sizes.iter().zip(best).zip(checksums) {
        let per_token_ns = best.as_nanos() as f64 / candidates.len() as f64;
        log.line(format!(
            "{label:>12} {total:>10} entries: {} per token, {} per screen, marks={} entries={}",
            fmt_ns(per_token_ns),
            fmt_ns(best.as_nanos() as f64),
            checksum.0,
            checksum.1
        ));
        points.push(Point {
            entries: total,
            per_token_ns,
            checksum,
        });
    }
    points
}

/// The CLK-AREQ5 check: no size's per-token time exceeds the smallest
/// size's by more than [`FLATNESS_LIMIT`].
fn check_flat(points: &[Point]) -> Result<(), String> {
    let base = &points[0];
    for point in &points[1..] {
        let ratio = point.per_token_ns / base.per_token_ns;
        if ratio > FLATNESS_LIMIT {
            return Err(format!(
                "per-token time grew {ratio:.2}x from {} to {} entries ({} -> {}); limit {FLATNESS_LIMIT}x",
                base.entries,
                point.entries,
                fmt_ns(base.per_token_ns),
                fmt_ns(point.per_token_ns)
            ));
        }
    }
    Ok(())
}

#[test]
fn bench_registry_lookup_is_independent_of_registry_size() {
    let mut log = BenchLog::create("bench_registry_lookup_is_independent_of_registry_size");
    let (lines, ids) = screen();
    let candidates = candidates(&lines);
    log.line(format!(
        "screen {COLS}x{ROWS}: {} candidate tokens",
        candidates.len()
    ));

    let sizes = [1_000, 10_000, 100_000, 1_000_000, 10_000_000];
    let points = measure(&sizes, RUNS, &candidates, &mut log, "registry", |s| {
        fixtures::build_registry(s, &ids, SEED)
    });

    // Vacuity guard: the screen is marked, by every registry-backed kind,
    // and identically at every size.
    let first = points[0].checksum;
    assert!(
        first.0 > 100,
        "too few marks ({first:?}); {}",
        log.describe()
    );
    for point in &points {
        assert_eq!(
            point.checksum,
            first,
            "marks changed with registry size at {} entries; {}",
            point.entries,
            log.describe()
        );
    }
    let registry = fixtures::build_registry(RegistrySizes::scaled_to(sizes[0]), &ids, SEED);
    let mut kinds = std::collections::BTreeSet::new();
    let mut scratch = Scratch::default();
    let mut entries = Vec::new();
    for candidate in &candidates {
        if let Some(kind) = registry.resolve(
            candidate,
            &LookupContext::default(),
            &mut scratch,
            &mut entries,
        ) {
            kinds.insert(kind);
        }
    }
    assert_eq!(
        kinds.len(),
        Kind::ALL.len(),
        "kinds marked: {kinds:?}; {}",
        log.describe()
    );

    // Informational: the alternative prefix structure for abbreviated
    // commits, hot and cold.
    let commit_tokens: Vec<Candidate<'_>> = candidates
        .iter()
        .filter(|c| {
            (MIN_COMMIT_DIGITS..=40).contains(&c.text.len())
                && c.text.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .copied()
        .collect();
    log_commit_structures(&sizes, &commit_tokens, &ids, &mut log);

    if let Err(e) = check_flat(&points) {
        panic!("{e}; {}", log.describe());
    }
}

#[test]
fn bench_registry_lookup_negative_control_linear_scan_grows() {
    let mut log = BenchLog::create("bench_registry_lookup_negative_control_linear_scan_grows");
    let (lines, ids) = screen();
    let candidates = candidates(&lines);

    // The scan marks exactly what the registry marks.
    let sizes = RegistrySizes::scaled_to(1_000);
    let scan = LinearScan::build(sizes, &ids);
    let registry = fixtures::build_registry(sizes, &ids, SEED);
    assert_eq!(
        scan.resolve_all(&candidates),
        registry.resolve_all(&candidates),
        "the linear scan must mark what the registry marks; {}",
        log.describe()
    );

    // The same measurement and check, over two orders of magnitude (a scan
    // of 10 000 000 entries per token would take minutes).
    let points = measure(
        &[1_000, 10_000, 100_000],
        3,
        &candidates,
        &mut log,
        "linear scan",
        |s| LinearScan::build(s, &ids),
    );
    match check_flat(&points) {
        Err(e) => log.line(format!("rejected as required: {e}")),
        Ok(()) => panic!(
            "the flatness check accepted a linear scan, so it cannot detect growth; {}",
            log.describe()
        ),
    }
}

/// Log, per registry size, the best per-token time of the two candidate
/// structures for abbreviated commits: the hashed fixed-length prefix the
/// registry uses ([`HexPrefixIndex`]) and a sorted array searched by binary
/// search. Two token sets: the screen's commit tokens (the same keys on
/// every scan, as on a live screen, so their cache lines stay hot) and 4 096
/// 7-digit prefixes of random registered commits (each probe a different
/// part of the structure, the cold case).
fn log_commit_structures(
    sizes: &[usize],
    screen_tokens: &[Candidate<'_>],
    ids: &ScreenIdentifiers,
    log: &mut BenchLog,
) {
    let parse = |text: &str| HexToken::parse(text).expect("hex token");
    let screen: Vec<HexToken> = screen_tokens.iter().map(|c| parse(c.text)).collect();
    for &total in sizes {
        let mut commits: Vec<[u8; 20]> = Vec::new();
        for_each_entry(RegistrySizes::scaled_to(total), ids, SEED, |entry| {
            if let FixtureEntry::Commit(id) = entry {
                commits.push(id.try_into().expect("20-byte commit"));
            }
        });
        let mut index = HexPrefixIndex::new(20, MIN_COMMIT_DIGITS);
        for id in &commits {
            index.insert(id).expect("20-byte commit");
        }
        let mut rng = fixtures::Rng::new(SEED);
        let cold: Vec<HexToken> = (0..4096)
            .map(|_| parse(&hex(&commits[rng.below(commits.len())])[..MIN_COMMIT_DIGITS]))
            .collect();
        commits.sort_unstable();
        let sorted_lookup = |token: &HexToken| -> usize {
            let digits: Vec<u8> = (0..token.len()).map(|i| token.digit(i)).collect();
            // Lower bound of the prefix: the digits padded with zeros.
            let mut low = [0u8; 20];
            for (i, d) in digits.iter().enumerate() {
                low[i / 2] |= if i % 2 == 0 { d << 4 } else { *d };
            }
            let start = commits.partition_point(|c| *c < low);
            commits[start..]
                .iter()
                .take_while(|c| {
                    digits.iter().enumerate().all(|(i, d)| {
                        let nibble = if i % 2 == 0 {
                            c[i / 2] >> 4
                        } else {
                            c[i / 2] & 0x0f
                        };
                        nibble == *d
                    })
                })
                .count()
        };
        let mut found = Vec::new();
        let mut time = |tokens: &[HexToken], hashed: bool| {
            let best = best_of(RUNS, || {
                for token in tokens {
                    if hashed {
                        found.clear();
                        index.lookup(std::hint::black_box(token), &mut found);
                        std::hint::black_box(&found);
                    } else {
                        std::hint::black_box(sorted_lookup(std::hint::black_box(token)));
                    }
                }
            });
            fmt_ns(best.as_nanos() as f64 / tokens.len().max(1) as f64)
        };
        let (hash_screen, hash_cold) = (time(&screen, true), time(&cold, true));
        let (sorted_screen, sorted_cold) = (time(&screen, false), time(&cold, false));
        log.line(format!(
            "commits {:>9}: hashed prefix {hash_screen} (screen) {hash_cold} (cold); sorted array {sorted_screen} (screen) {sorted_cold} (cold)",
            commits.len()
        ));
    }
}
