// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The adapter-thinness analyzer: a small lexer for Rust, Swift and C, and
//! the counting rules README.md (beside this file) documents.
//!
//! It is deliberately a text analysis. The FSKit adapter is half Swift, which
//! `cargo test` cannot compile, and the WinFsp adapter compiles only on
//! Windows; a lexer that understands comments, string literals and bracket
//! nesting is enough to count the sites the milestone asks for, on every
//! host, from the same source the adapters build from. Perfection in parsing
//! is not the goal — a stable, monotonic count is: the same source always
//! gives the same numbers, and adding a discarded core result always adds
//! one.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// What is measured.
// ---------------------------------------------------------------------------

/// A source language the analyzer lexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Swift,
    C,
}

impl Lang {
    /// The language of a source file, by extension; `None` for files the
    /// analyzer does not measure (plists, entitlements, module maps).
    pub fn of(path: &Path) -> Option<Lang> {
        match path.extension()?.to_str()? {
            "rs" => Some(Lang::Rust),
            "swift" => Some(Lang::Swift),
            "c" | "h" => Some(Lang::C),
            _ => None,
        }
    }
}

/// One directory of an adapter's sources, measured recursively.
pub struct Part {
    pub name: &'static str,
    pub dir: &'static str,
}

/// An adapter and the directories that make it up.
pub struct Adapter {
    pub name: &'static str,
    pub parts: &'static [Part],
}

/// The three platform adapters. A part is a crate's `src/` (so `tests/`,
/// `benches/` and `build.rs` are not adapter code) or, for FSKit, the
/// extension's Swift/C source directory. FSKit includes the FFI translation
/// layer (`agentharborfs-ffi`), which only the FSKit adapter traverses: the
/// 2026-07-30 audit counted it with the adapter, and M0's swallows were there.
pub const ADAPTERS: &[Adapter] = &[
    Adapter {
        name: "fuse",
        parts: &[Part {
            name: "fuse-host",
            dir: "crates/agentharborfs-fuse-host/src",
        }],
    },
    Adapter {
        name: "winfsp",
        parts: &[Part {
            name: "winfsp-host",
            dir: "crates/agentharborfs-winfsp-host/src",
        }],
    },
    Adapter {
        name: "fskit",
        parts: &[
            Part {
                name: "extension",
                dir: "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension",
            },
            Part {
                name: "ffi",
                dir: "crates/agentharborfs-ffi/src",
            },
            Part {
                name: "fskit-bridge",
                dir: "crates/agentharborfs-fskit-bridge/src",
            },
            Part {
                name: "fskit-host",
                dir: "crates/agentharborfs-fskit-host/src",
            },
            Part {
                name: "fskit-sys",
                dir: "crates/agentharborfs-fskit-sys/src",
            },
            Part {
                name: "fskit-unified",
                dir: "crates/agentharborfs-fskit-unified/src",
            },
        ],
    },
];

/// The core crate's sources, whose `impl FsCore` blocks list the methods a
/// Rust core call names.
const FSCORE_SOURCES: &str = "crates/agentharborfs-core/src";

/// The per-file (and summed) metric.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    /// Source files measured.
    pub files: usize,
    /// Physical lines outside test code (blank and comment lines included),
    /// the unit the 2026-07-30 audit used.
    pub non_test_lines: usize,
    /// Lines outside test code that hold code: not blank, not comment-only.
    pub non_test_code_lines: usize,
    /// Calls into the core: `FsCore` methods and `af_*` FFI entry points.
    pub core_call_sites: usize,
    /// Branches on path class, error class or existence.
    pub decision_sites: usize,
    /// Core calls whose result is discarded or swallowed.
    pub swallow_sites: usize,
}

impl Metrics {
    fn add(&mut self, other: &Metrics) {
        self.files += other.files;
        self.non_test_lines += other.non_test_lines;
        self.non_test_code_lines += other.non_test_code_lines;
        self.core_call_sites += other.core_call_sites;
        self.decision_sites += other.decision_sites;
        self.swallow_sites += other.swallow_sites;
    }
}

/// A swallow site within one source text: its line and the rule that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSite {
    pub line: usize,
    pub rule: &'static str,
}

/// The analysis of one source text.
#[derive(Debug, Default)]
pub struct FileAnalysis {
    pub metrics: Metrics,
    /// One entry per swallowed core call, in source order.
    pub swallows: Vec<LineSite>,
    /// The line of each decision site, in source order.
    pub decisions: Vec<usize>,
    /// Out-of-line test modules (`#[cfg(test)] mod name;`) whose files are
    /// test code too.
    pub test_modules: Vec<String>,
}

/// A swallow site in the repository, for the test's listing.
#[derive(Debug, Clone)]
pub struct Site {
    /// Repository-relative path, with `/` separators.
    pub file: String,
    pub line: usize,
    pub rule: &'static str,
    /// The source line, trimmed.
    pub text: String,
}

/// One adapter's measurement.
#[derive(Debug)]
pub struct AdapterReport {
    pub name: &'static str,
    pub total: Metrics,
    pub parts: Vec<(&'static str, Metrics)>,
    pub swallow_sites: Vec<Site>,
}

// ---------------------------------------------------------------------------
// Lexer.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ident,
    Num,
    /// A string or character literal; its text is `"`.
    Str,
    Punct,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: Kind,
    text: String,
    line: usize,
}

/// Two-character operators kept as one token, so `!=` is not `!` then `=`.
const TWO_CHAR_OPS: &[&str] = &[
    "::", "=>", "==", "!=", "->", "&&", "||", "<=", ">=", "..", "??",
];

struct Lexer<'a> {
    s: &'a [char],
    i: usize,
    line: usize,
    lang: Lang,
    toks: Vec<Tok>,
    /// `code[line]`: the line holds something other than whitespace and comments.
    code: Vec<bool>,
}

impl Lexer<'_> {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.s.get(self.i + ahead).copied()
    }

    fn mark(&mut self) {
        if self.line >= self.code.len() {
            self.code.resize(self.line + 1, false);
        }
        self.code[self.line] = true;
    }

    /// Advances one character, counting lines and marking them as code.
    fn bump_code(&mut self) {
        if self.peek(0) == Some('\n') {
            self.line += 1;
        }
        self.i += 1;
        if self.i < self.s.len() && self.s[self.i] != '\n' {
            self.mark();
        }
    }

    fn push(&mut self, kind: Kind, text: String, line: usize) {
        self.toks.push(Tok { kind, text, line });
    }

    fn run(mut self) -> (Vec<Tok>, Vec<bool>) {
        while let Some(c) = self.peek(0) {
            if c == '\n' {
                self.line += 1;
                self.i += 1;
            } else if c.is_whitespace() {
                self.i += 1;
            } else if c == '/' && self.peek(1) == Some('/') {
                while self.peek(0).is_some_and(|c| c != '\n') {
                    self.i += 1;
                }
            } else if c == '/' && self.peek(1) == Some('*') {
                self.block_comment();
            } else {
                self.mark();
                self.token(c);
            }
        }
        (self.toks, self.code)
    }

    fn block_comment(&mut self) {
        // Rust and Swift nest block comments; C does not.
        let nests = self.lang != Lang::C;
        let mut depth = 1;
        self.i += 2;
        while depth > 0 {
            match (self.peek(0), self.peek(1)) {
                (None, _) => break,
                (Some('\n'), _) => {
                    self.line += 1;
                    self.i += 1;
                }
                (Some('/'), Some('*')) if nests => {
                    depth += 1;
                    self.i += 2;
                }
                (Some('*'), Some('/')) => {
                    depth -= 1;
                    self.i += 2;
                }
                _ => self.i += 1,
            }
        }
    }

    fn token(&mut self, c: char) {
        let line = self.line;
        if self.lang == Lang::C && c == '#' && self.at_line_start() {
            // A preprocessor line, with its backslash continuations.
            while let Some(c) = self.peek(0) {
                if c == '\n' && self.i > 0 && self.s[self.i - 1] != '\\' {
                    break;
                }
                self.bump_code();
            }
        } else if c == '"' {
            self.string();
            self.push(Kind::Str, "\"".into(), line);
        } else if c == '\'' && self.lang != Lang::Swift {
            if self.char_literal() {
                self.push(Kind::Str, "\"".into(), line);
            } else {
                // A Rust lifetime or label: the quote, then its identifier.
                self.i += 1;
                self.push(Kind::Punct, "'".into(), line);
            }
        } else if c == '#' && self.lang == Lang::Swift && self.raw_swift_string_ahead() {
            self.raw_swift_string();
            self.push(Kind::Str, "\"".into(), line);
        } else if c.is_alphabetic() || c == '_' {
            let start = self.i;
            while self.peek(0).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                self.i += 1;
            }
            let text: String = self.s[start..self.i].iter().collect();
            if self.lang == Lang::Rust && self.rust_literal_prefix(&text) {
                self.push(Kind::Str, "\"".into(), line);
            } else {
                self.push(Kind::Ident, text, line);
            }
        } else if c.is_ascii_digit() {
            let start = self.i;
            while self.peek(0).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                self.i += 1;
            }
            let text: String = self.s[start..self.i].iter().collect();
            self.push(Kind::Num, text, line);
        } else {
            let pair: String = [c, self.peek(1).unwrap_or(' ')].iter().collect();
            if TWO_CHAR_OPS.contains(&pair.as_str()) {
                self.i += 2;
                self.push(Kind::Punct, pair, line);
            } else {
                self.i += 1;
                self.push(Kind::Punct, c.to_string(), line);
            }
        }
    }

    fn at_line_start(&self) -> bool {
        self.s[..self.i]
            .iter()
            .rev()
            .take_while(|&&c| c != '\n')
            .all(|c| c.is_whitespace())
    }

    /// A string literal starting at the opening quote; Swift's `"""` and
    /// `\( ... )` interpolation (which may hold strings of its own) included.
    fn string(&mut self) {
        let triple =
            self.lang == Lang::Swift && self.peek(1) == Some('"') && self.peek(2) == Some('"');
        self.i += if triple { 3 } else { 1 };
        loop {
            match self.peek(0) {
                None => return,
                Some('\\') => {
                    if self.lang == Lang::Swift && self.peek(1) == Some('(') {
                        self.i += 1;
                        self.interpolation();
                    } else {
                        self.bump_code();
                        self.bump_code();
                    }
                }
                Some('"') if !triple => {
                    self.i += 1;
                    return;
                }
                Some('"') if self.peek(1) == Some('"') && self.peek(2) == Some('"') => {
                    self.i += 3;
                    return;
                }
                Some(_) => self.bump_code(),
            }
        }
    }

    /// Swift `\( ... )`, starting at the `(`.
    fn interpolation(&mut self) {
        let mut depth = 0usize;
        while let Some(c) = self.peek(0) {
            match c {
                '(' => {
                    depth += 1;
                    self.bump_code();
                }
                ')' => {
                    depth -= 1;
                    self.bump_code();
                    if depth == 0 {
                        return;
                    }
                }
                '"' => self.string(),
                _ => self.bump_code(),
            }
        }
    }

    fn raw_swift_string_ahead(&self) -> bool {
        let hashes = self.s[self.i..].iter().take_while(|&&c| c == '#').count();
        self.peek(hashes) == Some('"')
    }

    /// Swift `#"..."#` (any number of `#`): no escapes, no interpolation.
    fn raw_swift_string(&mut self) {
        let hashes = self.s[self.i..].iter().take_while(|&&c| c == '#').count();
        self.i += hashes + 1;
        while self.peek(0).is_some() {
            if self.peek(0) == Some('"') && (1..=hashes).all(|k| self.peek(k) == Some('#')) {
                self.i += hashes + 1;
                return;
            }
            self.bump_code();
        }
    }

    /// `'x'`, `'\n'`, `'\u{1F600}'`; false (nothing consumed) for a lifetime.
    fn char_literal(&mut self) -> bool {
        if self.peek(1) == Some('\\') {
            // The quote, the backslash and the escaped character (which may
            // itself be a quote: `'\''`), then up to the closing quote.
            self.i += 3;
            while self.peek(0).is_some_and(|c| c != '\'' && c != '\n') {
                self.i += 1;
            }
            self.i += 1;
            true
        } else if self.peek(2) == Some('\'') {
            self.i += 3;
            true
        } else {
            false
        }
    }

    /// Rust literals that start like identifiers: `b"..."`, `c"..."`,
    /// `b'x'`, and raw strings `r"..."`, `r#"..."#`, `br#"..."#`. The prefix is
    /// already consumed; true when a literal followed and was consumed too.
    fn rust_literal_prefix(&mut self, prefix: &str) -> bool {
        let raw = matches!(prefix, "r" | "br" | "cr");
        let hashes = if raw {
            self.s[self.i..].iter().take_while(|&&c| c == '#').count()
        } else {
            0
        };
        if raw && self.peek(hashes) == Some('"') {
            self.i += hashes + 1;
            while self.peek(0).is_some() {
                if self.peek(0) == Some('"') && (1..=hashes).all(|k| self.peek(k) == Some('#')) {
                    self.i += hashes + 1;
                    return true;
                }
                self.bump_code();
            }
            return true;
        }
        if matches!(prefix, "b" | "c") && self.peek(0) == Some('"') {
            self.string();
            return true;
        }
        if prefix == "b" && self.peek(0) == Some('\'') {
            return self.char_literal();
        }
        false
    }
}

fn lex(src: &str, lang: Lang) -> (Vec<Tok>, Vec<bool>) {
    let chars: Vec<char> = src.chars().collect();
    let lexer = Lexer {
        s: &chars,
        i: 0,
        line: 1,
        lang,
        toks: Vec::new(),
        code: Vec::new(),
    };
    lexer.run()
}

// ---------------------------------------------------------------------------
// Token structure: bracket matching and nesting depths.
// ---------------------------------------------------------------------------

struct Structure {
    toks: Vec<Tok>,
    /// For an opening bracket, the index of its closing one (and back).
    partner: Vec<Option<usize>>,
    /// Open `(` and `[` around each token (the brackets themselves sit outside).
    pdepth: Vec<usize>,
    /// Open `{` around each token.
    bdepth: Vec<usize>,
    /// The language lexed (`?` propagates in Rust, chains optionals in Swift).
    lang: Lang,
}

impl Structure {
    fn new(toks: Vec<Tok>) -> Self {
        let n = toks.len();
        let mut partner = vec![None; n];
        let mut pdepth = vec![0; n];
        let mut bdepth = vec![0; n];
        let mut stack: Vec<usize> = Vec::new();
        let (mut p, mut b) = (0usize, 0usize);
        for (i, tok) in toks.iter().enumerate() {
            let t = tok.text.as_str();
            if tok.kind == Kind::Punct && matches!(t, ")" | "]" | "}") {
                let opener = match t {
                    ")" => "(",
                    "]" => "[",
                    _ => "{",
                };
                // Tolerate unbalanced input: close only a matching opener.
                if let Some(o) = stack.last().copied().filter(|&o| toks[o].text == opener) {
                    stack.pop();
                    partner[o] = Some(i);
                    partner[i] = Some(o);
                    if t == "}" {
                        b = b.saturating_sub(1);
                    } else {
                        p = p.saturating_sub(1);
                    }
                }
            }
            pdepth[i] = p;
            bdepth[i] = b;
            if tok.kind == Kind::Punct && matches!(t, "(" | "[" | "{") {
                stack.push(i);
                if t == "{" {
                    b += 1;
                } else {
                    p += 1;
                }
            }
        }
        Structure {
            toks,
            partner,
            pdepth,
            bdepth,
            lang: Lang::Rust,
        }
    }

    fn len(&self) -> usize {
        self.toks.len()
    }

    fn text(&self, i: usize) -> &str {
        self.toks.get(i).map_or("", |t| t.text.as_str())
    }

    fn is(&self, i: usize, text: &str) -> bool {
        self.text(i) == text
    }

    fn is_ident(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == Kind::Ident)
    }

    fn line(&self, i: usize) -> usize {
        self.toks.get(i).map_or(usize::MAX, |t| t.line)
    }

    /// The closing bracket of the opener at `i`, or `i` when unmatched.
    fn close(&self, i: usize) -> usize {
        self.partner[i].unwrap_or(i)
    }

    /// The first index in `from..to` where `pred` holds at the nesting of
    /// `level` (same paren and brace depth).
    fn find_at_level(
        &self,
        from: usize,
        to: usize,
        level: usize,
        pred: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        // The search ends where the scope of `level` ends: a match-guard `if`
        // inside `matches!(..)` has no body of its own to find.
        (from..to.min(self.len()))
            .take_while(|&k| {
                self.pdepth[k] >= self.pdepth[level] && self.bdepth[k] >= self.bdepth[level]
            })
            .find(|&k| {
                self.pdepth[k] == self.pdepth[level]
                    && self.bdepth[k] == self.bdepth[level]
                    && pred(self.text(k))
            })
    }
}

// ---------------------------------------------------------------------------
// Test code (Rust).
// ---------------------------------------------------------------------------

/// Whether the attribute between `[` at `open` and its `]` makes an item
/// test-only: `#[test]`, `#[cfg(test)]`, `#[cfg(all(test, ...))]`.
fn is_test_attribute(toks: &[Tok], open: usize, close: usize) -> bool {
    let words: Vec<&str> = toks[open + 1..close].iter().map(|t| t.text.as_str()).collect();
    // `#[test]`, `#[tokio::test]` and other `path::test` attributes.
    let test_fn = words.last() == Some(&"test") && words.iter().all(|w| *w == "::" || is_word(w));
    // `test` as a direct argument of `all(..)` (not inside `not(..)`).
    let all_test = words.len() > 4
        && words[..4] == ["cfg", "(", "all", "("]
        && (4..words.len()).any(|j| {
            words[j] == "test"
                && matches!(words[j - 1], "(" | ",")
                && matches!(words.get(j + 1), Some(&",") | Some(&")"))
                && !(j >= 2 && words[j - 2] == "not")
        });
    test_fn || matches!(words.as_slice(), ["cfg", "(", "test", ")"]) || all_test
}

fn is_word(w: &str) -> bool {
    w.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Removes test-only items from a Rust token stream. Returns the remaining
/// tokens, the lines the removed items spanned, the out-of-line test modules,
/// and whether the whole file is test code (`#![cfg(test)]`).
fn strip_rust_tests(toks: Vec<Tok>) -> (Vec<Tok>, BTreeSet<usize>, Vec<String>, bool) {
    let st = Structure::new(toks);
    let mut keep = vec![true; st.len()];
    let mut lines = BTreeSet::new();
    let mut modules = Vec::new();
    let mut i = 0;
    while i < st.len() {
        let inner = st.is(i + 1, "!");
        let open = if inner { i + 2 } else { i + 1 };
        if !(st.is(i, "#") && st.is(open, "[")) || st.partner[open].is_none() {
            i += 1;
            continue;
        }
        let attr_close = st.close(open);
        if !is_test_attribute(&st.toks, open, attr_close) {
            i = attr_close + 1;
            continue;
        }
        if inner {
            return (Vec::new(), BTreeSet::new(), Vec::new(), true);
        }
        // Further attributes, then the item: up to its `;` or its body's `}`.
        let mut k = attr_close + 1;
        while st.is(k, "#") && st.is(k + 1, "[") && st.partner[k + 1].is_some() {
            k = st.close(k + 1) + 1;
        }
        let item_start = k;
        let mut end = st.len().saturating_sub(1);
        while k < st.len() {
            match st.text(k) {
                "(" | "[" => k = st.close(k) + 1,
                "{" => {
                    end = st.close(k);
                    break;
                }
                ";" => {
                    end = k;
                    break;
                }
                _ => k += 1,
            }
        }
        let words: Vec<&str> = (item_start..end).map(|j| st.text(j)).collect();
        if let [.., "mod", name] = words.as_slice() {
            if st.is(end, ";") {
                modules.push((*name).to_string());
            }
        }
        keep[i..=end].fill(false);
        lines.extend(st.line(i)..=st.line(end));
        i = end + 1;
    }
    let kept = st.toks.into_iter().zip(keep).filter_map(|(t, k)| k.then_some(t)).collect();
    (kept, lines, modules, false)
}

// ---------------------------------------------------------------------------
// Core calls.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Call {
    /// The first token of the call expression (`self` in `self.core.x(..)`).
    first: usize,
    /// The method or function name token.
    name: usize,
    /// The argument list's `)`.
    close: usize,
}

/// Walks back from a receiver over `a.b.` and `a().` to the expression start.
fn receiver_start(st: &Structure, mut k: usize) -> usize {
    loop {
        if k >= 2 && st.is(k - 1, ".") && st.is_ident(k - 2) {
            k -= 2;
        } else if k >= 4
            && st.is(k - 1, ".")
            && st.is(k - 2, ")")
            && st.is(k - 3, "(")
            && st.is_ident(k - 4)
        {
            k -= 4;
        } else {
            return k;
        }
    }
}

fn find_calls(st: &Structure, lang: Lang, methods: &BTreeSet<String>) -> Vec<Call> {
    let mut calls = Vec::new();
    for i in 0..st.len() {
        let t = st.text(i);
        let prev = if i > 0 { st.text(i - 1) } else { "" };
        if st.is_ident(i) && t.starts_with("af_") && st.is(i + 1, "(") {
            // An FFI entry point; its declaration or definition is not a call.
            let declared = match lang {
                Lang::Rust => prev == "fn",
                Lang::Swift => prev == "func",
                Lang::C => st.bdepth[i] == 0,
            };
            if !declared && prev != "." {
                // `ffi::af_x(..)`: the call starts at its path.
                let mut first = i;
                while first >= 2 && st.is(first - 1, "::") && st.is_ident(first - 2) {
                    first -= 2;
                }
                calls.push(Call {
                    first,
                    name: i,
                    close: st.close(i + 1),
                });
            }
        } else if lang == Lang::Rust && t == "core" && st.is_ident(i) && prev != "::" {
            // `core.m(`, `self.core.m(`, `self.adapter.core().m(` for an FsCore method m.
            let mut j = i + 1;
            if st.is(j, "(") && st.is(j + 1, ")") {
                j += 2;
            }
            if st.is(j, ".") && st.is_ident(j + 1) && methods.contains(st.text(j + 1)) {
                let mut k = j + 2;
                if st.is(k, "::") && st.is(k + 1, "<") {
                    k = skip_generics(st, k + 1);
                }
                if st.is(k, "(") {
                    calls.push(Call {
                        first: receiver_start(st, i),
                        name: j + 1,
                        close: st.close(k),
                    });
                }
            }
        } else if lang == Lang::Rust
            && t == "FsCore"
            && st.is(i + 1, "::")
            && st.is_ident(i + 2)
            && st.is(i + 3, "(")
        {
            calls.push(Call {
                first: i,
                name: i + 2,
                close: st.close(i + 3),
            });
        }
    }
    calls
}

/// From a `<`, the index after its matching `>`.
fn skip_generics(st: &Structure, mut k: usize) -> usize {
    let mut depth = 0usize;
    while k < st.len() {
        match st.text(k) {
            "<" => depth += 1,
            ">" => {
                depth -= 1;
                if depth == 0 {
                    return k + 1;
                }
            }
            "->" | ";" | "{" => return k,
            _ => {}
        }
        k += 1;
    }
    k
}

// ---------------------------------------------------------------------------
// Swallow rules.
// ---------------------------------------------------------------------------

/// What a Rust call chain does with a core call's result.
enum Fate {
    /// `?` hands the error to the caller.
    Propagated,
    /// `.unwrap()` / `.expect(..)`: loud, not silent.
    Panics,
    /// Converted to a default (`.ok()`, `.unwrap_or*`): the error is gone.
    Defaulted(&'static str),
    /// `.is_err()` (true) / `.is_ok()` (false): the result is tested, and
    /// the branch it decides must hand the failure on.
    Tested(bool),
    /// The value flows on to whatever surrounds the call.
    Open,
}

fn rust_fate(st: &Structure, call: &Call) -> Fate {
    let mut k = call.close + 1;
    loop {
        if st.is(k, "?") {
            return Fate::Propagated;
        }
        if !(st.is(k, ".") && st.is_ident(k + 1)) {
            return Fate::Open;
        }
        match st.text(k + 1) {
            "ok" => return Fate::Defaulted("rust.result-ok"),
            "unwrap_or" | "unwrap_or_default" | "unwrap_or_else" => {
                return Fate::Defaulted("rust.unwrap-or");
            }
            "unwrap" | "expect" => return Fate::Panics,
            "is_err" => return Fate::Tested(true),
            "is_ok" => return Fate::Tested(false),
            _ => {}
        }
        let mut next = k + 2;
        if st.is(next, "::") && st.is(next + 1, "<") {
            next = skip_generics(st, next + 1);
        }
        k = if st.is(next, "(") {
            st.close(next) + 1
        } else {
            next
        };
    }
}

/// Macros (and Swift calls) that log: an error mentioned only inside one of
/// these has been logged, not handled.
const LOG_NAMES: &[&str] = &[
    "trace", "debug", "info", "warn", "error", "log", "println", "eprintln", "print", "NSLog",
    "os_log", "dbg",
];

/// Tokens by which a branch hands a failure on rather than dropping it.
fn is_exit_token(text: &str) -> bool {
    matches!(
        text,
        "return"
            | "Err"
            | "?"
            | "break"
            | "continue"
            | "panic"
            | "unreachable"
            | "bail"
            | "todo"
            | "unimplemented"
            | "throw"
            | "fatalError"
            | "preconditionFailure"
            | "exit"
            | "abort"
    ) || text.starts_with("STATUS_")
        || ERRNO_NAMES.contains(&text)
}

/// Whether the token range `from..to` hands a failure on: an exit token, an
/// error reply (`reply.error(..)`), or a use of the bound error/result name
/// outside a logging call.
fn propagates(st: &Structure, from: usize, to: usize, bound: Option<&str>) -> bool {
    let mut k = from;
    while k < to {
        let t = st.text(k);
        // Skip logging calls: `warn!(..)`, `logger.debug(..)`, `print(..)`.
        if let Some(open) = log_call_open(st, k) {
            k = st.close(open).max(k) + 1;
            continue;
        }
        // An error reply hands the failure to the kernel: `reply.error(..)`.
        let reply = t == "reply" && st.is(k + 1, ".") && st.is(k + 2, "error") && st.is(k + 3, "(");
        let swift_optional_chain = t == "?" && st.lang != Lang::Rust;
        if (is_exit_token(t) && !swift_optional_chain) || reply {
            return true;
        }
        if bound.is_some_and(|name| st.is_ident(k) && t == name) {
            return true;
        }
        k += 1;
    }
    false
}

/// `Err(_)` / `Err(e)`: an arm or `if let` that catches every error.
fn catch_all_err(st: &Structure, from: usize, to: usize) -> Option<Option<String>> {
    let words: Vec<&str> = (from..to)
        .map(|k| st.text(k))
        .filter(|w| !matches!(*w, "ref" | "mut"))
        .collect();
    match words.as_slice() {
        ["Err", "(", name, ")"] if *name == "_" => Some(None),
        ["Err", "(", name, ")"] if name.starts_with(|c: char| c.is_lowercase() || c == '_') => {
            Some(Some((*name).to_string()))
        }
        _ => None,
    }
}

/// The body `{` of the Rust `if`/`while` at `i`, past any `unsafe { .. }`
/// block inside the condition.
fn rust_condition_body(st: &Structure, i: usize) -> Option<usize> {
    let mut from = i + 1;
    loop {
        let brace = st.find_at_level(from, st.len(), i, |t| t == "{")?;
        if brace > 0 && st.is(brace - 1, "unsafe") {
            from = st.close(brace) + 1;
        } else {
            return Some(brace);
        }
    }
}

/// For a status compared with zero right after the call (`af_x(..) != 0`,
/// `unsafe { af_x(..) } < 0`, `af_x(..) == 0`): whether the failure runs the
/// `if` body (true) or the `else` branch (false). `None` for any other use.
fn inline_status_polarity(st: &Structure, call: &Call) -> Option<bool> {
    let mut k = call.close + 1;
    if st.is(k, "}") && st.close(k) > 0 && st.is(st.close(k) - 1, "unsafe") {
        k += 1;
    }
    match (st.text(k), st.text(k + 1)) {
        ("!=" | "<", "0") => Some(true),
        ("==", "0") => Some(false),
        _ => None,
    }
}

/// Whether the failure branch of the `if` whose body opens at `body` hands
/// the failure on: the body itself (`in_body`) or its `else` branch. With no
/// `else`, the failure is dropped unless the success body exits: then the
/// code after the `if` is the failure path, which a syntactic rule cannot
/// judge, and the site is not counted. A C body may be one statement without
/// braces.
fn failure_branch_propagates(
    st: &Structure,
    body: usize,
    in_body: bool,
    bound: Option<&str>,
) -> bool {
    let block_end = |open: usize| -> (usize, usize) {
        if st.is(open, "{") {
            (open + 1, st.close(open))
        } else {
            let end = (open..st.len()).find(|&k| st.is(k, ";")).unwrap_or(st.len());
            (open, end)
        }
    };
    let (from, to) = block_end(body);
    if in_body {
        return propagates(st, from, to, bound);
    }
    let after = to + 1;
    if !st.is(after, "else") {
        return propagates(st, from, to, None);
    }
    let (from, to) = block_end(after + 1);
    propagates(st, from, to, bound)
}

/// A logging call at `k`: `warn!(..)` and the other log macros, `print(..)`,
/// `NSLog(..)`, `os_log(..)`, `dbg(..)`, `fprintf(..)`, and a method call
/// `x.debug(..)`/`x.error(..)`/... on a receiver whose name contains "log"
/// (`logger`, `Self.log`). Returns its argument list's `(`.
fn log_call_open(st: &Structure, k: usize) -> Option<usize> {
    let t = st.text(k);
    if !st.is_ident(k) {
        return None;
    }
    if LOG_NAMES.contains(&t) && st.is(k + 1, "!") {
        return (k + 2..st.len().min(k + 4)).find(|&j| st.is(j, "(") || st.is(j, "["));
    }
    if matches!(
        t,
        "print" | "NSLog" | "os_log" | "dbg" | "fprintf" | "printf" | "syslog"
    ) && st.is(k + 1, "(")
    {
        return Some(k + 1);
    }
    const LEVELS: &[&str] = &[
        "trace", "debug", "info", "notice", "warning", "warn", "error", "fault", "critical", "log",
    ];
    if t.to_ascii_lowercase().contains("log")
        && st.is(k + 1, ".")
        && LEVELS.contains(&st.text(k + 2))
        && st.is(k + 3, "(")
    {
        return Some(k + 3);
    }
    None
}

/// Swallowed calls in Rust: index into `calls` -> rule.
fn rust_swallows(st: &Structure, calls: &[Call]) -> BTreeMap<usize, &'static str> {
    let mut out = BTreeMap::new();
    let fates: Vec<Fate> = calls.iter().map(|c| rust_fate(st, c)).collect();
    let open_fate = |ci: usize| matches!(fates[ci], Fate::Open);

    for (ci, call) in calls.iter().enumerate() {
        if let Fate::Defaulted(rule) = fates[ci] {
            out.entry(ci).or_insert(rule);
        }
        // `af_x(..);` as a statement: an FFI status code nobody reads.
        let prev = if call.first > 0 {
            st.text(call.first - 1)
        } else {
            ";"
        };
        let statement_start = |k: usize| k == 0 || matches!(st.text(k - 1), ";" | "{" | "}");
        let bare = matches!(prev, ";" | "{" | "}") && st.is(call.close + 1, ";");
        // `unsafe { af_x(..) };` as a statement.
        let in_unsafe = prev == "{"
            && call.first >= 2
            && st.is(call.first - 2, "unsafe")
            && statement_start(call.first - 2)
            && st.is(call.close + 1, "}")
            && st.is(call.close + 2, ";");
        if st.text(call.name).starts_with("af_") && open_fate(ci) && (bare || in_unsafe) {
            out.entry(ci).or_insert("rust.unused-result");
        }
    }

    // The top-level calls (no enclosing paren) in `from..to`, at `level`'s depth.
    let top_calls = |from: usize, to: usize| -> Vec<usize> {
        calls
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.first >= from && c.first < to && st.pdepth[c.first] == st.pdepth[from]
            })
            .map(|(ci, _)| ci)
            .collect()
    };

    let mut tested_in_if = BTreeSet::new();
    for i in 0..st.len() {
        // `let _ = ..;`, `let _x = ..;`, `_ = ..;`
        let let_discard = st.is(i, "let") && st.is_ident(i + 1) && st.text(i + 1).starts_with('_');
        let bare_discard = st.is(i, "_")
            && st.is(i + 1, "=")
            && (i == 0 || matches!(st.text(i - 1), ";" | "{" | "}"));
        if let_discard || bare_discard {
            let Some(eq) = st.find_at_level(i + 1, st.len(), i, |t| t == "=" || t == ";") else {
                continue;
            };
            if !st.is(eq, "=") {
                continue;
            }
            let end = st.find_at_level(eq + 1, st.len(), i, |t| t == ";").unwrap_or(st.len());
            // `let _ = (core..);`: the parentheses do not nest the call.
            let mut start = eq + 1;
            while st.is(start, "(") {
                start += 1;
            }
            for ci in top_calls(start, end) {
                if !matches!(fates[ci], Fate::Propagated | Fate::Panics) {
                    out.entry(ci).or_insert("rust.let-underscore");
                }
            }
        }

        // `if core..is_err() { .. }`, `if unsafe { af_x(..) } != 0 { .. }`:
        // a result tested in place, whose failure branch must hand it on.
        if st.is(i, "if") && !st.is(i + 1, "let") {
            if let Some(brace) = rust_condition_body(st, i) {
                for ci in calls
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.first > i && c.first < brace)
                    .map(|(ci, _)| ci)
                {
                    let call = &calls[ci];
                    let negated = st.is(call.first - 1, "!");
                    tested_in_if.insert(ci);
                    let failure_in_body = match fates[ci] {
                        Fate::Tested(is_err) => Some(is_err != negated),
                        Fate::Open => inline_status_polarity(st, call),
                        _ => None,
                    };
                    if let Some(in_body) = failure_in_body {
                        if !failure_branch_propagates(st, brace, in_body, None) {
                            out.entry(ci).or_insert("rust.status-ignored");
                        }
                    }
                }
            }
        }

        // `drop(core..)`: the result discarded by name.
        if st.is(i, "drop") && st.is(i + 1, "(") && (i == 0 || !st.is(i - 1, ".")) {
            let close = st.close(i + 1);
            for ci in top_calls(i + 2, close) {
                if !matches!(fates[ci], Fate::Propagated | Fate::Panics) {
                    out.entry(ci).or_insert("rust.let-underscore");
                }
            }
        }

        // `if let Ok(..) = core..` without `else`; `if let Err(e) = core..` that drops e.
        if st.is(i, "if") && st.is(i + 1, "let") {
            let Some(eq) = st.find_at_level(i + 2, st.len(), i, |t| t == "=" || t == "{") else {
                continue;
            };
            let Some(brace) = st.find_at_level(eq, st.len(), i, |t| t == "{") else {
                continue;
            };
            if !st.is(eq, "=") {
                continue;
            }
            let body_end = st.close(brace);
            let scrutinee: Vec<usize> =
                top_calls(eq + 1, brace).into_iter().filter(|&ci| open_fate(ci)).collect();
            if scrutinee.is_empty() {
                continue;
            }
            let swallowed = if st.is(i + 2, "Ok") {
                (!st.is(body_end + 1, "else")).then_some("rust.if-let-ok-without-else")
            } else if let Some(bound) = catch_all_err(st, i + 2, eq) {
                (!propagates(st, brace + 1, body_end, bound.as_deref()))
                    .then_some("rust.err-not-propagated")
            } else {
                None
            };
            if let Some(rule) = swallowed {
                for ci in scrutinee {
                    out.entry(ci).or_insert(rule);
                }
            }
        }

        // `match core.. { .., Err(_) => {} }`: a catch-all error arm that drops it.
        if st.is(i, "match") {
            let Some(brace) = st.find_at_level(i + 1, st.len(), i, |t| t == "{") else {
                continue;
            };
            let scrutinee: Vec<usize> =
                top_calls(i + 1, brace).into_iter().filter(|&ci| open_fate(ci)).collect();
            if scrutinee.is_empty() {
                continue;
            }
            let arms = match_arms(st, brace);
            let has_ok_arm = arms.iter().any(|a| st.is(a.pattern.0, "Ok"));
            let dropped = arms.iter().any(|arm| {
                let (p0, p1) = arm.pattern;
                let bound = if let Some(bound) = catch_all_err(st, p0, p1) {
                    bound
                } else if has_ok_arm && p1 == p0 + 1 && st.is(p0, "_") {
                    None
                } else {
                    return false;
                };
                !propagates(st, arm.body.0, arm.body.1, bound.as_deref())
            });
            if dropped {
                for ci in scrutinee {
                    out.entry(ci).or_insert("rust.err-not-propagated");
                }
            }
        }
    }
    // `.is_ok()` / `.is_err()` anywhere but an `if` condition collapses the
    // error into a bool, as `.ok()` collapses it into `None`.
    for (ci, fate) in fates.iter().enumerate() {
        if matches!(fate, Fate::Tested(_)) && !tested_in_if.contains(&ci) {
            out.entry(ci).or_insert("rust.result-to-bool");
        }
    }
    out
}

struct Arm {
    /// Token range of the pattern (guard included), and of the body.
    pattern: (usize, usize),
    body: (usize, usize),
}

/// The arms of the match block whose `{` is at `brace`.
fn match_arms(st: &Structure, brace: usize) -> Vec<Arm> {
    let end = st.close(brace);
    let mut arms = Vec::new();
    let mut k = brace + 1;
    while k < end {
        let at_arm_level =
            |j: usize| st.bdepth[j] == st.bdepth[brace] + 1 && st.pdepth[j] == st.pdepth[brace];
        let Some(arrow) = (k..end).find(|&j| st.is(j, "=>") && at_arm_level(j)) else {
            break;
        };
        let body_start = arrow + 1;
        let (body, next) = if st.is(body_start, "{") {
            let close = st.close(body_start);
            let next = if st.is(close + 1, ",") {
                close + 2
            } else {
                close + 1
            };
            ((body_start + 1, close), next)
        } else {
            let stop = (body_start..end).find(|&j| st.is(j, ",") && at_arm_level(j)).unwrap_or(end);
            ((body_start, stop), stop + 1)
        };
        arms.push(Arm {
            pattern: (k, arrow),
            body,
        });
        k = next;
    }
    arms
}

/// Tokens that, before a Swift line break, say the expression continues.
const SWIFT_CONTINUATION: &[&str] = &[
    "=", "(", "[", ",", "return", "&&", "||", "+", "-", "*", "/", "?", ":", "try", "await", "==",
    "!=", "<", ">", "<=", ">=", "throw", "!", "??", ".", "->", "as", "is",
];

/// The end (exclusive) of the Swift statement whose expression starts after `eq`.
fn swift_statement_end(st: &Structure, eq: usize) -> usize {
    let mut k = eq + 1;
    while k < st.len() {
        if st.bdepth[k] < st.bdepth[eq] || st.pdepth[k] < st.pdepth[eq] {
            return k;
        }
        let same_level = st.bdepth[k] == st.bdepth[eq] && st.pdepth[k] == st.pdepth[eq];
        if same_level && st.is(k, ";") {
            return k;
        }
        let new_line = st.line(k) > st.line(k - 1);
        let closer = matches!(st.text(k), "}" | ")" | "]" | ".");
        if same_level
            && k > eq + 1
            && new_line
            && !closer
            && !SWIFT_CONTINUATION.contains(&st.text(k - 1))
        {
            return k;
        }
        k += 1;
    }
    k
}

/// A Swift `if`/`guard`/`while` condition: `(keyword, first, end)` where `end`
/// is the body's `{` (for `guard`, the `else`).
fn swift_conditions(st: &Structure) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    for i in 0..st.len() {
        let kw = st.text(i);
        if !(st.is_ident(i) && matches!(kw, "if" | "guard" | "while")) {
            continue;
        }
        let stop = if kw == "guard" { "else" } else { "{" };
        if let Some(end) = st.find_at_level(i + 1, st.len(), i, |t| t == stop) {
            out.push((i, i + 1, end));
        }
    }
    out
}

fn swift_swallows(st: &Structure, calls: &[Call]) -> BTreeMap<usize, &'static str> {
    let mut out = BTreeMap::new();
    let call_at: BTreeMap<usize, usize> =
        calls.iter().enumerate().map(|(ci, c)| (c.first, ci)).collect();
    let calls_in =
        |from: usize, to: usize| call_at.range(from..to).map(|(_, &ci)| ci).collect::<Vec<_>>();

    // `_ = af_x(..)` and `let _ = af_x(..)`.
    for i in 0..st.len() {
        let bare = st.is(i, "_")
            && st.is(i + 1, "=")
            && (i == 0 || st.line(i - 1) < st.line(i) || st.is(i - 1, "{") || st.is(i - 1, ";"));
        let bound = matches!(st.text(i), "let" | "var") && st.is(i + 1, "_") && st.is(i + 2, "=");
        if bare || bound {
            let eq = if bare { i + 1 } else { i + 2 };
            for ci in calls_in(eq + 1, swift_statement_end(st, eq)) {
                if st.pdepth[calls[ci].first] == st.pdepth[eq] {
                    out.entry(ci).or_insert("swift.discard");
                }
            }
        }
    }

    // `af_x(..)` as a statement of its own, other than a closure's single
    // expression (which is that closure's return value).
    let blocks = swift_statement_blocks(st);
    for (ci, call) in calls.iter().enumerate() {
        let f = call.first;
        let starts_line = f == 0 || st.line(f - 1) < st.line(f);
        let prev = if f > 0 { st.text(f - 1) } else { "{" };
        let starts_statement = (starts_line && !SWIFT_CONTINUATION.contains(&prev))
            || matches!(prev, "{" | ";" | "in");
        if !starts_statement {
            continue;
        }
        let next = call.close + 1;
        let ends_statement = next >= st.len()
            || st.line(next) > st.line(call.close)
            || matches!(st.text(next), "}" | ";");
        if !ends_statement {
            continue;
        }
        // A closure's only expression is its return value; the only statement
        // of an `if`/`else`/loop/`defer` body is just a statement.
        let statement_block = prev == "{" && blocks.contains(&(f - 1));
        let sole_closure_expr = matches!(prev, "{" | "in") && st.is(next, "}") && !statement_block;
        if !sole_closure_expr {
            out.entry(ci).or_insert("swift.unused-result");
        }
    }

    // `let rc = af_x(..)` whose failure branch neither exits nor uses `rc`:
    // logged-and-ignored, or ignored outright.
    let conditions = swift_conditions(st);
    let logs = swift_log_ranges(st);
    for i in 0..st.len() {
        if !(matches!(st.text(i), "let" | "var") && st.is_ident(i + 1) && !st.is(i + 1, "_")) {
            continue;
        }
        // `if let x = ..`, `guard let`, `case let`: an optional binding in a
        // condition, not a statement that stores a status.
        if i > 0
            && matches!(
                st.text(i - 1),
                "if" | "guard" | "while" | "," | "case" | "for"
            )
        {
            continue;
        }
        let name = st.text(i + 1).to_string();
        // The initializer's `=`, on the declaration's own line (`let rc: Int32`
        // with no initializer stores nothing here).
        let Some(eq) = (i + 2..st.len()).take_while(|&k| st.line(k) == st.line(i)).find(|&k| {
            st.is(k, "=") && st.pdepth[k] == st.pdepth[i] && st.bdepth[k] == st.bdepth[i]
        }) else {
            continue;
        };
        let end = swift_statement_end(st, eq);
        let Some(&first_call) = calls_in(eq + 1, end).first() else {
            continue;
        };
        if !swift_result_handled(st, &name, i, end, &conditions, &logs) {
            out.entry(first_call).or_insert("swift.failure-ignored");
        }
    }
    inline_status_swallows(st, calls, Lang::Swift, "swift.failure-ignored", &mut out);
    out
}

/// `if af_x(..) != 0 { log }` (Swift) and `if (af_x(..) != 0) { log }` (C):
/// a status tested in place whose failure branch does not hand it on.
fn inline_status_swallows(
    st: &Structure,
    calls: &[Call],
    lang: Lang,
    rule: &'static str,
    out: &mut BTreeMap<usize, &'static str>,
) {
    for i in 0..st.len() {
        if !(st.is_ident(i) && st.is(i, "if")) {
            continue;
        }
        let (cond_from, cond_to, body) = match lang {
            Lang::C if st.is(i + 1, "(") => (i + 2, st.close(i + 1), st.close(i + 1) + 1),
            Lang::Swift => match st.find_at_level(i + 1, st.len(), i, |t| t == "{") {
                Some(brace) => (i + 1, brace, brace),
                None => continue,
            },
            _ => continue,
        };
        for (ci, call) in calls.iter().enumerate() {
            if call.first < cond_from || call.first >= cond_to {
                continue;
            }
            if let Some(in_body) = inline_status_polarity(st, call) {
                if !failure_branch_propagates(st, body, in_body, None) {
                    out.entry(ci).or_insert(rule);
                }
            }
        }
    }
}

/// The `{` of each Swift statement block: the body of an `if`, `while`,
/// `for` or `switch` (after its condition), and the `{` after `else`, `do`,
/// `repeat` or `defer`. Any other `{` that holds an expression opens a
/// closure.
fn swift_statement_blocks(st: &Structure) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    // Braces of `if`/`switch` *expressions* (`let x = if c { a } else { b }`),
    // whose single expressions are values, not statements.
    let mut expression = BTreeSet::new();
    // Whether the `else` at `k` continues an `if` expression.
    let continues_expression = |k: usize, expression: &BTreeSet<usize>| {
        k > 0 && st.is(k - 1, "}") && expression.contains(&st.close(k - 1))
    };
    for i in 0..st.len() {
        match st.text(i) {
            "if" | "while" | "for" | "switch" if st.is_ident(i) => {
                let prev = if i > 0 { st.text(i - 1) } else { "" };
                // After a closure's `in`, an `if` is that closure's value.
                let is_expression = matches!(prev, "=" | "return" | "(" | "," | "in")
                    || (prev == "else" && continues_expression(i - 1, &expression));
                if let Some(brace) = st.find_at_level(i + 1, st.len(), i, |t| t == "{") {
                    if is_expression {
                        expression.insert(brace);
                    } else {
                        out.insert(brace);
                    }
                }
            }
            "else" if st.is(i + 1, "{") => {
                if continues_expression(i, &expression) {
                    expression.insert(i + 1);
                } else {
                    out.insert(i + 1);
                }
            }
            "do" | "repeat" | "defer" if st.is(i + 1, "{") => {
                out.insert(i + 1);
            }
            _ => {}
        }
    }
    out
}

/// Swift logging calls: `logger.x(..)`, `print(..)`, `NSLog(..)`,
/// `os_log(..)`, `dbg(..)` (token ranges of their argument lists).
fn swift_log_ranges(st: &Structure) -> Vec<(usize, usize)> {
    (0..st.len())
        .filter_map(|k| log_call_open(st, k))
        .map(|open| (open, st.close(open)))
        .collect()
}

/// Whether the status bound to `name` (by the statement `bind..end`) is
/// handled somewhere in its scope: tested by a `guard`, tested by an `if`
/// whose failure branch exits or hands the status on, or used other than in
/// a condition or a log call (returned, passed on, stored). A comparison with
/// a specific non-zero status (`rc == ERANGE`) neither handles nor drops it.
fn swift_result_handled(
    st: &Structure,
    name: &str,
    bind: usize,
    end: usize,
    conditions: &[(usize, usize, usize)],
    logs: &[(usize, usize)],
) -> bool {
    for k in end..st.len() {
        if st.bdepth[k] < st.bdepth[bind] {
            break;
        }
        if matches!(st.text(k), "let" | "var") && st.is(k + 1, name) {
            break; // shadowed or re-bound
        }
        if !(st.is_ident(k) && st.text(k) == name)
            || logs.iter().any(|(a, b)| (*a..*b).contains(&k))
        {
            continue;
        }
        let Some(&(kw, _, cond_end)) = conditions.iter().find(|(_, a, b)| (*a..*b).contains(&k))
        else {
            return true;
        };
        if st.is(kw, "guard") {
            return true;
        }
        // The comparison the mention takes part in: `rc != 0`, `0 == rc`, ...
        let (op, other) = if st.is(k + 1, "!=") || st.is(k + 1, "==") || st.is(k + 1, "<") {
            (st.text(k + 1), st.text(k + 2))
        } else if k >= 2 {
            (st.text(k - 1), st.text(k - 2))
        } else {
            ("", "")
        };
        let failure_body = match (op, other) {
            ("!=" | "<", "0") => Some((cond_end + 1, st.close(cond_end))),
            ("==", "0") => {
                let close = st.close(cond_end);
                if !st.is(close + 1, "else") {
                    // The success body exits: what follows the `if` is the
                    // failure path, which this rule cannot judge.
                    if propagates(st, cond_end + 1, close, None) {
                        return true;
                    }
                    continue; // nothing runs on failure: dropped here
                }
                let open = if st.is(close + 2, "{") {
                    close + 2
                } else {
                    close + 1
                };
                Some((open + 1, st.close(open)))
            }
            _ => None,
        };
        if failure_body.is_some_and(|(a, b)| propagates(st, a, b, Some(name))) {
            return true;
        }
    }
    false
}

fn c_swallows(st: &Structure, calls: &[Call]) -> BTreeMap<usize, &'static str> {
    let mut out = BTreeMap::new();
    for (ci, call) in calls.iter().enumerate() {
        if !st.is(call.close + 1, ";") || call.first == 0 {
            continue;
        }
        let prev = call.first - 1;
        let statement = match st.text(prev) {
            ";" | "{" | "}" | "else" => true,
            // `(void)af_x(..);`, `if (..) af_x(..);`, `(int)af_x(..);` as a statement.
            ")" => {
                let open = st.close(prev);
                let before = if open > 0 { st.text(open - 1) } else { ";" };
                st.is(open + 1, "void")
                    || matches!(before, "if" | "while" | "for" | ";" | "{" | "}" | "else")
            }
            _ => false,
        };
        if statement {
            out.insert(ci, "c.unused-result");
        }
    }
    inline_status_swallows(st, calls, Lang::C, "c.failure-ignored", &mut out);
    out
}

// ---------------------------------------------------------------------------
// Decision sites.
// ---------------------------------------------------------------------------

const ERRNO_NAMES: &[&str] = &[
    "ENOENT",
    "EEXIST",
    "ENOTDIR",
    "EISDIR",
    "ENOTEMPTY",
    "EACCES",
    "EPERM",
    "EINVAL",
    "EIO",
    "EXDEV",
    "ENOTSUP",
    "EOPNOTSUPP",
    "EBUSY",
    "ENAMETOOLONG",
    "ELOOP",
    "ENOSYS",
    "EBADF",
    "EROFS",
    "ENODATA",
    "ENOATTR",
    "ENOSPC",
    "EAGAIN",
    "ERANGE",
    "EFAULT",
    "EMLINK",
    "ETXTBSY",
];

/// Whether an identifier names a path class, an error class or an existence
/// test — what makes a branch an adapter-side *decision*.
fn is_decision_token(text: &str) -> bool {
    const EXACT: &[&str] = &[
        // error class
        "FsError",
        "ErrorKind",
        "PermissionDenied",
        "raw_os_error",
        "errno",
        "POSIXError",
        "afResultToFSKitError",
        // existence
        "is_file",
        "is_dir",
        "is_symlink",
        "lower_layer_provides",
        // path class
        "starts_with",
        "strip_prefix",
        "ends_with",
        "hasPrefix",
        "hasSuffix",
        "PathClass",
        "BranchPath",
    ];
    let lower = text.to_ascii_lowercase();
    EXACT.contains(&text)
        || ERRNO_NAMES.contains(&text)
        || text.starts_with("STATUS_")
        || text.starts_with("ERROR_")
        || [
            "whiteout",
            "classif",
            "category",
            "exist",
            "notfound",
            "not_found",
        ]
        .iter()
        .any(|s| lower.contains(s))
}

fn has_decision_token(st: &Structure, from: usize, to: usize) -> bool {
    (from..to).any(|k| st.is_ident(k) && is_decision_token(st.text(k)))
}

fn decision_sites(st: &Structure, lang: Lang) -> Vec<usize> {
    let mut sites = Vec::new();
    for i in 0..st.len() {
        if !st.is_ident(i) {
            continue;
        }
        let t = st.text(i);
        let range = match (lang, t) {
            (Lang::Rust, "if" | "while") => rust_condition_body(st, i).map(|e| (i + 1, e)),
            (Lang::Swift, "if" | "while") => {
                st.find_at_level(i + 1, st.len(), i, |t| t == "{").map(|e| (i + 1, e))
            }
            (Lang::Swift, "guard") => {
                st.find_at_level(i + 1, st.len(), i, |t| t == "else").map(|e| (i + 1, e))
            }
            (Lang::C, "if" | "while") if st.is(i + 1, "(") => Some((i + 2, st.close(i + 1))),
            (Lang::Swift | Lang::C, "case") => {
                // A `case` in an `if case` / `for case` condition is part of that condition.
                let in_condition =
                    i > 0 && matches!(st.text(i - 1), "if" | "guard" | "while" | "for" | ",");
                if in_condition {
                    None
                } else {
                    st.find_at_level(i + 1, st.len(), i, |t| t == ":" || t == "{")
                        .map(|e| (i + 1, e))
                }
            }
            (Lang::Rust, "matches") if st.is(i + 1, "!") && st.is(i + 2, "(") => {
                Some((i + 3, st.close(i + 2)))
            }
            (Lang::Rust, "match") => {
                if let Some(brace) = st.find_at_level(i + 1, st.len(), i, |t| t == "{") {
                    for arm in match_arms(st, brace) {
                        if has_decision_token(st, arm.pattern.0, arm.pattern.1) {
                            sites.push(st.line(arm.pattern.0));
                        }
                    }
                }
                None
            }
            _ => None,
        };
        if let Some((from, to)) = range {
            if has_decision_token(st, from, to) {
                sites.push(st.line(i));
            }
        }
    }
    sites.sort_unstable();
    sites
}

// ---------------------------------------------------------------------------
// Per-file analysis.
// ---------------------------------------------------------------------------

/// Analyzes one source text. `methods` is FsCore's method list
/// ([`core_methods`]), which a Rust core call must name.
pub fn analyze_source(src: &str, lang: Lang, methods: &BTreeSet<String>) -> FileAnalysis {
    let (toks, code) = lex(src, lang);
    let total_lines = src.lines().count();
    let (toks, test_lines, test_modules, all_test) = match lang {
        Lang::Rust => strip_rust_tests(toks),
        Lang::Swift | Lang::C => (toks, BTreeSet::new(), Vec::new(), false),
    };
    if all_test {
        return FileAnalysis {
            metrics: Metrics {
                files: 1,
                ..Metrics::default()
            },
            ..FileAnalysis::default()
        };
    }
    let mut st = Structure::new(toks);
    st.lang = lang;
    let calls = find_calls(&st, lang, methods);
    let swallowed = match lang {
        Lang::Rust => rust_swallows(&st, &calls),
        Lang::Swift => swift_swallows(&st, &calls),
        Lang::C => c_swallows(&st, &calls),
    };
    let mut swallows: Vec<LineSite> = swallowed
        .iter()
        .map(|(&ci, &rule)| LineSite {
            line: st.line(calls[ci].first),
            rule,
        })
        .collect();
    swallows.sort_by_key(|s| s.line);
    let decisions = decision_sites(&st, lang);

    let non_test_lines = total_lines - test_lines.iter().filter(|&&l| l <= total_lines).count();
    let non_test_code_lines = (1..=total_lines)
        .filter(|l| code.get(*l).copied().unwrap_or(false) && !test_lines.contains(l))
        .count();
    FileAnalysis {
        metrics: Metrics {
            files: 1,
            non_test_lines,
            non_test_code_lines,
            core_call_sites: calls.len(),
            decision_sites: decisions.len(),
            swallow_sites: swallows.len(),
        },
        swallows,
        decisions,
        test_modules,
    }
}

// ---------------------------------------------------------------------------
// The repository.
// ---------------------------------------------------------------------------

/// FsCore's method names, from its `impl FsCore` block in the core crate.
pub fn core_methods(root: &Path) -> io::Result<BTreeSet<String>> {
    let path = root.join(FSCORE_SOURCES);
    let mut files = Vec::new();
    source_files(&path, &mut files)?;
    let mut methods = BTreeSet::new();
    for file in files.iter().filter(|f| Lang::of(f) == Some(Lang::Rust)) {
        let src = std::fs::read_to_string(file)?;
        let (toks, _) = lex(&src, Lang::Rust);
        let st = Structure::new(toks);
        for i in 0..st.len() {
            if st.is(i, "impl") && st.is(i + 1, "FsCore") && st.is(i + 2, "{") {
                let body = st.bdepth[i] + 1;
                for k in i + 3..st.close(i + 2) {
                    if st.is(k, "fn") && st.bdepth[k] == body && st.is_ident(k + 1) {
                        methods.insert(st.text(k + 1).to_string());
                    }
                }
            }
        }
    }
    if methods.is_empty() {
        return Err(io::Error::other(format!(
            "no `impl FsCore` methods found in {}",
            path.display()
        )));
    }
    Ok(methods)
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            source_files(&path, out)?;
        } else if Lang::of(&path).is_some() {
            out.push(path);
        }
    }
    Ok(())
}

/// The files an out-of-line test module `name`, declared in `file`, lives in
/// (as a file or as a directory prefix).
fn test_module_paths(file: &Path, name: &str) -> Vec<PathBuf> {
    let dir = file.parent().unwrap_or(Path::new(""));
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let base = if matches!(stem, "lib" | "main" | "mod") {
        dir.to_path_buf()
    } else {
        dir.join(stem)
    };
    vec![base.join(format!("{name}.rs")), base.join(name)]
}

fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Measures one adapter in the tree at `root`.
pub fn measure_adapter(
    root: &Path,
    adapter: &Adapter,
    methods: &BTreeSet<String>,
) -> io::Result<AdapterReport> {
    let mut total = Metrics::default();
    let mut parts = Vec::new();
    let mut swallow_sites = Vec::new();
    for part in adapter.parts {
        let dir = root.join(part.dir);
        let mut files = Vec::new();
        if dir.is_dir() {
            source_files(&dir, &mut files)?;
        }
        let mut analyses = Vec::new();
        let mut test_paths = Vec::new();
        for file in &files {
            let src = std::fs::read_to_string(file)?;
            let lang = Lang::of(file).unwrap_or(Lang::C);
            let analysis = analyze_source(&src, lang, methods);
            test_paths
                .extend(analysis.test_modules.iter().flat_map(|m| test_module_paths(file, m)));
            analyses.push((file, src, analysis));
        }
        let mut metrics = Metrics::default();
        for (file, src, analysis) in &analyses {
            if test_paths.iter().any(|t| file.as_path() == t || file.starts_with(t)) {
                continue;
            }
            metrics.add(&analysis.metrics);
            let lines: Vec<&str> = src.lines().collect();
            for s in &analysis.swallows {
                swallow_sites.push(Site {
                    file: relative(root, file),
                    line: s.line,
                    rule: s.rule,
                    text: lines.get(s.line - 1).map_or("", |l| l.trim()).to_string(),
                });
            }
        }
        total.add(&metrics);
        parts.push((part.name, metrics));
    }
    Ok(AdapterReport {
        name: adapter.name,
        total,
        parts,
        swallow_sites,
    })
}

/// Measures every adapter in the tree at `root`.
pub fn measure_all(root: &Path) -> io::Result<Vec<AdapterReport>> {
    let methods = core_methods(root)?;
    ADAPTERS.iter().map(|a| measure_adapter(root, a, &methods)).collect()
}

// ---------------------------------------------------------------------------
// The baseline file.
// ---------------------------------------------------------------------------

/// The recorded swallow counts, from `baseline.toml`.
pub struct Baseline {
    swallow_sites: BTreeMap<String, usize>,
}

impl Baseline {
    pub fn load(path: &Path) -> io::Result<Baseline> {
        let text = std::fs::read_to_string(path)?;
        let value: toml::Value =
            text.parse().map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
        let adapters = value
            .get("adapters")
            .and_then(|a| a.as_table())
            .ok_or_else(|| io::Error::other(format!("{}: no [adapters] table", path.display())))?;
        let mut swallow_sites = BTreeMap::new();
        for (name, table) in adapters {
            let count = table
                .get("swallow_sites")
                .and_then(|v| v.as_integer())
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| {
                    io::Error::other(format!("{}: adapters.{name}.swallow_sites", path.display()))
                })?;
            swallow_sites.insert(name.clone(), count);
        }
        Ok(Baseline { swallow_sites })
    }

    pub fn from_reports(reports: &[AdapterReport]) -> Baseline {
        Baseline {
            swallow_sites: reports
                .iter()
                .map(|r| (r.name.to_string(), r.total.swallow_sites))
                .collect(),
        }
    }

    pub fn swallow_sites(&self, adapter: &str) -> Option<usize> {
        self.swallow_sites.get(adapter).copied()
    }
}

/// `HEAD` of the tree at `root`, when it is a git checkout.
fn head_commit(root: &Path) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Today's date (UTC), `YYYY-MM-DD`.
fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Days since 1970-01-01 to a civil date (H. Hinnant,
    // https://howardhinnant.github.io/date_algorithms.html#civil_from_days).
    let z = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn render_metrics(out: &mut String, m: &Metrics) {
    let _ = writeln!(out, "files = {}", m.files);
    let _ = writeln!(out, "non_test_lines = {}", m.non_test_lines);
    let _ = writeln!(out, "non_test_code_lines = {}", m.non_test_code_lines);
    let _ = writeln!(out, "core_call_sites = {}", m.core_call_sites);
    let _ = writeln!(out, "decision_sites = {}", m.decision_sites);
    let _ = writeln!(out, "swallow_sites = {}", m.swallow_sites);
}

/// The measurement in `baseline.toml`'s format.
pub fn render_report(reports: &[AdapterReport], root: &Path) -> String {
    let mut out = String::from(
        "# Copyright 2025 Schelling Point Labs Inc\n\
         # SPDX-License-Identifier: AGPL-3.0-only\n\
         #\n\
         # AgentHarborFS adapter thinness: the recorded measurement\n\
         # (milestones/AgentHarborFS/Adapter-Thinning.milestones.org, M1).\n\
         #\n\
         # The counting method is README.md in this directory. `swallow_sites` is\n\
         # enforced: adapter_swallow_count_does_not_regress fails when an adapter's\n\
         # count rises above it, and adapter_swallow_baseline_is_current when it\n\
         # falls below it (lower it here in the same change). The other numbers\n\
         # are the record later milestones are scored against; they are not\n\
         # enforced.\n\
         #\n\
         # To record a new measurement, run\n\
         #   cargo test -p agentharborfs-core --test adapter_thinness\n\
         # and copy target/tmp/adapter-thinness/current-baseline.toml over this file.\n\n",
    );
    let _ = writeln!(out, "measured_on = \"{}\"", today());
    let _ = writeln!(out, "measured_at_commit = \"{}\"", head_commit(root));
    for report in reports {
        let _ = writeln!(out, "\n[adapters.{}]", report.name);
        render_metrics(&mut out, &report.total);
        for (part, metrics) in &report.parts {
            let _ = writeln!(out, "\n[adapters.{}.parts.{part}]", report.name);
            render_metrics(&mut out, metrics);
        }
    }
    out
}
