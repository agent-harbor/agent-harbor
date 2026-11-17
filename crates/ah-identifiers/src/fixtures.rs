// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic synthetic registries and realistic agent-output screens, for
//! the benchmarks of CLK-AREQ5 (`benches/`) and for measurements in other
//! crates. Enabled by the `fixtures` feature; production code never uses it.
//!
//! The screens imitate what an agent's TUI shows: tool-call rows under agent
//! glyphs, prose citing paths, requirement, milestone and issue ids, commits
//! and sessions, `cargo` diagnostics, a diff, URLs, code fragments, and
//! near-misses of every kind (`deadbeef`, `M99`, `CLK-AREQ99`, missing
//! paths). Every identifier a screen cites is in [`ScreenIdentifiers`], which
//! [`build_registry`] inserts into a registry of any size. Filler entries are
//! chosen so they never change what a screen token names (no filler file
//! shares a screen basename, no filler commit or session shares a screen
//! prefix): the screen's marks are identical at every registry size, so a
//! benchmark that grows the registry measures the lookup, not a growing
//! answer.

use crate::kind::Kind;
use crate::registry::{DocTarget, MIN_COMMIT_DIGITS, MIN_SESSION_DIGITS, Registry};

/// The workspace root of every fixture registry.
pub const WORKSPACE_ROOT: &str = "/home/dev/ah/agent-harbor";

/// Bytes of a fixture commit id (SHA-1).
pub const COMMIT_BYTES: usize = 20;

/// Entries per kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrySizes {
    /// Workspace files.
    pub files: usize,
    /// Milestone, issue and requirement ids together.
    pub docs: usize,
    /// Commits.
    pub commits: usize,
    /// Sessions.
    pub sessions: usize,
}

impl RegistrySizes {
    /// The realistic full size of CLK1: a workspace file index of 100 000
    /// paths, 10 000 milestone, issue and requirement ids, 1 000 000 commits
    /// and 10 000 sessions.
    pub const FULL: RegistrySizes = RegistrySizes {
        files: 100_000,
        docs: 10_000,
        commits: 1_000_000,
        sessions: 10_000,
    };

    /// Total entries.
    pub fn total(&self) -> usize {
        self.files + self.docs + self.commits + self.sessions
    }

    /// `total` entries split in the proportions of [`Self::FULL`], each kind
    /// at least 1.
    pub fn scaled_to(total: usize) -> RegistrySizes {
        let full = Self::FULL;
        let share =
            |n: usize| ((n as f64 / full.total() as f64) * total as f64).round().max(1.0) as usize;
        let files = share(full.files);
        let docs = share(full.docs);
        let sessions = share(full.sessions);
        let commits = total.saturating_sub(files + docs + sessions).max(1);
        RegistrySizes {
            files,
            docs,
            commits,
            sessions,
        }
    }
}

/// A small deterministic PRNG (xorshift64*), so fixtures are identical on
/// every run and need no dependency.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with `seed` (0 is replaced by a fixed constant).
    pub fn new(seed: u64) -> Self {
        Rng(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// Fill `out` with random bytes.
    pub fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    /// One element of `items`.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// The identifiers a fixture screen cites.
#[derive(Clone, Debug, Default)]
pub struct ScreenIdentifiers {
    /// Workspace-relative files.
    pub files: Vec<String>,
    /// Milestone, issue and requirement definitions.
    pub docs: Vec<(Kind, DocTarget)>,
    /// Commit ids.
    pub commits: Vec<[u8; COMMIT_BYTES]>,
    /// Session ids with their linking spellings.
    pub sessions: Vec<([u8; 16], Vec<String>)>,
}

/// Lowercase hex digits of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The first `digits` (at most 8) hex digits of `id`, as a number.
fn leading_digits(id: &[u8], digits: usize) -> u32 {
    u32::from_be_bytes([id[0], id[1], id[2], id[3]]) >> (4 * (8 - digits))
}

fn uuid_text(id: &[u8; 16]) -> String {
    let h = hex(id);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The identifiers every fixture screen cites, and the phrases that cite
/// them (each phrase is one or more tokens as an agent prints them).
fn screen_identifiers(rng: &mut Rng) -> (ScreenIdentifiers, Vec<String>) {
    let mut ids = ScreenIdentifiers::default();
    let mut phrases = Vec::new();

    let files = [
        "crates/ah-identifiers/src/registry.rs",
        "crates/ah-identifiers/src/lib.rs",
        "crates/ah-recorder/src/lib.rs",
        "crates/ah-recorder/src/link_resolver.rs",
        "crates/ah-recorder/src/passthrough_recorder.rs",
        "crates/ah-tui/src/click_to_open.rs",
        "crates/ah-tui/src/switchable.rs",
        "crates/ah-rest-api-contract/src/link_map.rs",
        "webui/shared/src/lib/hit-test.ts",
        "webui/app/src/lib/terminal-smart-links.ts",
        "specs/Clickable-Identifiers.md",
        "milestones/2026-11-16-Clickable-Identifiers.milestones.org",
        "Cargo.toml",
        "crates/ah-recorder/Cargo.toml",
        "Justfile",
    ];
    for file in files {
        ids.files.push(file.to_string());
    }
    phrases.extend(
        [
            "crates/ah-identifiers/src/registry.rs",
            "crates/ah-recorder/src/link_resolver.rs:351:5",
            "src/passthrough_recorder.rs:1934",
            "click_to_open.rs",
            "lib.rs",
            "./crates/ah-tui/src/switchable.rs",
            "/home/dev/ah/agent-harbor/crates/ah-rest-api-contract/src/link_map.rs:42",
            "webui/shared/src/lib/hit-test.ts",
            "terminal-smart-links.ts(120)",
            "specs/Clickable-Identifiers.md#L78",
            "Cargo.toml",
            "milestones/2026-11-16-Clickable-Identifiers.milestones.org",
            "Justfile",
            "--- a/crates/ah-recorder/src/lib.rs",
            "+++ b/crates/ah-recorder/src/lib.rs",
            "Read(crates/ah-tui/src/click_to_open.rs)",
            "Edit(crates/ah-recorder/Cargo.toml)",
            "--> crates/ah-identifiers/src/lib.rs:12:9",
        ]
        .map(String::from),
    );

    let docs: [(Kind, &str, &str); 8] = [
        (
            Kind::Requirement,
            "CLK-AREQ5",
            "specs/Clickable-Identifiers.md",
        ),
        (
            Kind::Requirement,
            "CLK-AREQ9",
            "specs/Clickable-Identifiers.md",
        ),
        (
            Kind::Requirement,
            "TLINK-AREQ7",
            "specs/WebUI-Terminal-Links.md",
        ),
        (
            Kind::Milestone,
            "CLK1",
            "milestones/2026-11-16-Clickable-Identifiers.milestones.org",
        ),
        (
            Kind::Milestone,
            "M6",
            "milestones/2026-11-05-WebUI-Terminal-Links.milestones.org",
        ),
        (
            Kind::Milestone,
            "M6",
            "milestones/2026-11-06-Session-Handles.milestones.org",
        ),
        (
            Kind::Issue,
            "2026-09-26-review-run-hangs-when-a-reviewer-agent-exits-nonzero",
            "issues/2026-09-26-review-run-hangs-when-a-reviewer-agent-exits-nonzero.org",
        ),
        (
            Kind::Issue,
            "2026-11-05-session-file-content-refuses-unchanged-files",
            "issues/2026-11-05-session-file-content-refuses-unchanged-files.org",
        ),
    ];
    for (kind, id, file) in docs {
        ids.docs.push((
            kind,
            DocTarget {
                id: id.into(),
                file: file.into(),
                line: 1,
            },
        ));
    }
    phrases.extend(
        [
            "CLK-AREQ5",
            "(CLK-AREQ9)",
            "TLINK-AREQ7,",
            "CLK1:",
            "M6",
            "2026-09-26-review-run-hangs-when-a-reviewer-agent-exits-nonzero",
            "2026-11-05-session-file-content-refuses-unchanged-files.",
        ]
        .map(String::from),
    );

    for _ in 0..6 {
        let mut id = [0u8; COMMIT_BYTES];
        rng.fill(&mut id);
        let h = hex(&id);
        phrases.push(h[..7].to_string());
        phrases.push(format!("{}:", &h[..10]));
        phrases.push(h.clone());
        ids.commits.push(id);
    }

    for n in 0..4 {
        let mut id = [0u8; 16];
        rng.fill(&mut id);
        let name = format!("clk-impl-{n}@clk-mgr");
        let handle = format!("nixos-ci-bare-004:{name}");
        let text = uuid_text(&id);
        phrases.push(text[..8].to_string());
        phrases.push(format!("({})", &text[..13]));
        phrases.push(text);
        phrases.push(handle.clone());
        phrases.push(name.clone());
        ids.sessions.push((id, vec![handle, name]));
    }
    (ids, phrases)
}

/// Words, code and near-misses around the identifiers.
const PROSE: &[&str] = &[
    "the",
    "registry",
    "lookup",
    "returns",
    "every",
    "candidate",
    "token",
    "and",
    "then",
    "I'll",
    "update",
    "fix",
    "test",
    "in",
    "so",
    "that",
    "marks",
    "follow",
    "screen",
    "after",
    "each",
    "chunk",
    "we",
    "need",
    "to",
    "check",
    "this",
    "is",
    "not",
    "a",
    "file",
    "with",
    "which",
    "now",
    "passes;",
    "failing",
    "because",
    "Let",
    "me",
    "look",
    "at",
    "Done.",
    "Running",
    "tests…",
    "error[E0308]:",
    "mismatched",
    "types",
    "warning:",
    "unused",
    "variable:",
    "`x`",
    "Compiling",
    "Finished",
    "`dev`",
    "profile",
    "[unoptimized",
    "+",
    "debuginfo]",
    "target(s)",
    "in",
    "12.34s",
    "42",
    "3000",
    "0.5",
    "v0.6.17",
    "1/3",
    "100%",
    "OK",
    "✓",
    "✗",
];

const CODE: &[&str] = &[
    "fn",
    "let",
    "mut",
    "x.y.z",
    "term.write(data)",
    "this.state",
    "console.log(err)",
    "Vec<String>",
    "HashMap::new()",
    "self.index.get(&key)",
    "Option<&str>",
    "=>",
    "{",
    "}",
    "&mut",
    "impl",
    "pub",
    "struct",
    "Registry",
    "process.env.HOME",
    "window.location.href",
];

const NEAR_MISSES: &[&str] = &[
    "deadbeef",
    "cafe1234",
    "0123456789abcdef",
    "M99",
    "CLK-AREQ99",
    "src/missing/file.rs",
    "missing.rs:12",
    "--verbose",
    "-p",
    "ah-identifiers",
    "localhost:3000",
    "Cargo.toml:dependencies",
    "xhttps://example.com/src/lib.rs",
    "2026-01-01-no-such-issue",
    "nixos-ci-bare-004:no-such-session",
    "@nobody",
];

const URLS: &[&str] = &[
    "https://github.com/agent-harbor/agent-harbor/pull/1234.",
    "(https://docs.rs/ahash/latest/ahash/)",
    "http://localhost:3001/tasks/1b2c3d4e",
];

const LINE_PREFIXES: &[&str] = &["⏺ ", "  ⎿  ", "│ ", "+ ", "- ", "   ", "● ", "", "  "];

/// A screen of `rows` rows of at most `cols` chars each, imitating agent
/// output, and the identifiers it cites. Deterministic for a given `seed`.
pub fn realistic_screen(cols: usize, rows: usize, seed: u64) -> (Vec<String>, ScreenIdentifiers) {
    let mut rng = Rng::new(seed);
    let (ids, id_phrases) = screen_identifiers(&mut rng);
    let mut lines = Vec::with_capacity(rows);
    for _ in 0..rows {
        let mut line = String::from(*rng.pick(LINE_PREFIXES));
        let mut len = line.chars().count();
        loop {
            let roll = rng.below(100);
            let phrase: &str = match roll {
                0..=17 => rng.pick(&id_phrases).as_str(),
                18..=24 => rng.pick::<&str>(NEAR_MISSES),
                25..=26 => rng.pick::<&str>(URLS),
                27..=39 => rng.pick::<&str>(CODE),
                _ => rng.pick::<&str>(PROSE),
            };
            let phrase_len = phrase.chars().count();
            if len + 1 + phrase_len > cols {
                break;
            }
            if len > 0 && !line.ends_with(' ') {
                line.push(' ');
                len += 1;
            }
            line.push_str(phrase);
            len += phrase_len;
        }
        lines.push(line);
    }
    (lines, ids)
}

/// One registry entry a fixture produces.
#[derive(Clone, Copy, Debug)]
pub enum FixtureEntry<'a> {
    /// A workspace-relative file.
    File(&'a str),
    /// A milestone, issue or requirement definition.
    Doc(Kind, &'a DocTarget),
    /// A commit id.
    Commit(&'a [u8]),
    /// A session id with its linking spellings.
    Session(&'a [u8], &'a [&'a str]),
}

/// A registry of `sizes` entries holding every identifier of `screen` plus
/// deterministic filler that never changes what a screen token names.
pub fn build_registry(sizes: RegistrySizes, screen: &ScreenIdentifiers, seed: u64) -> Registry {
    let mut reg = Registry::new(WORKSPACE_ROOT, COMMIT_BYTES);
    reg.reserve(sizes.files, sizes.docs, sizes.commits, sizes.sessions);
    for_each_entry(sizes, screen, seed, |entry| {
        match entry {
            FixtureEntry::File(path) => reg.add_file(path).map(drop),
            FixtureEntry::Doc(kind, doc) => reg.add_doc(kind, doc.clone()).map(drop),
            FixtureEntry::Commit(id) => reg.add_commit(id).map(drop),
            FixtureEntry::Session(id, spellings) => reg.add_session(id, spellings).map(drop),
        }
        .expect("fixture entries are valid")
    });
    reg
}

/// Produce the entries of the registry [`build_registry`] builds, in the
/// same order, so another structure (a benchmark's baseline) can hold
/// exactly the same identifiers.
pub fn for_each_entry(
    sizes: RegistrySizes,
    screen: &ScreenIdentifiers,
    seed: u64,
    mut add: impl FnMut(FixtureEntry<'_>),
) {
    let mut rng = Rng::new(seed ^ 0x5EED);

    for file in &screen.files {
        add(FixtureEntry::File(file));
    }
    // Filler files: unique basenames (`f<n>.rs`) under nested directories, so
    // no filler shares a basename or suffix with a screen file.
    for n in 0..sizes.files.saturating_sub(screen.files.len()) {
        let path = format!("crates/gen-{}/src/m{}/f{n}.rs", n / 997, (n / 31) % 37);
        add(FixtureEntry::File(&path));
    }

    for (kind, doc) in &screen.docs {
        add(FixtureEntry::Doc(*kind, doc));
    }
    // Filler ids: requirement ids in a namespace and milestone ids with a
    // letter no screen id uses, issue stems with a date no screen issue has.
    for n in 0..sizes.docs.saturating_sub(screen.docs.len()) {
        let (kind, id) = match n % 3 {
            0 => (Kind::Requirement, format!("GEN-AREQ{n}")),
            1 => (Kind::Milestone, format!("Q{n}")),
            _ => (Kind::Issue, format!("2025-01-01-generated-issue-{n}")),
        };
        let doc = DocTarget {
            id: id.into(),
            file: format!("milestones/gen-{}.milestones.org", n / 50).into(),
            line: (n % 500) as u32 + 1,
        };
        add(FixtureEntry::Doc(kind, &doc));
    }

    let commit_prefixes: Vec<u32> =
        screen.commits.iter().map(|id| leading_digits(id, MIN_COMMIT_DIGITS)).collect();
    for id in &screen.commits {
        add(FixtureEntry::Commit(id));
    }
    let mut id = [0u8; COMMIT_BYTES];
    let mut added = 0usize;
    while added < sizes.commits.saturating_sub(screen.commits.len()) {
        rng.fill(&mut id);
        if commit_prefixes.contains(&leading_digits(&id, MIN_COMMIT_DIGITS)) {
            continue;
        }
        add(FixtureEntry::Commit(&id));
        added += 1;
    }

    let session_prefixes: Vec<u32> = screen
        .sessions
        .iter()
        .map(|(id, _)| leading_digits(id, MIN_SESSION_DIGITS))
        .collect();
    for (id, spellings) in &screen.sessions {
        let spellings: Vec<&str> = spellings.iter().map(String::as_str).collect();
        add(FixtureEntry::Session(id, &spellings));
    }
    let mut sid = [0u8; 16];
    let mut added = 0usize;
    while added < sizes.sessions.saturating_sub(screen.sessions.len()) {
        rng.fill(&mut sid);
        if session_prefixes.contains(&leading_digits(&sid, MIN_SESSION_DIGITS)) {
            continue;
        }
        let name = format!("gen-session-{added}@gen-mgr");
        let handle = format!("gen-host-{}:{name}", added % 16);
        add(FixtureEntry::Session(
            &sid,
            &[handle.as_str(), name.as_str()],
        ));
        added += 1;
    }
}
