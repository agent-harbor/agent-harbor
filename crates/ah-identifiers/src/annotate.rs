// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Annotation: a line of text in, its marks out.
//!
//! The one routine that decides what is marked (CLK-AREQ9). The recorder's
//! stage calls it for each changed logical line of the vt100 grid and for the
//! text of each outgoing session event, so the same text yields the same marks
//! whichever source it came from (`specs/Clickable-Identifiers.md` § "The
//! annotation stage").

use crate::kind::{EntryRef, Kind};
use crate::registry::{LookupContext, Registry, RegistryKey, Scratch};
use crate::token;

/// One marked identifier in a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The kind whose style the mark takes.
    pub kind: Kind,
    /// First char (Unicode scalar value) of the identifier in the line.
    pub char_start: usize,
    /// One past its last char.
    pub char_end: usize,
    /// What it names: one entry is a direct link, several a choice. Empty for
    /// a URL, whose target is its own text.
    pub entries: Vec<EntryRef>,
}

/// Append the marks of `line` to `out`, left to right. Text that names no
/// known identifier yields no mark (CLK-AREQ2).
///
/// The cost is linear in the length of the line and, per candidate token, a
/// bounded number of registry probes that do not depend on the registry's
/// size (CLK-AREQ5).
pub fn annotate_line(
    registry: &Registry,
    ctx: &LookupContext<'_>,
    line: &str,
    scratch: &mut Scratch,
    out: &mut Vec<Mark>,
) {
    let mut entries = Vec::new();
    token::for_each_candidate(line, |candidate| {
        entries.clear();
        if let Some(kind) = registry.resolve(&candidate, ctx, scratch, &mut entries) {
            out.push(Mark {
                kind,
                char_start: candidate.char_start,
                char_end: candidate.char_end,
                entries: entries.clone(),
            });
        }
    });
}

/// A candidate token of a line that resolved to nothing but has the shape of
/// a kind's key: what the stage files in its miss table so a later addition
/// to the registry reaches the text it came from
/// (`specs/Clickable-Identifiers.md` § "Registry sources").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Miss {
    /// The key the token was looked up by.
    pub key: RegistryKey,
    /// The token as cited.
    pub token: String,
    /// First char of the token in the line.
    pub char_start: usize,
    /// One past its last char.
    pub char_end: usize,
}

/// [`annotate_line`], also appending to `misses` every candidate that
/// resolved to nothing, once per key it was looked up by.
pub fn annotate_line_with_misses(
    registry: &Registry,
    ctx: &LookupContext<'_>,
    line: &str,
    scratch: &mut Scratch,
    out: &mut Vec<Mark>,
    misses: &mut Vec<Miss>,
) {
    let mut entries = Vec::new();
    let mut keys = Vec::new();
    token::for_each_candidate(line, |candidate| {
        entries.clear();
        if let Some(kind) = registry.resolve(&candidate, ctx, scratch, &mut entries) {
            out.push(Mark {
                kind,
                char_start: candidate.char_start,
                char_end: candidate.char_end,
                entries: entries.clone(),
            });
            return;
        }
        keys.clear();
        registry.miss_keys(&candidate, ctx, scratch, &mut keys);
        for key in keys.drain(..) {
            misses.push(Miss {
                key,
                token: candidate.text.to_string(),
                char_start: candidate.char_start,
                char_end: candidate.char_end,
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::DocTarget;

    #[test]
    fn marks_known_identifiers_only() {
        let mut reg = Registry::new("/w", 20);
        reg.add_file("crates/ah-identifiers/src/registry.rs").unwrap();
        reg.add_doc(
            Kind::Requirement,
            DocTarget {
                id: "CLK-AREQ5".into(),
                file: "specs/Clickable-Identifiers.md".into(),
                line: 78,
            },
        )
        .unwrap();
        let line = "⏺ Fixed CLK-AREQ5 in registry.rs:42 (not missing.rs, CLK-AREQ99); see https://example.com.";
        let mut marks = Vec::new();
        annotate_line(
            &reg,
            &LookupContext::default(),
            line,
            &mut Scratch::default(),
            &mut marks,
        );
        let chars: Vec<char> = line.chars().collect();
        let marked: Vec<(Kind, String)> = marks
            .iter()
            .map(|m| (m.kind, chars[m.char_start..m.char_end].iter().collect()))
            .collect();
        assert_eq!(
            marked,
            vec![
                (Kind::Requirement, "CLK-AREQ5".to_string()),
                (Kind::File, "registry.rs:42".to_string()),
                (Kind::Url, "https://example.com".to_string()),
            ]
        );
    }
}
