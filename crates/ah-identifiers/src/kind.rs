// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Identifier kinds and references to registry entries.

/// The kinds of identifier the registry knows (CLK-AREQ1, CLK-AREQ2).
///
/// The kind selects a mark's style and its default open command
/// (`specs/Clickable-Identifiers.md` § "Marking style", § "Opening").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A workspace file.
    File,
    /// A milestone id of a `*.milestones.org` / `*.plan.org` file
    /// (`ah-lib/specs/Milestones-Files.md` § "Milestone ID Format").
    Milestone,
    /// An issue file of an `issues/` folder, named by its file stem
    /// (`ah-lib/specs/Issue-Files.md`).
    Issue,
    /// An authoritative requirement id, `<NS>-AREQ<n>`.
    Requirement,
    /// A git commit, cited in full or abbreviated.
    Commit,
    /// A session: its id (full or short), name or handle.
    Session,
    /// An `http` or `https` URL. Recognized by shape; it has no registry entry.
    Url,
}

impl Kind {
    /// Every kind, in the precedence order used when one token resolves in
    /// more than one kind (`specs/Clickable-Identifiers.md` § "Kind
    /// precedence").
    pub const ALL: [Kind; 7] = [
        Kind::Url,
        Kind::Session,
        Kind::File,
        Kind::Requirement,
        Kind::Milestone,
        Kind::Issue,
        Kind::Commit,
    ];

    /// The kind's name as configuration keys spell it (`open.<kind>.command`).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Milestone => "milestone",
            Kind::Issue => "issue",
            Kind::Requirement => "requirement",
            Kind::Commit => "commit",
            Kind::Session => "session",
            Kind::Url => "url",
        }
    }
}

/// A reference to one registry entry: its kind and its slot in that kind's
/// table. A removal frees the slot and a later addition reuses it, so a
/// reference is valid only until the registry next changes: what is kept
/// longer (a mark already sent, a retraction) names its target by
/// [`crate::Registry::target_key`] instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryRef {
    /// The entry's kind.
    pub kind: Kind,
    /// The entry's slot in the kind's table.
    pub slot: u32,
}
