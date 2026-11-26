// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `@` file index: a sorted path list for short needles and a trigram
//! prefilter for longer ones, then Nucleo fuzzy scoring (`CaseMatching::Ignore`,
//! `Normalization::Smart`, `AtomKind::Fuzzy`) over the full path, max'd with
//! the basename's score plus [`BASENAME_BONUS`]; ties go to the shorter path,
//! then the alphabetically first.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;

use nucleo_matcher::Matcher;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};

/// Needles this long or shorter use path-prefix candidates.
pub const SHORT_QUERY_LEN: usize = 2;
/// How many of the rarest trigrams narrow the candidates.
pub const MAX_TRIGRAMS: usize = 6;
/// Stop intersecting trigram postings once this few candidates remain.
pub const CANDIDATE_CAP: usize = 1_500;
/// What a basename match adds over a full-path match.
pub const BASENAME_BONUS: u32 = 32;
/// The default number of matches.
pub const DEFAULT_RESULTS: usize = 25;

/// Directories a filesystem scan never enters.
pub const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "dist", "build", ".next"];

#[derive(Clone, Debug)]
struct FileEntry {
    /// Relative path as displayed and inserted (directories end with `/`).
    path: String,
    /// Lowercased with `/` separators, for matching.
    norm: String,
    /// Byte offset in `norm` where the basename starts.
    base_off: usize,
}

/// One scored path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMatch {
    /// Relative path; a directory ends with `/`.
    pub path: String,
    pub score: u32,
}

impl PathMatch {
    pub fn is_dir(&self) -> bool {
        self.path.ends_with('/')
    }
}

/// The index of one workspace's files.
#[derive(Clone, Debug, Default)]
pub struct FileIndex {
    entries: Vec<FileEntry>,
    path_sorted: Vec<(String, u32)>,
    tri_index: HashMap<u32, Vec<u32>>,
}

impl FileIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Index every file and directory under `root` (dotfiles included,
    /// [`SKIP_DIRS`] skipped).
    pub fn build(root: &Path) -> Self {
        Self::from_paths(scan_filesystem_entries(root))
    }

    /// Index `paths`: relative, `/`-separated, directories with a trailing `/`.
    pub fn from_paths(mut paths: Vec<String>) -> Self {
        paths.sort();
        paths.dedup();
        let entries: Vec<FileEntry> = paths
            .into_iter()
            .map(|path| {
                let norm = normalize(&path);
                // As the dashboard always has: a directory's basename is empty (its
                // trailing `/`), so it ranks on its full path.
                let base_off = norm.rfind('/').map_or(0, |i| i + 1);
                FileEntry {
                    path,
                    norm,
                    base_off,
                }
            })
            .collect();
        let mut path_sorted = Vec::with_capacity(entries.len());
        let mut tri_index: HashMap<u32, Vec<u32>> = HashMap::new();
        for (id, entry) in entries.iter().enumerate() {
            let id = id as u32;
            path_sorted.push((entry.norm.clone(), id));
            for tri in trigrams_unique(entry.norm.as_bytes()) {
                tri_index.entry(tri).or_default().push(id);
            }
        }
        path_sorted.sort();
        for list in tri_index.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        Self {
            entries,
            path_sorted,
            tri_index,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every indexed path.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.path.as_str())
    }

    /// The best `limit` matches of `query`. `pattern_cache` keeps the last
    /// compiled pattern for consecutive calls with the same needle.
    pub fn search(
        &self,
        query: &str,
        matcher: &mut Matcher,
        pattern_cache: &mut Option<(String, Pattern)>,
        limit: usize,
    ) -> Vec<PathMatch> {
        let query_norm = normalize(query);
        if query_norm.is_empty() {
            return Vec::new();
        }
        let candidates = if query_norm.len() <= SHORT_QUERY_LEN {
            self.prefix_candidates(&query_norm, limit.clamp(1, 128))
        } else {
            self.trigram_candidates(&query_norm)
        };
        if candidates.is_empty() {
            return Vec::new();
        }
        let pattern = match pattern_cache {
            Some((cached, pattern)) if *cached == query_norm => pattern.clone(),
            _ => {
                let pattern = fuzzy_pattern(&query_norm);
                *pattern_cache = Some((query_norm.clone(), pattern.clone()));
                pattern
            }
        };
        let mut results: Vec<PathMatch> = candidates
            .into_iter()
            .filter_map(|id| {
                let entry = self.entries.get(id as usize)?;
                let full = nucleo_matcher::Utf32String::from(entry.norm.as_str());
                let full_score = pattern.score(full.slice(..), matcher)?;
                let base = nucleo_matcher::Utf32String::from(&entry.norm[entry.base_off..]);
                let base_score = pattern.score(base.slice(..), matcher).unwrap_or(0);
                Some(PathMatch {
                    path: entry.path.clone(),
                    score: base_score.saturating_add(BASENAME_BONUS).max(full_score),
                })
            })
            .collect();
        sort_path_matches(&mut results);
        results.truncate(limit);
        results
    }

    fn prefix_candidates(&self, prefix: &str, limit: usize) -> Vec<u32> {
        let hi_key = format!("{prefix}\u{10FFFF}");
        let lo = self.path_sorted.partition_point(|(name, _)| name.as_str() < prefix);
        let hi = self.path_sorted.partition_point(|(name, _)| name.as_str() < hi_key.as_str());
        self.path_sorted[lo..hi].iter().take(limit).map(|(_, id)| *id).collect()
    }

    fn trigram_candidates(&self, query_norm: &str) -> Vec<u32> {
        let mut scored: Vec<(usize, u32)> = trigrams_unique(query_norm.as_bytes())
            .into_iter()
            .filter_map(|tri| self.tri_index.get(&tri).map(|list| (list.len(), tri)))
            .collect();
        if scored.is_empty() {
            return Vec::new();
        }
        scored.sort_by_key(|(len, _)| *len);
        scored.truncate(MAX_TRIGRAMS);
        let mut candidates = self.tri_index[&scored[0].1].clone();
        for &(_, tri) in scored.iter().skip(1) {
            if candidates.is_empty() {
                break;
            }
            candidates = intersect_sorted(&candidates, &self.tri_index[&tri]);
            if candidates.len() <= CANDIDATE_CAP {
                break;
            }
        }
        if candidates.is_empty() && scored.len() >= 2 {
            candidates = union_sorted(&self.tri_index[&scored[0].1], &self.tri_index[&scored[1].1]);
        }
        candidates.truncate(CANDIDATE_CAP);
        candidates
    }
}

/// The dashboard's order: the higher score, then the shorter path, then the
/// alphabetically first.
pub fn sort_path_matches(results: &mut [PathMatch]) {
    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.path.len().cmp(&b.path.len()))
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// The pattern every fuzzy match of the composers uses.
pub fn fuzzy_pattern(query: &str) -> Pattern {
    Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    )
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

/// Every file and directory under `root`, relative and `/`-separated,
/// directories with a trailing `/`; [`SKIP_DIRS`] are not entered.
pub fn scan_filesystem_entries(root: &Path) -> Vec<String> {
    let mut results = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if file_type.is_dir() && SKIP_DIRS.contains(&name) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if rel.is_empty() {
                continue;
            }
            if file_type.is_dir() {
                results.push(format!("{rel}/"));
                stack.push(path);
            } else {
                results.push(rel);
            }
        }
    }
    results
}

fn trigrams_unique(bytes: &[u8]) -> Vec<u32> {
    if bytes.len() < 3 {
        return Vec::new();
    }
    let mut tris: Vec<u32> = bytes
        .windows(3)
        .map(|w| (w[0] as u32) | ((w[1] as u32) << 8) | ((w[2] as u32) << 16))
        .collect();
    tris.sort_unstable();
    tris.dedup();
    tris
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = a.iter().chain(b.iter()).copied().collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> FileIndex {
        FileIndex::from_paths(
            [
                "src/",
                "src/main.rs",
                "src/lib.rs",
                "webui/shared/src/viewmodel/autocomplete-vm.ts",
                "crates/ah-tui/src/view_model/autocomplete/",
                "crates/ah-tui/src/view_model/autocomplete/mod.rs",
                "README.md",
            ]
            .map(String::from)
            .to_vec(),
        )
    }

    #[test]
    fn a_basename_match_outranks_a_path_match_and_ties_go_to_the_shorter_path() {
        let index = index();
        let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
        let mut cache = None;
        let found = index.search("autoc", &mut matcher, &mut cache, 10);
        assert!(found.iter().any(|m| m.path == "webui/shared/src/viewmodel/autocomplete-vm.ts"));
        assert!(found.windows(2).all(|w| w[0].score >= w[1].score));
        let main = index.search("main", &mut matcher, &mut cache, 10);
        assert_eq!(main[0].path, "src/main.rs");
    }

    #[test]
    fn short_needles_use_path_prefixes() {
        let index = index();
        let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
        let found = index.search("sr", &mut matcher, &mut None, 10);
        assert!(!found.is_empty());
        assert!(found.iter().all(|m| m.path.starts_with("src")));
        assert!(index.search("", &mut matcher, &mut None, 10).is_empty());
    }

    #[test]
    fn directories_keep_their_slash() {
        let index = index();
        let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
        let found = index.search("view_model/auto", &mut matcher, &mut None, 10);
        assert!(found.iter().any(|m| m.is_dir() && m.path.ends_with("autocomplete/")));
    }
}
