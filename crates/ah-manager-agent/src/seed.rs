// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seed every spawned Manager session starts from
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only, and
//! § Zero-Compaction Rolling Session Restart; operator decision,
//! 2026-11-13).
//!
//! There is no long-lived Manager session: each event spawns one, seeded
//! from the Manager context. A provider caches a prompt by its exact
//! prefix, so a spawn reuses the previous spawn's cache only if its seed
//! starts with the previous seed byte for byte. This module renders the seed
//! in the spec's fixed order, the most stable parts first and the journal
//! last, and guarantees the property the cache depends on: between two
//! rolling restarts, a journal that only grows yields seeds that only grow,
//! each starting with the one before.
//!
//! It also decides the **rolling restart** ([`plan_journal`]): when the
//! journal part outgrows its window, the deltas so far are folded into the
//! Workspace Index and the Behavior Files, the baseline moves forward, and
//! the prefix starts over. The decision is a pure function of the ordered
//! journal and the two token settings, so every host computes the same
//! baseline and nothing is kept across a server restart.
//!
//! The module says what the prefix holds, not how a session gets it: a
//! fresh session given the seed, a native fork or any other mechanism must
//! produce this prefix. Reading the journal from the workspace root
//! repository, in its history order, is [`crate::seed_source`]'s.

use std::fmt::Write as _;

/// A file the seed carries, by its workspace-relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedFile {
    /// The path, as the seed names it.
    pub path: String,
    /// The file's content, copied verbatim.
    pub text: String,
}

/// Which stable part of the seed a [`Delta`] edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaKind {
    /// The Workspace Index (`[WORKSPACE-INDEX-DELTA]`).
    WorkspaceIndex,
    /// A Manager Behavior File (`[MANAGER-BEHAVIOR-DELTA]`).
    Behavior,
}

/// An edit to the Workspace Index or a Behavior File, which the seed carries
/// as a diff until a rolling restart folds it into the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    /// Which part it edits.
    pub kind: DeltaKind,
    /// The edited file's workspace-relative path.
    pub path: String,
    /// The edit as unified diff hunks, which the seed copies verbatim.
    pub diff: String,
    /// The whole file after the edit, or `None` when the edit deleted it:
    /// what a restart folds in.
    pub after: Option<String>,
}

/// One item of the journal, in seed order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalItem {
    /// A Manager Journal entry file, as it was when it was added.
    Entry(SeedFile),
    /// An edit to the Workspace Index or a Behavior File.
    Delta(Delta),
}

/// Everything a seed is rendered from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedSource {
    /// The shared Manager role prompt (`ah-lib/agents/Manager-Agent.md`).
    pub role_prompt: String,
    /// `manager-behavior-paths`: files, or directories whose files are
    /// Behavior Files. The seed orders the Behavior Files by the first of
    /// these that covers each, then by path.
    pub behavior_paths: Vec<String>,
    /// `workspace-index-path`.
    pub workspace_index_path: String,
    /// The Workspace Index before the journal's first item, `None` when it
    /// did not exist.
    pub base_index: Option<String>,
    /// The Behavior Files before the journal's first item.
    pub base_behavior: Vec<SeedFile>,
    /// The whole committed journal, in seed order: entries in the order
    /// they were added to the workspace root repository's history, with the
    /// deltas where they were made.
    pub journal: Vec<JournalItem>,
    /// The working tree's uncommitted work: new entries by file name, then
    /// each edited index or Behavior File as one diff against the last
    /// commit. Not append-only, so it is not part of the seed; the caller
    /// puts [`render_uncommitted`] after it (part 7).
    pub uncommitted: Vec<JournalItem>,
}

/// The rolling restart's two settings, in estimated tokens
/// (`manager-journal-window-tokens`, `manager-journal-retain-tokens`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalWindow {
    /// The journal part past which a spawn restarts.
    pub window_tokens: usize,
    /// What a restart keeps of the journal's entries.
    pub retain_tokens: usize,
}

/// A retain budget that is not below the window
/// (`specs/Manager-Agent.md` § Zero-Compaction Rolling Session Restart,
/// item 2): the journal a restart kept would cross the window again within
/// an item or two, and nearly every spawn would restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "manager-journal-retain-tokens ({retain_tokens}) must be less than \
     manager-journal-window-tokens ({window_tokens})"
)]
pub struct InvalidJournalWindow {
    /// The configured window.
    pub window_tokens: usize,
    /// The configured retain budget.
    pub retain_tokens: usize,
}

impl JournalWindow {
    /// The window of the two settings, refused when the retain budget is
    /// not below the window.
    pub fn new(window_tokens: usize, retain_tokens: usize) -> Result<Self, InvalidJournalWindow> {
        if retain_tokens >= window_tokens {
            return Err(InvalidJournalWindow {
                window_tokens,
                retain_tokens,
            });
        }
        Ok(Self {
            window_tokens,
            retain_tokens,
        })
    }
}

impl Default for JournalWindow {
    fn default() -> Self {
        Self {
            window_tokens: 40_000,
            retain_tokens: 20_000,
        }
    }
}

/// Where the seed's journal part stands once the journal is replayed: the
/// result of every rolling restart the journal has gone through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JournalPlan {
    /// The items before this index are folded: their deltas are part of the
    /// Workspace Index and the Behavior Files, and leave the journal part.
    pub fold_point: usize,
    /// The first entry the journal part holds. Between it and
    /// [`Self::fold_point`] the journal part holds the entries only; from
    /// the fold point on, every item. Equal to the fold point when the last
    /// restart kept no entry.
    pub baseline: usize,
    /// How many rolling restarts the journal has gone through, which counts
    /// the seed's generations.
    pub restarts: u64,
}

impl JournalPlan {
    /// The items of `journal` the seed's journal part holds, in order.
    pub fn journal_part<'a>(&self, journal: &'a [JournalItem]) -> Vec<&'a JournalItem> {
        journal
            .iter()
            .enumerate()
            .skip(self.baseline)
            .filter(|(index, item)| {
                *index >= self.fold_point || matches!(item, JournalItem::Entry(_))
            })
            .map(|(_, item)| item)
            .collect()
    }
}

/// A rendered seed and the plan it was rendered by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seed {
    /// The seed: parts 2 to 6 of the spec's order. Parts 1 (the agent's own
    /// prompt and tools) and 7 (the standing state and the event's prompt)
    /// are not Agent Harbor's to render here: the agent puts part 1 before
    /// it, and the caller puts part 7 after it.
    pub text: String,
    /// Where its journal part begins.
    pub plan: JournalPlan,
    /// Where in [`Self::text`] the journal part's first item would begin:
    /// everything before it is the seed's journal-free start.
    pub journal_start: usize,
    /// The byte range in [`Self::text`] of each item of the journal part,
    /// in order; together they run from [`Self::journal_start`] to the end.
    pub journal_items: Vec<std::ops::Range<usize>>,
}

impl Seed {
    /// The seed before its journal part: the role prompt, the Behavior
    /// Files, the Workspace Index and the journal's heading. A mechanism
    /// that feeds the journal to a baseline item by item starts it with
    /// this.
    pub fn start(&self) -> &str {
        &self.text[..self.journal_start]
    }

    /// Each item of the journal part as the seed renders it, in order:
    /// [`Self::start`] and then these, concatenated, are [`Self::text`].
    pub fn journal_items(&self) -> impl Iterator<Item = &str> {
        self.journal_items.iter().map(|range| &self.text[range.clone()])
    }
}

/// The token estimate the window is measured in: bytes divided by four,
/// rounded up. Deliberately not a tokenizer: every host must compute the
/// same restart point from the same bytes, whatever agent or model it runs.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// The size of `item` as the seed renders it, in bytes. The window is
/// measured over the journal part's rendered items as a whole, so their
/// bytes are added up before the estimate rounds.
fn item_bytes(item: &JournalItem) -> usize {
    let mut rendered = String::new();
    render_item(&mut rendered, item);
    rendered.len()
}

/// [`estimate_tokens`] of a byte count.
fn bytes_to_tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

/// Replays `journal` item by item and returns where its journal part stands.
///
/// The edits made before the first entry are folded from the start: until
/// there is an entry there is no journal part whose cache they would keep,
/// and folding them puts the Workspace Index and the Behavior Files in
/// parts 3 and 4 rather than as creation diffs in the journal part.
///
/// While the journal part (the kept entries, then every item from the fold
/// point on) fits in `window.window_tokens`, nothing moves, so every spawn
/// in between extends the previous spawn's seed. When an item would make it
/// exceed the window, the journal restarts at that item: every delta up to
/// and including it is folded, and the baseline moves to the oldest entry
/// such that the entries from it on fit in `window.retain_tokens`; when even
/// the newest entry does not fit, no entry is kept. The baseline never moves
/// back: an entry that left at a restart did not fit the retain budget with
/// the entries after it, and those are all still there, so the scan for the
/// new baseline stops at the previous one.
pub fn plan_journal(journal: &[JournalItem], window: JournalWindow) -> JournalPlan {
    let sizes: Vec<usize> = journal.iter().map(item_bytes).collect();
    let first_entry = journal
        .iter()
        .position(|item| matches!(item, JournalItem::Entry(_)))
        .unwrap_or(journal.len());
    let mut plan = JournalPlan {
        fold_point: first_entry,
        baseline: first_entry,
        restarts: 0,
    };
    let mut held = 0;
    for (index, size) in sizes.iter().enumerate().skip(first_entry) {
        held += size;
        if bytes_to_tokens(held) <= window.window_tokens {
            continue;
        }
        let previous_baseline = plan.baseline;
        plan.fold_point = index + 1;
        plan.baseline = plan.fold_point;
        plan.restarts += 1;
        held = 0;
        for (kept, item) in journal.iter().enumerate().take(index + 1).skip(previous_baseline).rev()
        {
            if !matches!(item, JournalItem::Entry(_)) {
                continue;
            }
            if bytes_to_tokens(held + sizes[kept]) > window.retain_tokens {
                break;
            }
            held += sizes[kept];
            plan.baseline = kept;
        }
    }
    plan
}

/// Renders `source`'s seed with the journal replayed through
/// [`plan_journal`].
pub fn build_seed(source: &SeedSource, window: JournalWindow) -> Seed {
    let plan = plan_journal(&source.journal, window);
    let (text, journal_start, journal_items) = render_seed_with_items(source, &plan);
    Seed {
        text,
        plan,
        journal_start,
        journal_items,
    }
}

/// The seed of `source` as `plan` places its journal part, in the fixed
/// order of `specs/Manager-Agent.md` § The seed: the role prompt, the
/// Behavior Files, the Workspace Index, then the journal part. The stable
/// parts are as they were at the fold point. Nothing follows the journal
/// part, so a later item only appends to the seed.
pub fn render_seed(source: &SeedSource, plan: &JournalPlan) -> String {
    render_seed_with_items(source, plan).0
}

/// [`render_seed`], with where its journal part begins and the byte range
/// of each of the journal part's items.
fn render_seed_with_items(
    source: &SeedSource,
    plan: &JournalPlan,
) -> (String, usize, Vec<std::ops::Range<usize>>) {
    let (index, behavior) = folded_parts(source, plan.fold_point);
    let mut seed = String::new();
    seed.push_str("# Manager role\n\n");
    push_block(&mut seed, &source.role_prompt);
    seed.push_str("# Manager behavior files\n\n");
    for file in &behavior {
        push_file(&mut seed, &file.path, &file.text);
    }
    seed.push_str("# Workspace index\n\n");
    push_file(
        &mut seed,
        &source.workspace_index_path,
        index.as_deref().unwrap_or(""),
    );
    seed.push_str("# Manager journal\n\n");
    let journal_start = seed.len();
    let mut items = Vec::new();
    for item in plan.journal_part(&source.journal) {
        let start = seed.len();
        render_item(&mut seed, item);
        items.push(start..seed.len());
    }
    (seed, journal_start, items)
}

/// The working tree's uncommitted work as the event part renders it, after
/// the seed (part 7); empty when there is none. Rendered like journal items,
/// under its own heading so the session can tell it from the seed.
pub fn render_uncommitted(source: &SeedSource) -> String {
    let mut out = String::new();
    if source.uncommitted.is_empty() {
        return out;
    }
    out.push_str("# Uncommitted Manager context\n\n");
    for item in &source.uncommitted {
        render_item(&mut out, item);
    }
    out
}

/// The Workspace Index and the Behavior Files, in seed order, with every
/// delta before `fold_point` applied.
fn folded_parts(source: &SeedSource, fold_point: usize) -> (Option<String>, Vec<SeedFile>) {
    let mut index = source.base_index.clone();
    let mut behavior = source.base_behavior.clone();
    for item in source.journal.iter().take(fold_point) {
        let JournalItem::Delta(delta) = item else {
            continue;
        };
        match delta.kind {
            DeltaKind::WorkspaceIndex => index = delta.after.clone(),
            DeltaKind::Behavior => {
                behavior.retain(|file| file.path != delta.path);
                if let Some(text) = &delta.after {
                    behavior.push(SeedFile {
                        path: delta.path.clone(),
                        text: text.clone(),
                    });
                }
            }
        }
    }
    behavior.sort_by_cached_key(|file| {
        (
            behavior_rank(&source.behavior_paths, &file.path),
            file.path.clone(),
        )
    });
    (index, behavior)
}

/// The position in `manager-behavior-paths` of the first entry that names
/// `path` or a directory holding it; past the end when none does.
pub fn behavior_rank(behavior_paths: &[String], path: &str) -> usize {
    behavior_paths
        .iter()
        .position(|configured| {
            let configured = configured.trim_end_matches('/');
            path == configured
                || path.strip_prefix(configured).is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or(behavior_paths.len())
}

fn render_item(out: &mut String, item: &JournalItem) {
    match item {
        JournalItem::Entry(file) => push_file(out, &file.path, &file.text),
        JournalItem::Delta(delta) => {
            let marker = match delta.kind {
                DeltaKind::WorkspaceIndex => "[WORKSPACE-INDEX-DELTA]",
                DeltaKind::Behavior => "[MANAGER-BEHAVIOR-DELTA]",
            };
            push_file(out, &format!("{marker} {}", delta.path), &delta.diff);
        }
    }
}

fn push_file(out: &mut String, heading: &str, text: &str) {
    let _ = write!(out, "## {heading}\n\n");
    push_block(out, text);
}

/// `text`, ending in exactly one newline, then a blank line, so the next
/// heading starts a line whatever the file ends with.
fn push_block(out: &mut String, text: &str) {
    out.push_str(text.trim_end_matches('\n'));
    out.push_str("\n\n");
}

#[cfg(test)]
#[path = "seed_tests.rs"]
mod tests;
