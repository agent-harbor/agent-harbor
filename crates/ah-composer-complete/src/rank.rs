// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ranking of the composers' non-file items, the TUI dashboard's:
//! names (workflows, agent commands) by fuzzy score; commands by
//! case-sensitive prefix, shell-sourced first, then the longer prefix match,
//! then the shorter name; terms by case-insensitive prefix, the exact-case
//! prefix first, then the shorter term, then alphabetically.

use std::cmp::Ordering;

use nucleo_matcher::Matcher;

use crate::file_index::fuzzy_pattern;

/// The indices of `names` that fuzzy-match `query`, best first (ties: the
/// shorter name, then the original order); an empty query keeps every name in
/// order with score 0.
pub fn fuzzy_rank<S: AsRef<str>>(
    query: &str,
    names: &[S],
    matcher: &mut Matcher,
) -> Vec<(usize, u32)> {
    if query.is_empty() {
        return (0..names.len()).map(|i| (i, 0)).collect();
    }
    let pattern = fuzzy_pattern(query);
    let mut ranked: Vec<(usize, u32)> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let hay = nucleo_matcher::Utf32String::from(name.as_ref());
            pattern.score(hay.slice(..), matcher).map(|score| (i, score))
        })
        .collect();
    ranked.sort_by(|(ia, sa), (ib, sb)| {
        sb.cmp(sa)
            .then_with(|| names[*ia].as_ref().len().cmp(&names[*ib].as_ref().len()))
            .then_with(|| ia.cmp(ib))
    });
    ranked
}

/// One command candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCandidate {
    pub name: String,
    /// Came from the shell (a builtin or the shell's own completion), not
    /// from a `$PATH` scan.
    pub from_shell: bool,
}

/// The candidates whose name starts with `prefix` (case-sensitive), in the
/// dashboard's order.
pub fn rank_commands(prefix: &str, candidates: &[CommandCandidate]) -> Vec<usize> {
    let mut ranked: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name.starts_with(prefix))
        .map(|(i, _)| i)
        .collect();
    ranked.sort_by(|&a, &b| {
        let (ca, cb) = (&candidates[a], &candidates[b]);
        cb.from_shell
            .cmp(&ca.from_shell)
            .then_with(|| ca.name.len().cmp(&cb.name.len()))
            .then_with(|| ca.name.cmp(&cb.name))
    });
    ranked.dedup_by(|a, b| candidates[*a].name == candidates[*b].name);
    ranked
}

/// The terms that start with `prefix` case-insensitively, in the dashboard's
/// order.
pub fn rank_terms<S: AsRef<str>>(prefix: &str, terms: &[S]) -> Vec<usize> {
    let lower = prefix.to_lowercase();
    let mut ranked: Vec<usize> = terms
        .iter()
        .enumerate()
        .filter(|(_, t)| t.as_ref().to_lowercase().starts_with(&lower))
        .map(|(i, _)| i)
        .collect();
    ranked.sort_by(|&a, &b| {
        let (ta, tb) = (terms[a].as_ref(), terms[b].as_ref());
        let exact = |t: &str| t.starts_with(prefix);
        exact(tb)
            .cmp(&exact(ta))
            .then_with(|| ta.len().cmp(&tb.len()))
            .then_with(|| ta.cmp(tb))
            .then(Ordering::Equal)
    });
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_rank_by_fuzzy_score() {
        let mut m = Matcher::new(nucleo_matcher::Config::DEFAULT);
        let names = ["release-notes", "review", "rebase-onto-main"];
        let ranked = fuzzy_rank("rev", &names, &mut m);
        assert_eq!(names[ranked[0].0], "review");
        assert_eq!(fuzzy_rank("", &names, &mut m).len(), 3);
    }

    #[test]
    fn commands_shell_first_then_shorter() {
        let c = |n: &str, s| CommandCandidate {
            name: n.into(),
            from_shell: s,
        };
        let cands = [
            c("gitk", false),
            c("git", false),
            c("gi", true),
            c("Git", false),
        ];
        let ranked: Vec<&str> =
            rank_commands("gi", &cands).iter().map(|&i| cands[i].name.as_str()).collect();
        assert_eq!(ranked, ["gi", "git", "gitk"]);
    }

    #[test]
    fn terms_exact_case_first() {
        let terms = ["Authorize", "authenticate", "auth", "other"];
        let ranked: Vec<&str> = rank_terms("au", &terms).iter().map(|&i| terms[i]).collect();
        assert_eq!(ranked, ["auth", "authenticate", "Authorize"]);
    }
}
