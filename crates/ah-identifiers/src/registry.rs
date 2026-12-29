// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry: every identifier Agent Harbor knows, per kind, behind one
//! constant-time lookup (CLK-REQ5).
//!
//! `specs/Clickable-Identifiers.md` § "The registry" gives each kind's index
//! and § "Registry sources" what populates it. This type holds the indexes and
//! the add/remove operations sources call; it does not read the filesystem,
//! git or the broker itself.

use crate::exact::ExactIndex;
use crate::hex_prefix::{HexIndexError, HexPrefixIndex, HexToken};
use crate::kind::{EntryRef, Kind};
use crate::token::{self, Candidate};

/// Shortest abbreviated commit the registry answers: 7 hex digits, git's
/// default `core.abbrev` and the shortest abbreviation `git log --oneline`
/// prints (§ "Commits").
pub const MIN_COMMIT_DIGITS: usize = 7;

/// Shortest session-id prefix the registry answers: 8 hex digits, the short
/// id `ah session list` prints (TLINK-AREQ1, TLINK-AREQ2).
pub const MIN_SESSION_DIGITS: usize = 8;

/// Bytes in a session id (a UUID).
pub const SESSION_ID_BYTES: usize = 16;

/// Why a registry update was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    /// A path that is empty, absolute or climbs above the workspace root.
    InvalidPath(String),
    /// An id of the wrong width for its index.
    InvalidId(HexIndexError),
    /// An identifier that does not have its kind's shape.
    InvalidIdentifier { kind: Kind, id: String },
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::InvalidPath(path) => {
                write!(f, "not a workspace-relative path: {path:?}")
            }
            RegistryError::InvalidId(e) => write!(f, "{e}"),
            RegistryError::InvalidIdentifier { kind, id } => {
                write!(f, "{id:?} is not a {} identifier", kind.as_str())
            }
        }
    }
}

impl std::error::Error for RegistryError {}

impl From<HexIndexError> for RegistryError {
    fn from(e: HexIndexError) -> Self {
        RegistryError::InvalidId(e)
    }
}

/// What a lookup knows about the text it came from.
#[derive(Clone, Copy, Debug, Default)]
pub struct LookupContext<'a> {
    /// The agent's working directory relative to the workspace root, for
    /// `./x` and `../x` (`None` or empty: the root).
    pub cwd_rel: Option<&'a str>,
    /// The home directory, for `~/x`.
    pub home: Option<&'a str>,
}

/// Reusable buffers for [`Registry::resolve`], so a lookup allocates nothing
/// once they have grown to the longest token seen.
#[derive(Clone, Debug, Default)]
pub struct Scratch {
    joined: String,
    normalized: String,
}

/// A document identifier's target: the file and line its definition is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTarget {
    /// The identifier as defined.
    pub id: Box<str>,
    /// Workspace-relative file holding the definition.
    pub file: Box<str>,
    /// 1-based line of the defining heading.
    pub line: u32,
}

/// What a registry entry names, borrowed from the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'r> {
    /// A workspace-relative file path.
    File(&'r str),
    /// A milestone, issue or requirement definition.
    Doc(&'r DocTarget),
    /// A commit's full object name.
    Commit(&'r [u8]),
    /// A session's id.
    Session(&'r [u8]),
}

/// Every identifier Agent Harbor knows, per kind.
#[derive(Clone, Debug)]
pub struct Registry {
    /// Absolute workspace root, `/` separated, without a trailing `/`.
    root: String,
    files: Vec<Option<Box<str>>>,
    /// Full relative path → file (absolute, `./`, `../`, `~/` citations).
    file_by_full: ExactIndex,
    /// Every component suffix of every path → files (`lib.rs`, `src/lib.rs`,
    /// `crates/x/src/lib.rs`), so a cited relative path is one probe whatever
    /// the number of files sharing its basename.
    file_by_suffix: ExactIndex,
    docs: Vec<Option<(Kind, DocTarget)>>,
    milestones: ExactIndex,
    issues: ExactIndex,
    requirements: ExactIndex,
    commits: HexPrefixIndex,
    sessions: HexPrefixIndex,
    session_spellings: Vec<Vec<Box<str>>>,
    /// Session names and handles in every spelling a source registered
    /// (normalized by [`normalize_session_spelling`]) → session slots.
    session_names: ExactIndex,
    generation: u64,
}

impl Registry {
    /// An empty registry for the workspace at `root` (absolute), whose
    /// repository names commits with `commit_id_bytes`-byte object names (20
    /// for SHA-1, 32 for SHA-256).
    pub fn new(root: &str, commit_id_bytes: usize) -> Self {
        Self {
            root: root.trim_end_matches('/').replace('\\', "/"),
            files: Vec::new(),
            file_by_full: ExactIndex::new(),
            file_by_suffix: ExactIndex::new(),
            docs: Vec::new(),
            milestones: ExactIndex::new(),
            issues: ExactIndex::new(),
            requirements: ExactIndex::new(),
            commits: HexPrefixIndex::new(commit_id_bytes, MIN_COMMIT_DIGITS),
            sessions: HexPrefixIndex::new(SESSION_ID_BYTES, MIN_SESSION_DIGITS),
            session_spellings: Vec::new(),
            session_names: ExactIndex::new(),
            generation: 0,
        }
    }

    /// Bumped by every change, so a consumer that cached marks knows to
    /// re-annotate (§ "Registry sources": a source changing while a session
    /// runs).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Reserve room for the given numbers of entries per kind.
    pub fn reserve(&mut self, files: usize, docs: usize, commits: usize, sessions: usize) {
        self.files.reserve(files);
        self.docs.reserve(docs);
        self.commits.reserve(commits);
        self.sessions.reserve(sessions);
        self.session_spellings.reserve(sessions);
    }

    // ---- files -----------------------------------------------------------

    /// Register a workspace file by its relative path. Idempotent.
    pub fn add_file(&mut self, rel: &str) -> Result<EntryRef, RegistryError> {
        let mut norm = String::with_capacity(rel.len());
        if rel.starts_with('/') || !token::normalize_rel_into(rel, &mut norm) {
            return Err(RegistryError::InvalidPath(rel.to_string()));
        }
        if let Some(&slot) = self.file_by_full.get(&norm).first() {
            return Ok(EntryRef {
                kind: Kind::File,
                slot,
            });
        }
        let slot = next_slot(self.files.len());
        self.file_by_full.insert(&norm, slot);
        for suffix in component_suffixes(&norm) {
            self.file_by_suffix.insert(suffix, slot);
        }
        self.files.push(Some(norm.into_boxed_str()));
        self.generation += 1;
        Ok(EntryRef {
            kind: Kind::File,
            slot,
        })
    }

    /// Forget a workspace file. Returns whether it was registered.
    pub fn remove_file(&mut self, rel: &str) -> bool {
        let mut norm = String::with_capacity(rel.len());
        if !token::normalize_rel_into(rel, &mut norm) {
            return false;
        }
        let Some(&slot) = self.file_by_full.get(&norm).first() else {
            return false;
        };
        self.file_by_full.remove(&norm, slot);
        for suffix in component_suffixes(&norm) {
            self.file_by_suffix.remove(suffix, slot);
        }
        self.files[slot as usize] = None;
        self.generation += 1;
        true
    }

    // ---- milestone, issue and requirement ids ------------------------------

    /// Register a milestone, issue or requirement definition.
    pub fn add_doc(&mut self, kind: Kind, target: DocTarget) -> Result<EntryRef, RegistryError> {
        let shape_ok = match kind {
            Kind::Milestone => token::is_milestone_id(&target.id),
            Kind::Issue => token::is_issue_id(&target.id),
            Kind::Requirement => token::is_requirement_id(&target.id),
            _ => false,
        };
        if !shape_ok {
            return Err(RegistryError::InvalidIdentifier {
                kind,
                id: target.id.to_string(),
            });
        }
        let slot = next_slot(self.docs.len());
        let alt = (kind == Kind::Requirement)
            .then(|| alternate_requirement_id(&target.id))
            .flatten();
        let idx = self.doc_index_mut(kind);
        idx.insert(&target.id, slot);
        if let Some(ref alt_id) = alt {
            idx.insert(alt_id, slot);
        }
        self.docs.push(Some((kind, target)));
        self.generation += 1;
        Ok(EntryRef { kind, slot })
    }

    /// Forget a document definition. Returns whether it was registered.
    pub fn remove_doc(&mut self, entry: EntryRef) -> bool {
        let Some(Some((kind, target))) = self.docs.get_mut(entry.slot as usize).map(Option::take)
        else {
            return false;
        };
        let alt = (kind == Kind::Requirement)
            .then(|| alternate_requirement_id(&target.id))
            .flatten();
        let idx = self.doc_index_mut(kind);
        idx.remove(&target.id, entry.slot);
        if let Some(ref alt_id) = alt {
            idx.remove(alt_id, entry.slot);
        }
        self.generation += 1;
        true
    }

    fn doc_index_mut(&mut self, kind: Kind) -> &mut ExactIndex {
        match kind {
            Kind::Milestone => &mut self.milestones,
            Kind::Issue => &mut self.issues,
            _ => &mut self.requirements,
        }
    }

    // ---- commits -----------------------------------------------------------

    /// Register a commit by its full object name. Idempotent.
    pub fn add_commit(&mut self, id: &[u8]) -> Result<EntryRef, RegistryError> {
        let before = self.commits.len();
        let slot = self.commits.insert(id)?;
        if self.commits.len() != before {
            self.generation += 1;
        }
        Ok(EntryRef {
            kind: Kind::Commit,
            slot,
        })
    }

    /// Forget a commit (a rewritten or pruned history).
    pub fn remove_commit(&mut self, entry: EntryRef) -> bool {
        let removed = entry.kind == Kind::Commit && self.commits.remove(entry.slot);
        if removed {
            self.generation += 1;
        }
        removed
    }

    // ---- sessions ----------------------------------------------------------

    /// Register a session by its id and the spellings of its names and
    /// handles that link (which spellings link is the session source's
    /// decision, TLINK-AREQ2 and TLINK-AREQ9).
    pub fn add_session(
        &mut self,
        id: &[u8],
        spellings: &[&str],
    ) -> Result<EntryRef, RegistryError> {
        let slot = self.sessions.insert(id)?;
        let index = slot as usize;
        if self.session_spellings.len() <= index {
            self.session_spellings.resize_with(index + 1, Vec::new);
        }
        let mut key = String::new();
        for spelling in spellings {
            key.clear();
            normalize_session_spelling(spelling, &mut key);
            if self.session_spellings[index].iter().any(|s| **s == *key) {
                continue;
            }
            self.session_names.insert(&key, slot);
            self.session_spellings[index].push(key.as_str().into());
        }
        self.generation += 1;
        Ok(EntryRef {
            kind: Kind::Session,
            slot,
        })
    }

    /// Forget a session and all its spellings.
    pub fn remove_session(&mut self, entry: EntryRef) -> bool {
        if entry.kind != Kind::Session || !self.sessions.remove(entry.slot) {
            return false;
        }
        if let Some(spellings) = self.session_spellings.get_mut(entry.slot as usize) {
            for spelling in spellings.drain(..) {
                self.session_names.remove(&spelling, entry.slot);
            }
        }
        self.generation += 1;
        true
    }

    // ---- lookup ------------------------------------------------------------

    /// What `entry` names, while it is registered.
    pub fn target(&self, entry: EntryRef) -> Option<Target<'_>> {
        let slot = entry.slot as usize;
        match entry.kind {
            Kind::File => self.files.get(slot)?.as_deref().map(Target::File),
            Kind::Milestone | Kind::Issue | Kind::Requirement => match self.docs.get(slot)? {
                Some((kind, target)) if *kind == entry.kind => Some(Target::Doc(target)),
                _ => None,
            },
            Kind::Commit => self.commits.id(entry.slot).map(Target::Commit),
            Kind::Session => self.sessions.id(entry.slot).map(Target::Session),
            Kind::Url => None,
        }
    }

    /// Resolve one candidate token: append its entries to `out` and return
    /// their kind, or `None` (and `out` unchanged) when the token is no known
    /// identifier. Kinds are tried in [`Kind::ALL`] order and the first that
    /// knows the token wins. A URL candidate returns [`Kind::Url`] with no
    /// entries. `scratch` is reused between calls so a lookup allocates
    /// nothing in the steady state.
    ///
    /// Each kind costs at most a fixed number of hash probes, none of which
    /// grows with the number of registered identifiers (CLK-REQ5); only the
    /// number of entries appended (the candidates a token names) varies.
    pub fn resolve(
        &self,
        candidate: &Candidate<'_>,
        ctx: &LookupContext<'_>,
        scratch: &mut Scratch,
        out: &mut Vec<EntryRef>,
    ) -> Option<Kind> {
        if candidate.url {
            return Some(Kind::Url);
        }
        let text = candidate.text;
        if self.resolve_session_name(text, scratch, out) {
            return Some(Kind::Session);
        }
        let (core, _location) = token::split_location(text);
        if self.resolve_file(core, ctx, scratch, out) {
            return Some(Kind::File);
        }
        if token::is_requirement_id(text) && push(&self.requirements, text, Kind::Requirement, out)
        {
            return Some(Kind::Requirement);
        }
        if token::is_milestone_id(text) && push(&self.milestones, text, Kind::Milestone, out) {
            return Some(Kind::Milestone);
        }
        if token::is_issue_id(text) && push(&self.issues, text, Kind::Issue, out) {
            return Some(Kind::Issue);
        }
        if text.len() >= MIN_COMMIT_DIGITS {
            if let Some(hex) = HexToken::parse(text) {
                let before = out.len();
                self.commits.lookup_each(&hex, |slot| {
                    out.push(EntryRef {
                        kind: Kind::Commit,
                        slot,
                    })
                });
                if out.len() > before {
                    return Some(Kind::Commit);
                }
            }
        }
        if token::is_session_id_prefix(text, MIN_SESSION_DIGITS) {
            if let Some(hex) = HexToken::parse_skipping_dashes(text) {
                let before = out.len();
                self.sessions.lookup_each(&hex, |slot| {
                    out.push(EntryRef {
                        kind: Kind::Session,
                        slot,
                    })
                });
                if out.len() > before {
                    return Some(Kind::Session);
                }
            }
        }
        None
    }

    fn resolve_session_name(
        &self,
        text: &str,
        scratch: &mut Scratch,
        out: &mut Vec<EntryRef>,
    ) -> bool {
        if !text.contains([':', '@']) || self.session_names.is_empty() {
            return false;
        }
        let key = &mut scratch.normalized;
        key.clear();
        normalize_session_spelling(text, key);
        push(&self.session_names, key, Kind::Session, out)
    }

    fn resolve_file(
        &self,
        core: &str,
        ctx: &LookupContext<'_>,
        scratch: &mut Scratch,
        out: &mut Vec<EntryRef>,
    ) -> bool {
        if !token::looks_like_path(core) {
            return false;
        }
        let Scratch { joined, normalized } = scratch;
        joined.clear();
        normalized.clear();
        let full = if let Some(rest) = core.strip_prefix("~/") {
            let Some(home) = ctx.home else {
                return false;
            };
            let home = home.trim_end_matches('/');
            // `~/x` is the absolute `<home>/x`; it names a workspace file only
            // when that lies under the root.
            match strip_root(&self.root, home) {
                Some(home_rel) => {
                    if !home_rel.is_empty() {
                        joined.push_str(home_rel);
                        joined.push('/');
                    }
                    joined.push_str(rest);
                }
                None => {
                    let Some(below) = rest_under_root(&self.root, home, rest) else {
                        return false;
                    };
                    joined.push_str(below);
                }
            }
            true
        } else if core.starts_with('/') {
            let Some(rel) = strip_root(&self.root, core) else {
                return false;
            };
            joined.push_str(rel);
            true
        } else if core.starts_with("./") || core.starts_with("../") {
            if let Some(cwd) = ctx.cwd_rel.filter(|c| !c.is_empty()) {
                joined.push_str(cwd);
                joined.push('/');
            }
            joined.push_str(core);
            true
        } else {
            false
        };
        if !token::normalize_rel_into(if full { joined.as_str() } else { core }, normalized) {
            return false;
        }
        let norm = normalized.as_str();
        if full {
            return push(&self.file_by_full, norm, Kind::File, out);
        }
        if push(&self.file_by_suffix, norm, Kind::File, out) {
            return true;
        }
        // A unified-diff header cites `a/<path>` and `b/<path>`; the prefix is
        // not part of the path (TLINK-AREQ1).
        match norm.strip_prefix("a/").or_else(|| norm.strip_prefix("b/")) {
            Some(rest) => push(&self.file_by_suffix, rest, Kind::File, out),
            None => false,
        }
    }
}

/// Append the entries `key` names in `index` as `kind`; whether there were any.
fn push(index: &ExactIndex, key: &str, kind: Kind, out: &mut Vec<EntryRef>) -> bool {
    let slots = index.get(key);
    out.extend(slots.iter().map(|&slot| EntryRef { kind, slot }));
    !slots.is_empty()
}

fn alternate_requirement_id(id: &str) -> Option<String> {
    if let Some((ns, n)) = id.rsplit_once("-REQ") {
        Some(format!("{ns}-AREQ{n}"))
    } else if let Some((ns, n)) = id.rsplit_once("-AREQ") {
        Some(format!("{ns}-REQ{n}"))
    } else {
        None
    }
}

fn next_slot(len: usize) -> u32 {
    u32::try_from(len).expect("more than u32::MAX registry entries of one kind")
}

/// `path` relative to `root`, when it lies under it (`root` itself is "").
fn strip_root<'p>(root: &str, path: &'p str) -> Option<&'p str> {
    let rest = path.strip_prefix(root)?;
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix('/')
    }
}

/// For `~/rest` with a home outside the root: the part of `rest` below the
/// root, when `<home>/<rest>` lies under it.
fn rest_under_root<'p>(root: &str, home: &str, rest: &'p str) -> Option<&'p str> {
    let root_below_home = strip_root(home, root)?;
    let below = rest.strip_prefix(root_below_home)?;
    below.strip_prefix('/')
}

/// The component suffixes of a normalized relative path, shortest first:
/// `a/b/c.rs` → `c.rs`, `b/c.rs`, `a/b/c.rs`.
fn component_suffixes(path: &str) -> impl Iterator<Item = &str> {
    let starts = std::iter::once(path.len())
        .chain(path.rmatch_indices('/').map(|(i, _)| i))
        .collect::<Vec<_>>();
    let mut out: Vec<&str> = starts.iter().skip(1).map(|&i| &path[i + 1..]).collect();
    out.push(path);
    out.into_iter()
}

/// Normalize a session name or handle spelling into `out`: the qualifier of
/// a `<qualifier>:<name>` handle compares case-insensitively (host names,
/// RFC 4343), the name exactly (TLINK-AREQ9).
pub fn normalize_session_spelling(spelling: &str, out: &mut String) {
    match spelling.split_once(':') {
        Some((qualifier, name)) => {
            out.extend(qualifier.chars().map(|c| c.to_ascii_lowercase()));
            out.push(':');
            out.push_str(name);
        }
        None => out.push_str(spelling),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(text: &str) -> Candidate<'_> {
        Candidate {
            text,
            char_start: 0,
            char_end: text.chars().count(),
            url: false,
        }
    }

    fn resolve(
        reg: &Registry,
        text: &str,
        ctx: &LookupContext<'_>,
    ) -> (Option<Kind>, Vec<EntryRef>) {
        let mut out = Vec::new();
        let kind = reg.resolve(&candidate(text), ctx, &mut Scratch::default(), &mut out);
        (kind, out)
    }

    fn files(reg: &Registry, text: &str, ctx: &LookupContext<'_>) -> Vec<String> {
        let (_, entries) = resolve(reg, text, ctx);
        let mut paths: Vec<String> = entries
            .iter()
            .filter_map(|e| match reg.target(*e) {
                Some(Target::File(p)) => Some(p.to_string()),
                _ => None,
            })
            .collect();
        paths.sort();
        paths
    }

    fn workspace() -> Registry {
        let mut reg = Registry::new("/w", 20);
        for p in [
            "crates/a/src/lib.rs",
            "crates/b/src/lib.rs",
            "crates/a/Cargo.toml",
            "README.md",
        ] {
            reg.add_file(p).unwrap();
        }
        reg
    }

    #[test]
    fn file_citations_resolve_absolute_relative_bare_and_suffixed() {
        let reg = workspace();
        let root = LookupContext::default();
        assert_eq!(
            files(&reg, "/w/crates/a/src/lib.rs", &root),
            vec!["crates/a/src/lib.rs"]
        );
        assert_eq!(
            files(&reg, "a/src/lib.rs:12:3", &root),
            vec!["crates/a/src/lib.rs"]
        );
        assert_eq!(
            files(&reg, "lib.rs", &root),
            vec!["crates/a/src/lib.rs", "crates/b/src/lib.rs"]
        );
        let in_b = LookupContext {
            cwd_rel: Some("crates/b"),
            home: None,
        };
        assert_eq!(
            files(&reg, "./src/lib.rs", &in_b),
            vec!["crates/b/src/lib.rs"]
        );
        assert_eq!(
            files(&reg, "../a/Cargo.toml", &in_b),
            vec!["crates/a/Cargo.toml"]
        );
        let home = LookupContext {
            cwd_rel: None,
            home: Some("/"),
        };
        assert_eq!(files(&reg, "~/w/README.md", &home), vec!["README.md"]);
        // Diff header prefixes.
        assert_eq!(
            files(&reg, "b/crates/a/Cargo.toml", &root),
            vec!["crates/a/Cargo.toml"]
        );
    }

    #[test]
    fn non_files_stay_inert() {
        let reg = workspace();
        let root = LookupContext::default();
        for text in [
            "/elsewhere/lib.rs",
            "src/missing.rs",
            "ib.rs",
            "rates/a/src/lib.rs",
            "../lib.rs",
        ] {
            assert_eq!(resolve(&reg, text, &root), (None, vec![]), "{text}");
        }
    }

    #[test]
    fn removed_files_stop_resolving() {
        let mut reg = workspace();
        let generation = reg.generation();
        assert!(reg.remove_file("crates/b/src/lib.rs"));
        assert!(reg.generation() > generation);
        assert_eq!(
            files(&reg, "lib.rs", &LookupContext::default()),
            vec!["crates/a/src/lib.rs"]
        );
        assert!(!reg.remove_file("crates/b/src/lib.rs"));
    }

    #[test]
    fn docs_resolve_by_kind_with_ambiguity() {
        let mut reg = workspace();
        let doc = |id: &str, file: &str| DocTarget {
            id: id.into(),
            file: file.into(),
            line: 1,
        };
        let m1 = reg.add_doc(Kind::Milestone, doc("M1", "milestones/a.milestones.org")).unwrap();
        reg.add_doc(Kind::Milestone, doc("M1", "milestones/b.milestones.org")).unwrap();
        reg.add_doc(
            Kind::Requirement,
            doc("CLK-REQ5", "specs/Clickable-Identifiers.md"),
        )
        .unwrap();
        let ctx = LookupContext::default();
        assert_eq!(resolve(&reg, "M1", &ctx).1.len(), 2);
        assert_eq!(resolve(&reg, "CLK-REQ5", &ctx).0, Some(Kind::Requirement));
        assert_eq!(resolve(&reg, "CLK-REQ99", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "M99", &ctx), (None, vec![]));
        assert!(reg.remove_doc(m1));
        assert_eq!(resolve(&reg, "M1", &ctx).1.len(), 1);
        assert!(reg.add_doc(Kind::Requirement, doc("M1", "x")).is_err());
    }

    #[test]
    fn commits_and_sessions() {
        let mut reg = workspace();
        let commit: Vec<u8> = (0..20).map(|i| (i * 13 + 0x3f) as u8).collect();
        let hex: String = commit.iter().map(|b| format!("{b:02x}")).collect();
        let c = reg.add_commit(&commit).unwrap();
        let ctx = LookupContext::default();
        assert_eq!(resolve(&reg, &hex, &ctx), (Some(Kind::Commit), vec![c]));
        assert_eq!(
            resolve(&reg, &hex[..7], &ctx),
            (Some(Kind::Commit), vec![c])
        );
        assert_eq!(resolve(&reg, &hex[..6], &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "deadbeef", &ctx), (None, vec![]));

        let id: Vec<u8> = (0..16).map(|i| (i * 17 + 0x1b) as u8).collect();
        let s = reg
            .add_session(
                &id,
                &["nixos-ci-bare-004:clk-impl@clk-mgr", "clk-impl@clk-mgr"],
            )
            .unwrap();
        let uuid: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let canonical = format!(
            "{}-{}-{}-{}-{}",
            &uuid[..8],
            &uuid[8..12],
            &uuid[12..16],
            &uuid[16..20],
            &uuid[20..]
        );
        assert_eq!(
            resolve(&reg, &canonical, &ctx),
            (Some(Kind::Session), vec![s])
        );
        assert_eq!(
            resolve(&reg, &canonical[..8], &ctx),
            (Some(Kind::Session), vec![s])
        );
        assert_eq!(
            resolve(&reg, &canonical[..13], &ctx),
            (Some(Kind::Session), vec![s])
        );
        assert_eq!(
            resolve(&reg, "NixOS-CI-Bare-004:clk-impl@clk-mgr", &ctx),
            (Some(Kind::Session), vec![s])
        );
        assert_eq!(
            resolve(&reg, "nixos-ci-bare-004:CLK-impl@clk-mgr", &ctx),
            (None, vec![])
        );
        assert!(reg.remove_session(s));
        assert_eq!(resolve(&reg, "clk-impl@clk-mgr", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, &canonical[..8], &ctx), (None, vec![]));
    }

    #[test]
    fn suffixes() {
        assert_eq!(
            component_suffixes("a/b/c.rs").collect::<Vec<_>>(),
            vec!["c.rs", "b/c.rs", "a/b/c.rs"]
        );
        assert_eq!(component_suffixes("c.rs").collect::<Vec<_>>(), vec!["c.rs"]);
    }

    #[test]
    fn legacy_areq_and_req_spellings_resolve_without_collision() {
        let mut reg = workspace();
        let ctx = LookupContext::default();
        let doc = |id: &str, file: &str| DocTarget {
            id: id.into(),
            file: file.into(),
            line: 1,
        };
        let clk5 = reg
            .add_doc(
                Kind::Requirement,
                doc("CLK-REQ5", "specs/Clickable-Identifiers.md"),
            )
            .unwrap();
        let xa5 = reg
            .add_doc(
                Kind::Requirement,
                doc("XA-REQ5", "specs/Clickable-Identifiers.md"),
            )
            .unwrap();

        // Both -REQ and legacy -AREQ resolve to the registered DocTarget.
        assert_eq!(
            resolve(&reg, "CLK-REQ5", &ctx),
            (Some(Kind::Requirement), vec![clk5])
        );
        assert_eq!(
            resolve(&reg, "CLK-AREQ5", &ctx),
            (Some(Kind::Requirement), vec![clk5])
        );
        assert_eq!(
            resolve(&reg, "XA-REQ5", &ctx),
            (Some(Kind::Requirement), vec![xa5])
        );
        assert_eq!(
            resolve(&reg, "XA-AREQ5", &ctx),
            (Some(Kind::Requirement), vec![xa5])
        );

        // Negative controls: different number, different namespace, and XA-REQ5 vs X-AREQ5 boundary.
        assert_eq!(resolve(&reg, "CLK-AREQ6", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "OTHER-AREQ5", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "X-AREQ5", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "X-REQ5", &ctx), (None, vec![]));

        // Removing the doc removes both spellings symmetrically.
        assert!(reg.remove_doc(clk5));
        assert_eq!(resolve(&reg, "CLK-REQ5", &ctx), (None, vec![]));
        assert_eq!(resolve(&reg, "CLK-AREQ5", &ctx), (None, vec![]));
    }
}
