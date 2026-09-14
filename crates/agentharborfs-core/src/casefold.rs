// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Name comparison under [`CaseSensitivity`].
//!
//! `specs/Public/AgentHarborFS/AgentHarborFS-Core.md` defines
//! `FsConfig::case_sensitivity` with two modes, and
//! `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6 lists
//! *"case-preserving but case-insensitive lookup"* among the Windows path
//! forms the shim and the AgentHarborFS server must canonicalize consistently.
//! This module is the single place that decides whether two directory
//! entry names denote the same entry, so every operation
//! (lookup / create / unlink / rename / readdir merge / whiteout) agrees.
//!
//! ## Case-preserving, not case-folding
//!
//! `InsensitivePreserving` never rewrites a stored name.  The name a file
//! was *created* with is the name `readdir` reports, forever; only the
//! *comparison* used to find it is relaxed.  That is why the helpers here
//! return the **stored** key rather than the caller's spelling —
//! mutating operations must address the map by the key it actually
//! holds, or they would insert a second entry alongside the first.
//!
//! ## Folding rule
//!
//! Comparison uses Unicode simple lowercase folding (`char::to_lowercase`),
//! with an ASCII fast path.  This matches the practical behaviour of the
//! filesystems AgentHarborFS impersonates in this mode (NTFS's upcase table and
//! APFS's normalization-insensitive comparison) closely enough for
//! `lower.txt` ≡ `LOWER.TXT` and `config` ≡ `CoNfIg`, without pulling in a
//! full Unicode case-folding table.  It deliberately does **not** apply
//! Unicode normalization (NFC/NFD): that is a separate axis, and folding
//! it in here would make two byte-distinct names collide for reasons
//! unrelated to case.
//!
//! ## Scope: the upper layer
//!
//! These helpers govern names in AgentHarborFS's own node graph — the overlay's
//! *upper* layer.  Lookups that fall through to the overlay's *lower*
//! layer are served by the host filesystem, which applies its own case
//! policy.  On Windows — the only platform that currently selects
//! `InsensitivePreserving` for a real mount (see
//! `agentharborfs-winfsp-host`'s `build_config_from_cli`) — the host is itself
//! case-insensitive/preserving, so the two layers agree.  A hypothetical
//! `InsensitivePreserving` mount overlaying a case-sensitive Linux lower
//! layer would find upper entries case-insensitively and lower entries
//! case-sensitively; that combination is not configured anywhere and is
//! not supported.

use crate::config::CaseSensitivity;
use std::collections::HashMap;
use std::hash::BuildHasher;

/// Do `a` and `b` name the same directory entry under `cs`?
pub(crate) fn names_equal(a: &str, b: &str, cs: CaseSensitivity) -> bool {
    match cs {
        CaseSensitivity::Sensitive => a == b,
        CaseSensitivity::InsensitivePreserving => names_equal_ignore_case(a, b),
    }
}

/// Case-insensitive name comparison (see the module docs for the folding
/// rule).  Exposed separately from [`names_equal`] so call sites that are
/// unconditionally case-insensitive by construction do not have to invent
/// a `CaseSensitivity` value.
pub(crate) fn names_equal_ignore_case(a: &str, b: &str) -> bool {
    // Exact match is the overwhelmingly common case: applications
    // normally re-use the spelling they created a file with.
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        // `eq_ignore_ascii_case` short-circuits on length, so a length
        // mismatch costs one comparison.
        return a.eq_ignore_ascii_case(b);
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

/// The case-folded grouping key for `name`.
///
/// Two names collide in a directory iff their fold keys are equal.  Used
/// where entries must be *deduplicated* rather than looked up one at a
/// time — the overlay `readdir` merge, and the branch whiteout set.
pub(crate) fn fold_key(name: &str, cs: CaseSensitivity) -> String {
    match cs {
        CaseSensitivity::Sensitive => name.to_string(),
        CaseSensitivity::InsensitivePreserving => {
            if name.is_ascii() {
                name.to_ascii_lowercase()
            } else {
                name.chars().flat_map(char::to_lowercase).collect()
            }
        }
    }
}

/// Find the key **as stored** in `children` that denotes `name` under `cs`.
///
/// Returns `None` when no entry matches.  Callers that need to mutate the
/// map (insert-over, remove, rename) must address it by this returned key
/// rather than by the caller's spelling; using the caller's spelling is
/// exactly how `config` and `CoNfIg` end up coexisting in one directory.
///
/// Cost: one hash lookup on an exact hit (the common case, including
/// *every* lookup in `Sensitive` mode).  A miss in `InsensitivePreserving`
/// mode falls back to a linear scan of the directory, which is the price
/// of not maintaining a second, always-in-sync folded index inside
/// `NodeKind::Directory` (that index would have to survive branch
/// clone-on-write, snapshot hashing and archive round-trips).  Directory
/// entry counts are small enough in practice that the scan is far below
/// the per-operation FUSE/WinFsp round-trip cost.
pub(crate) fn find_key<'a, V, S: BuildHasher>(
    children: &'a HashMap<String, V, S>,
    name: &str,
    cs: CaseSensitivity,
) -> Option<&'a str> {
    if let Some((k, _)) = children.get_key_value(name) {
        return Some(k.as_str());
    }
    match cs {
        CaseSensitivity::Sensitive => None,
        CaseSensitivity::InsensitivePreserving => {
            children.keys().find(|k| names_equal_ignore_case(k, name)).map(String::as_str)
        }
    }
}

/// Owned form of [`find_key`], for call sites that must drop the borrow on
/// `children` before mutating it.
pub(crate) fn find_key_owned<V, S: BuildHasher>(
    children: &HashMap<String, V, S>,
    name: &str,
    cs: CaseSensitivity,
) -> Option<String> {
    find_key(children, name, cs).map(str::to_string)
}

/// Look up a child value under `cs`.
pub(crate) fn get<'a, V, S: BuildHasher>(
    children: &'a HashMap<String, V, S>,
    name: &str,
    cs: CaseSensitivity,
) -> Option<&'a V> {
    if let Some(v) = children.get(name) {
        return Some(v);
    }
    match cs {
        CaseSensitivity::Sensitive => None,
        CaseSensitivity::InsensitivePreserving => {
            children.iter().find(|(k, _)| names_equal_ignore_case(k, name)).map(|(_, v)| v)
        }
    }
}

/// Does a child denoting `name` exist under `cs`?
pub(crate) fn contains_key<V, S: BuildHasher>(
    children: &HashMap<String, V, S>,
    name: &str,
    cs: CaseSensitivity,
) -> bool {
    find_key(children, name, cs).is_some()
}

/// Remove the child denoting `name` under `cs`, returning the removed
/// value.  Removes the entry **whatever case it is stored under**, so an
/// `unlink("LOWER.TXT")` of a file created as `lower.txt` actually unlinks
/// it instead of silently succeeding against nothing.
pub(crate) fn remove<V, S: BuildHasher>(
    children: &mut HashMap<String, V, S>,
    name: &str,
    cs: CaseSensitivity,
) -> Option<V> {
    let key = find_key_owned(children, name, cs)?;
    children.remove(&key)
}

/// Insert `name` → `value`, displacing any entry that denotes the same
/// name under `cs` **including its stored spelling**.
///
/// A plain `HashMap::insert` would leave the old differently-cased key in
/// place next to the new one — the `config` + `CoNfIg` duplicate.  The
/// displaced value (if any) is returned, matching `HashMap::insert`'s
/// contract, so callers can keep their link-count bookkeeping.
pub(crate) fn insert<V, S: BuildHasher>(
    children: &mut HashMap<String, V, S>,
    name: String,
    value: V,
    cs: CaseSensitivity,
) -> Option<V> {
    let displaced = match find_key_owned(children, &name, cs) {
        // Same stored spelling: `HashMap::insert` already replaces in place.
        Some(ref existing) if *existing == name => None,
        Some(existing) => children.remove(&existing),
        None => None,
    };
    let same_key_displaced = children.insert(name, value);
    displaced.or(same_key_displaced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use CaseSensitivity::{InsensitivePreserving, Sensitive};

    fn dir(names: &[&str]) -> HashMap<String, u32> {
        names.iter().enumerate().map(|(i, n)| ((*n).to_string(), i as u32)).collect()
    }

    #[test]
    fn sensitive_mode_distinguishes_case() {
        let d = dir(&["config"]);
        assert!(contains_key(&d, "config", Sensitive));
        assert!(!contains_key(&d, "CoNfIg", Sensitive));
        assert_eq!(find_key(&d, "CoNfIg", Sensitive), None);
    }

    #[test]
    fn insensitive_mode_finds_any_case_and_preserves_the_stored_spelling() {
        let d = dir(&["lower.txt"]);
        assert!(contains_key(&d, "LOWER.TXT", InsensitivePreserving));
        assert_eq!(
            find_key(&d, "LOWER.TXT", InsensitivePreserving),
            Some("lower.txt")
        );
        assert_eq!(
            find_key(&d, "Lower.Txt", InsensitivePreserving),
            Some("lower.txt")
        );
        assert_eq!(get(&d, "LOWER.TXT", InsensitivePreserving), Some(&0));
    }

    #[test]
    fn insensitive_insert_replaces_the_differently_cased_entry() {
        let mut d = dir(&["config"]);
        let displaced = insert(&mut d, "CoNfIg".to_string(), 99, InsensitivePreserving);
        assert_eq!(displaced, Some(0));
        assert_eq!(
            d.len(),
            1,
            "directory must not hold two spellings of one name: {d:?}"
        );
        assert_eq!(d.keys().next().map(String::as_str), Some("CoNfIg"));
    }

    #[test]
    fn sensitive_insert_keeps_both_spellings() {
        let mut d = dir(&["config"]);
        assert_eq!(insert(&mut d, "CoNfIg".to_string(), 99, Sensitive), None);
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn insensitive_remove_matches_any_case() {
        let mut d = dir(&["lower.txt"]);
        assert_eq!(remove(&mut d, "LOWER.TXT", InsensitivePreserving), Some(0));
        assert!(d.is_empty());

        let mut d = dir(&["lower.txt"]);
        assert_eq!(remove(&mut d, "LOWER.TXT", Sensitive), None);
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn same_spelling_insert_replaces_in_place_in_both_modes() {
        for cs in [Sensitive, InsensitivePreserving] {
            let mut d = dir(&["a"]);
            assert_eq!(insert(&mut d, "a".to_string(), 7, cs), Some(0));
            assert_eq!(d.len(), 1);
            assert_eq!(d.get("a"), Some(&7));
        }
    }

    #[test]
    fn fold_key_groups_case_variants_only_when_insensitive() {
        assert_eq!(
            fold_key("CoNfIg", InsensitivePreserving),
            fold_key("config", Sensitive)
        );
        assert_ne!(fold_key("CoNfIg", Sensitive), fold_key("config", Sensitive));
    }

    #[test]
    fn non_ascii_names_fold_by_unicode_lowercase() {
        let d = dir(&["Ärger.txt"]);
        assert_eq!(
            find_key(&d, "ärger.txt", InsensitivePreserving),
            Some("Ärger.txt")
        );
        assert_eq!(find_key(&d, "ärger.txt", Sensitive), None);
        assert!(names_equal("STRASSE", "strasse", InsensitivePreserving));
        // Distinct names must stay distinct — folding is not normalization.
        assert!(!names_equal("a", "b", InsensitivePreserving));
    }
}
