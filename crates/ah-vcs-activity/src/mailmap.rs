// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `.mailmap`, as Git applies it to an author email
//! (<https://git-scm.com/docs/gitmailmap>; `specs/VCS-Activity-Metrics.md`
//! § "Author identity", "`.mailmap`").
//!
//! The consumer reads the `.mailmap` blob of the repository's default-branch
//! tip (a mirror has no work tree) and maps each commit's author email to
//! the canonical one before its features are resolved. Only emails matter
//! here: an entry that changes a name alone changes nothing counted.
//!
//! The four entry forms:
//!
//! ```text
//! Proper Name <commit@email>                             (name only)
//! <proper@email> <commit@email>                          (email)
//! Proper Name <proper@email> <commit@email>              (email)
//! Proper Name <proper@email> Commit Name <commit@email>  (email, if the name matches)
//! ```
//!
//! Emails match without regard to case and names exactly; a `#` starts a
//! comment. An entry naming the commit's author name wins over one naming
//! only the email, as in Git.

use std::collections::HashMap;

/// A parsed `.mailmap`: commit email (lowercased) → its entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mailmap {
    /// For each commit email: the canonical email of an entry with no commit
    /// name, and the canonical emails of entries naming a commit name.
    entries: HashMap<String, Entry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Entry {
    any_name: Option<String>,
    by_name: HashMap<String, String>,
}

/// The `<…>` groups and the text between them of one line.
fn parts(line: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut emails = Vec::new();
    let mut names = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        names.push(rest[..open].trim().to_string());
        let after = &rest[open + 1..];
        let close = after.find('>')?;
        emails.push(after[..close].trim().to_string());
        rest = &after[close + 1..];
    }
    Some((names, emails))
}

impl Mailmap {
    /// Parse a `.mailmap` file's text. Lines that are not an entry are
    /// skipped, as Git skips them.
    pub fn parse(text: &str) -> Self {
        let mut map = Self::default();
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or_default();
            let Some((names, emails)) = parts(line) else {
                continue;
            };
            let (proper, commit, commit_name) = match emails.as_slice() {
                [proper, commit] => {
                    let commit_name = names.get(1).filter(|name| !name.is_empty()).cloned();
                    (proper.clone(), commit.clone(), commit_name)
                }
                // A name-only entry (`Name <email>`) changes no email.
                _ => continue,
            };
            if proper.is_empty() || commit.is_empty() {
                continue;
            }
            let entry = map.entries.entry(commit.to_lowercase()).or_default();
            match commit_name {
                Some(name) => {
                    entry.by_name.insert(name, proper);
                }
                None => entry.any_name = Some(proper),
            }
        }
        map
    }

    /// The canonical email of a commit by `name` <`email`>: the email itself
    /// when no entry maps it.
    pub fn email(&self, name: &str, email: &str) -> String {
        let Some(entry) = self.entries.get(&email.to_lowercase()) else {
            return email.to_string();
        };
        entry
            .by_name
            .get(name)
            .or(entry.any_name.as_ref())
            .cloned()
            .unwrap_or_else(|| email.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_form_maps_as_git_does() {
        let map = Mailmap::parse(
            "# team\n\
             Alice <alice@old.example>\n\
             <alice@example.com> <Alice@Laptop.local>\n\
             Alice A <alice@example.com> <a@personal.example> # personal\n\
             Bob <bob@example.com> Bobby <shared@example.com>\n\
             broken <line\n",
        );
        assert_eq!(map.email("Alice", "alice@old.example"), "alice@old.example");
        assert_eq!(map.email("x", "alice@laptop.local"), "alice@example.com");
        assert_eq!(map.email("x", "a@personal.example"), "alice@example.com");
        assert_eq!(map.email("Bobby", "shared@example.com"), "bob@example.com");
        assert_eq!(
            map.email("Carol", "shared@example.com"),
            "shared@example.com"
        );
        assert_eq!(map.email("x", "nobody@example.com"), "nobody@example.com");
    }
}
