// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles: the name a session is quoted by
//! (`specs/Session-Handles.md`).
//!
//! A session's **name** is a slug (SH-AREQ2). The name is unique among the
//! live sessions of its **scope** (SH-AREQ5). Together with that scope it is
//! the session's **handle**, written `<qualifier>:<name>` in full
//! (`nixos-ci-bare-002:webui-term-links@agent-upgrades`) and `@<name>` short.
//! This module holds what every holder of a handle must agree on: the name
//! grammar, the display forms, the generator for unnamed sessions
//! (SH-AREQ3), and how a session reference typed or quoted by a person is
//! read (SH-AREQ7). Storage and resolution live with the stores and the hub.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The longest name, in characters (SH-AREQ2).
pub const MAX_SESSION_NAME_CHARS: usize = 64;

/// A session name that satisfies SH-AREQ2. It is 1 to 64 characters. It
/// starts with `[a-z0-9]`, continues with `[a-z0-9._-]`, and holds at most
/// one `@`, which is neither its first nor its last character.
///
/// The grammar keeps `:` for the qualifier and `/` and `~` for paths, so a
/// name quoted in terminal output is never confused with either
/// (`specs/WebUI-Terminal-Links.md` TLINK-AREQ1). The one inner `@` keeps a
/// fleet window name such as `<base>@<manager>` whole (decisions D3, D4).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionName(String);

/// Why a text is not a session name. The message names the rule that was
/// broken. It never repeats the text itself, so a server can log it without
/// disclosing what a client sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNameError {
    /// The text is empty.
    Empty,
    /// The text is longer than [`MAX_SESSION_NAME_CHARS`].
    TooLong,
    /// The first character is not `[a-z0-9]`.
    InvalidStart,
    /// A character outside `[a-z0-9._@-]`, at this character position.
    InvalidCharacter {
        /// Zero-based character position.
        position: usize,
    },
    /// An `@` is the last character.
    TrailingAt,
    /// More than one `@`.
    SecondAt,
}

impl fmt::Display for SessionNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a session name cannot be empty"),
            Self::TooLong => write!(
                f,
                "a session name is at most {MAX_SESSION_NAME_CHARS} characters"
            ),
            Self::InvalidStart => {
                f.write_str("a session name starts with a lowercase letter or a digit")
            }
            Self::InvalidCharacter { position } => write!(
                f,
                "character {} of the session name is not one of a-z, 0-9, '.', '_', '-' or '@'",
                position + 1
            ),
            Self::TrailingAt => f.write_str("a session name cannot end with '@'"),
            Self::SecondAt => f.write_str("a session name holds at most one '@'"),
        }
    }
}

impl std::error::Error for SessionNameError {}

impl SessionName {
    /// Accept `text` as a name exactly as given, or say which rule it breaks.
    /// Nothing is trimmed, lowercased or replaced: a launcher that derives a
    /// name from other text normalizes it itself (SH-AREQ2).
    pub fn parse(text: &str) -> Result<Self, SessionNameError> {
        let mut chars = text.chars();
        let first = chars.next().ok_or(SessionNameError::Empty)?;
        if text.chars().count() > MAX_SESSION_NAME_CHARS {
            return Err(SessionNameError::TooLong);
        }
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(SessionNameError::InvalidStart);
        }
        let mut seen_at = false;
        for (index, ch) in chars.enumerate() {
            let position = index + 1;
            match ch {
                'a'..='z' | '0'..='9' | '.' | '_' | '-' => {}
                '@' if seen_at => return Err(SessionNameError::SecondAt),
                '@' => seen_at = true,
                _ => return Err(SessionNameError::InvalidCharacter { position }),
            }
        }
        if text.ends_with('@') {
            return Err(SessionNameError::TrailingAt);
        }
        Ok(Self(text.to_string()))
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for SessionName {
    type Error = SessionNameError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<SessionName> for String {
    fn from(value: SessionName) -> Self {
        value.0
    }
}

impl std::str::FromStr for SessionName {
    type Err = SessionNameError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

/// The kind of scope a name is unique in (SH-AREQ4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandleScopeKind {
    /// The machine the session runs on; the qualifier is its device name.
    Host,
    /// A workspace; the qualifier is its slug.
    Workspace,
    /// A project; the qualifier is its slug.
    Project,
    /// An organization; the qualifier is its slug.
    Org,
}

impl HandleScopeKind {
    /// The configuration and storage spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Workspace => "workspace",
            Self::Project => "project",
            Self::Org => "org",
        }
    }

    /// Read a configuration or storage spelling.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "host" => Some(Self::Host),
            "workspace" => Some(Self::Workspace),
            "project" => Some(Self::Project),
            "org" => Some(Self::Org),
            _ => None,
        }
    }
}

impl fmt::Display for HandleScopeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `text` can qualify a handle: non-empty, free of whitespace,
/// control characters, `:`, `/`, `~` and `@`, and not the reserved
/// [`RESPONSIBILITY_PREFIX`] (in any case). A device name or a scope slug
/// passes; the characters refused would make `<qualifier>:<name>` ambiguous
/// or read as a path, and the reserved word would read as a responsibility
/// (SH-AREQ9).
pub fn is_valid_qualifier(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_qualifier_char) && !is_reserved_qualifier(text)
}

/// The prefix of a responsibility reference, `responsibility:<label>`
/// (`specs/Session-Handles.md` SH-AREQ9). It is reserved: it is never a
/// qualifier, so a reference that starts with it is never read as a full
/// handle (SH-AREQ7 step 2 comes before step 3).
pub const RESPONSIBILITY_PREFIX: &str = "responsibility";

/// The `host` qualifier a device whose folded name is the reserved
/// [`RESPONSIBILITY_PREFIX`] gets instead (SH-AREQ9).
pub const RESERVED_HOST_QUALIFIER: &str = "host-responsibility";

/// Whether `text` is the reserved [`RESPONSIBILITY_PREFIX`], compared as
/// qualifiers compare (case-insensitively, RFC 4343).
pub fn is_reserved_qualifier(text: &str) -> bool {
    text.eq_ignore_ascii_case(RESPONSIBILITY_PREFIX)
}

/// Why a workspace, project or organization slug cannot qualify a handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedScopeSlug;

impl fmt::Display for ReservedScopeSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{RESPONSIBILITY_PREFIX}` is reserved: it starts a responsibility reference \
             (`{RESPONSIBILITY_PREFIX}:<label>`), so it cannot name a workspace, project or \
             organization"
        )
    }
}

impl std::error::Error for ReservedScopeSlug {}

/// Refuse a workspace, project or organization slug that is the reserved
/// [`RESPONSIBILITY_PREFIX`] (SH-AREQ9), so a scope created later can never
/// make `responsibility:<label>` read as a full handle. Surrounding
/// whitespace is ignored, as slug creation trims it.
pub fn check_scope_slug(slug: &str) -> Result<(), ReservedScopeSlug> {
    if is_reserved_qualifier(slug.trim()) {
        Err(ReservedScopeSlug)
    } else {
        Ok(())
    }
}

/// A responsibility label (SH-AREQ9): a slug of SH-AREQ2's grammar without
/// `@`, such as `main-manager`. It is bound to a handle on the hub, and
/// `responsibility:<label>` names the session that holds that handle now.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResponsibilityLabel(String);

/// Why a text is not a responsibility label. Like [`SessionNameError`], the
/// message names the rule and never repeats the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponsibilityLabelError {
    /// The text breaks the name grammar.
    Name(SessionNameError),
    /// The text holds an `@`.
    HoldsAt,
}

impl fmt::Display for ResponsibilityLabelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(error) => {
                write!(
                    f,
                    "a responsibility label is a session name without '@': {error}"
                )
            }
            Self::HoldsAt => f.write_str("a responsibility label cannot hold '@'"),
        }
    }
}

impl std::error::Error for ResponsibilityLabelError {}

impl ResponsibilityLabel {
    /// Accept `text` as a label exactly as given, or say which rule it
    /// breaks.
    pub fn parse(text: &str) -> Result<Self, ResponsibilityLabelError> {
        SessionName::parse(text).map_err(ResponsibilityLabelError::Name)?;
        if text.contains('@') {
            return Err(ResponsibilityLabelError::HoldsAt);
        }
        Ok(Self(text.to_string()))
    }

    /// The label as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The reference that names its holder, `responsibility:<label>`.
    pub fn reference(&self) -> String {
        format!("{RESPONSIBILITY_PREFIX}:{}", self.0)
    }
}

impl fmt::Display for ResponsibilityLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for ResponsibilityLabel {
    type Error = ResponsibilityLabelError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ResponsibilityLabel> for String {
    fn from(value: ResponsibilityLabel) -> Self {
        value.0
    }
}

fn is_qualifier_char(ch: char) -> bool {
    !(ch.is_whitespace() || ch.is_control() || matches!(ch, ':' | '/' | '~' | '@'))
}

/// The qualifier of a `host` scope named `device_name`: the name with every
/// character [`is_valid_qualifier`] refuses (whitespace, `:`, `/`, `~`, `@`,
/// control characters) replaced by `-`, or `unknown-device` when nothing is
/// left, folded to lowercase. A device whose folded name is the reserved
/// [`RESPONSIBILITY_PREFIX`] gets [`RESERVED_HOST_QUALIFIER`] (SH-AREQ9). A device name the operator set by hand
/// (`AH_DEVICE_NAME="Work Mac"`) still yields a qualifier that
/// `<qualifier>:<name>` parses back. Host names compare case-insensitively
/// ([RFC 4343](https://www.rfc-editor.org/rfc/rfc4343)), so a typed
/// `zaharys-macbook.local:x` names the same scope as the machine's own
/// `Zaharys-MacBook.local`; resolvers fold a typed qualifier the same way.
pub fn qualifier_from_device_name(device_name: &str) -> String {
    let mapped: String = device_name
        .trim()
        .chars()
        .flat_map(char::to_lowercase)
        .map(|ch| if is_qualifier_char(ch) { ch } else { '-' })
        .collect();
    let trimmed = mapped.trim_matches('-');
    if trimmed.is_empty() {
        "unknown-device".to_string()
    } else if is_reserved_qualifier(trimmed) {
        RESERVED_HOST_QUALIFIER.to_string()
    } else {
        trimmed.to_string()
    }
}

/// The environment variable that names this machine, the same one
/// `ah_device_id::DEVICE_NAME_ENV` reads.
pub const DEVICE_NAME_ENV: &str = "AH_DEVICE_NAME";

/// This machine's `host` qualifier: [`DEVICE_NAME_ENV`] when set, else the
/// host name, through [`qualifier_from_device_name`].
///
/// This is the rule `ah_device_id::reported_device_name` applies, so a
/// session's handle names its machine as the daemon's registration does
/// (`specs/Auto-Daemonization.md` AD-AREQ6). It is repeated here, not called,
/// because the stores that claim handles are also built into the platform
/// workspace, which does not resolve `ah-device-id`.
pub fn this_host_qualifier() -> String {
    let named = std::env::var(DEVICE_NAME_ENV)
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    qualifier_from_device_name(&named.or_else(host_name).unwrap_or_default())
}

/// The operating system's host name, trimmed; `None` when it is unknown or
/// empty. Shared by every reader of the bare machine name (the session
/// handle's `host` qualifier, the TUI's `{local_host}` placeholder).
#[cfg(unix)]
pub fn host_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length, and gethostname(2)
    // writes at most that many bytes. POSIX leaves termination unspecified on
    // truncation, so the length is taken up to the first NUL or the end.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    std::str::from_utf8(&buffer[..end])
        .ok()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// The operating system's host name (Windows sets `COMPUTERNAME` for every
/// process). See the Unix variant.
#[cfg(not(unix))]
pub fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// A session's handle: its name in its scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionHandle {
    /// The kind of scope.
    pub scope: HandleScopeKind,
    /// Which instance of that scope: a device name for `host`.
    pub qualifier: String,
    /// The name.
    pub name: SessionName,
}

impl SessionHandle {
    /// The full form, `<qualifier>:<name>`, shown wherever sessions of more
    /// than one scope can appear (SH-AREQ6).
    pub fn full(&self) -> String {
        format!("{}:{}", self.qualifier, self.name)
    }

    /// The short form, `@<name>`.
    pub fn short(&self) -> String {
        format!("@{}", self.name)
    }
}

/// How a session reference typed or quoted by a person is read (SH-AREQ7).
/// Exact ids are tried before any of these by the resolver; this only says
/// which handle, if any, the text spells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRef {
    /// `<qualifier>:<name>`.
    Full {
        /// The scope qualifier.
        qualifier: String,
        /// The name.
        name: SessionName,
    },
    /// `@<name>`, or a bare name that holds an `@`
    /// (`webui-term@agent-upgrades`): matched in every scope the caller
    /// can see.
    Short {
        /// The name.
        name: SessionName,
    },
    /// `responsibility:<label>` (SH-AREQ9): the session holding the handle
    /// the label is bound to. Read before a full handle, whose qualifier is
    /// never the reserved prefix.
    Responsibility {
        /// The label.
        label: ResponsibilityLabel,
    },
    /// Not a handle: an id, an id prefix, or something unknown. A reference
    /// that starts with the reserved prefix but whose label is not a valid
    /// label is this too, never a full handle.
    NotAHandle,
}

impl SessionRef {
    /// Read `text`. Surrounding whitespace is not trimmed: a reference is
    /// an argument or a matched token, never free text.
    pub fn parse(text: &str) -> Self {
        // SH-AREQ7 step 2: the reserved prefix, in any case (qualifiers
        // compare case-insensitively, so `Responsibility:x` is not a full
        // handle either).
        if let Some((prefix, label)) = text.split_once(':') {
            if is_reserved_qualifier(prefix) {
                return match ResponsibilityLabel::parse(label) {
                    Ok(label) => Self::Responsibility { label },
                    Err(_) => Self::NotAHandle,
                };
            }
        }
        if let Some(rest) = text.strip_prefix('@') {
            return match SessionName::parse(rest) {
                Ok(name) => Self::Short { name },
                Err(_) => Self::NotAHandle,
            };
        }
        // A name never holds ':', so the qualifier ends at the last one.
        if let Some((qualifier, name)) = text.rsplit_once(':') {
            return match SessionName::parse(name) {
                Ok(name) if is_valid_qualifier(qualifier) => Self::Full {
                    qualifier: qualifier.to_string(),
                    name,
                },
                _ => Self::NotAHandle,
            };
        }
        // A bare name links only in the fleet's shape, holding an '@'
        // (TLINK-AREQ2): an ordinary word stays an id or prefix.
        if text.contains('@') {
            if let Ok(name) = SessionName::parse(text) {
                return Self::Short { name };
            }
        }
        Self::NotAHandle
    }
}

/// Split a child session id `<parent>.<suffix>` (an `ah review` reviewer)
/// into its parent id and suffix. A child has no handle of its own and is
/// named by its parent's handle followed by `.<suffix>` (SH-AREQ1).
pub fn split_child_session_id(id: &str) -> Option<(&str, &str)> {
    id.split_once('.')
        .filter(|(parent, suffix)| !parent.is_empty() && !suffix.is_empty())
}

/// Adjectives of generated names: short, common, and harmless in any
/// combination with [`NOUNS`].
const ADJECTIVES: &[&str] = &[
    "amber", "bold", "brave", "brisk", "calm", "clever", "cosmic", "crisp", "dapper", "eager",
    "fancy", "fleet", "fond", "frank", "gentle", "glad", "golden", "grand", "happy", "hardy",
    "jolly", "keen", "kind", "lively", "lucky", "mellow", "merry", "mighty", "modest", "neat",
    "nimble", "noble", "plucky", "polite", "proud", "quick", "quiet", "rapid", "ready", "regal",
    "rosy", "rustic", "sage", "sharp", "shiny", "silent", "sleek", "snappy", "solid", "spry",
    "steady", "sturdy", "sunny", "swift", "tidy", "tranquil", "trusty", "upbeat", "vivid", "warm",
    "wise", "witty", "zesty", "zippy",
];

/// Nouns of generated names.
const NOUNS: &[&str] = &[
    "acorn", "badger", "beacon", "birch", "bison", "breeze", "brook", "canyon", "cedar", "comet",
    "coral", "crane", "delta", "dune", "eagle", "ember", "falcon", "fern", "finch", "fjord", "fox",
    "glacier", "grove", "harbor", "hawk", "heron", "island", "lagoon", "lark", "lynx", "maple",
    "meadow", "mesa", "moose", "nebula", "oak", "orca", "otter", "owl", "panda", "pebble", "pine",
    "plover", "prairie", "quartz", "raven", "reef", "ridge", "river", "robin", "sparrow", "spruce",
    "summit", "swan", "thistle", "tiger", "tundra", "valley", "walrus", "willow", "wren", "yak",
    "zebra", "zephyr",
];

/// The generated name that `entropy` selects: `<adjective>-<noun>-<nn>`,
/// with `nn` from 10 to 99 (SH-AREQ3). The caller supplies the randomness
/// and retries with fresh entropy until the name is free in its scope.
pub fn generated_name(entropy: u64) -> SessionName {
    // Three independent digits of `entropy` in mixed radix.
    let adjectives = ADJECTIVES.len() as u64;
    let nouns = NOUNS.len() as u64;
    let adjective = ADJECTIVES[(entropy % adjectives) as usize];
    let rest = entropy / adjectives;
    let noun = NOUNS[(rest % nouns) as usize];
    let number = 10 + (rest / nouns) % 90;
    SessionName(format!("{adjective}-{noun}-{number}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_areq2_name_grammar_accepts_and_refuses() {
        for name in [
            "webui-term-links@agent-upgrades",
            "review-2",
            "a",
            "0",
            "v1.2_x",
            "brisk-otter-42",
            &"a".repeat(MAX_SESSION_NAME_CHARS),
        ] {
            assert_eq!(
                SessionName::parse(name).map(|n| n.as_str().to_string()),
                Ok(name.to_string()),
                "{name:?} is a name"
            );
        }
        let refused: &[(&str, SessionNameError)] = &[
            ("", SessionNameError::Empty),
            (
                &"a".repeat(MAX_SESSION_NAME_CHARS + 1),
                SessionNameError::TooLong,
            ),
            ("Foo", SessionNameError::InvalidStart),
            ("@x", SessionNameError::InvalidStart),
            ("-x", SessionNameError::InvalidStart),
            (".x", SessionNameError::InvalidStart),
            ("a b", SessionNameError::InvalidCharacter { position: 1 }),
            ("aB", SessionNameError::InvalidCharacter { position: 1 }),
            ("a:b", SessionNameError::InvalidCharacter { position: 1 }),
            ("a/b", SessionNameError::InvalidCharacter { position: 1 }),
            ("a~b", SessionNameError::InvalidCharacter { position: 1 }),
            ("é", SessionNameError::InvalidStart),
            ("aé", SessionNameError::InvalidCharacter { position: 1 }),
            ("a\nb", SessionNameError::InvalidCharacter { position: 1 }),
            ("x@", SessionNameError::TrailingAt),
            ("a@b@c", SessionNameError::SecondAt),
            (" a", SessionNameError::InvalidStart),
            ("a ", SessionNameError::InvalidCharacter { position: 1 }),
        ];
        for (text, expected) in refused {
            assert_eq!(
                SessionName::parse(text).as_ref(),
                Err(expected),
                "{text:?} is refused"
            );
            // The message names the rule and never echoes the text.
            let message = expected.to_string();
            assert!(!message.is_empty());
            if text.len() > 2 {
                assert!(!message.contains(text), "{message:?} repeats {text:?}");
            }
        }
        // Too long counts characters, and serde refuses what parse refuses.
        assert!(serde_json::from_str::<SessionName>("\"Foo\"").is_err());
        assert_eq!(
            serde_json::to_string(&SessionName::parse("a@b").unwrap()).unwrap(),
            "\"a@b\""
        );
    }

    #[test]
    fn sh_areq3_generated_names_match_the_grammar() {
        let mut seen = std::collections::HashSet::new();
        for i in 0..5_000u64 {
            // Spread the inputs as a caller's random bits would be.
            let entropy = i.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let name = generated_name(entropy);
            let parts: Vec<&str> = name.as_str().split('-').collect();
            assert_eq!(parts.len(), 3, "{name}");
            assert!(ADJECTIVES.contains(&parts[0]), "{name}");
            assert!(NOUNS.contains(&parts[1]), "{name}");
            let n: u32 = parts[2].parse().unwrap();
            assert!((10..=99).contains(&n), "{name}");
            assert_eq!(SessionName::parse(name.as_str()).as_ref(), Ok(&name));
            seen.insert(name);
        }
        // Distinct entropy reaches a wide part of the space.
        assert!(seen.len() > 4_000, "only {} distinct names", seen.len());
        // The same entropy always selects the same name.
        assert_eq!(generated_name(7), generated_name(7));
        // Every word is itself a valid name fragment.
        for word in ADJECTIVES.iter().chain(NOUNS) {
            assert!(SessionName::parse(word).is_ok(), "{word}");
        }
    }

    #[test]
    fn sh_areq7_reference_parse_distinguishes_full_short_and_bare() {
        let name = |text: &str| SessionName::parse(text).unwrap();
        assert_eq!(
            SessionRef::parse("nixos-ci-bare-002:webui-term-links@agent-upgrades"),
            SessionRef::Full {
                qualifier: "nixos-ci-bare-002".to_string(),
                name: name("webui-term-links@agent-upgrades"),
            }
        );
        assert_eq!(
            SessionRef::parse("@review-2"),
            SessionRef::Short {
                name: name("review-2")
            }
        );
        assert_eq!(
            SessionRef::parse("webui-term@agent-upgrades"),
            SessionRef::Short {
                name: name("webui-term@agent-upgrades")
            }
        );
        // A child is named by its parent's handle and a suffix: the whole
        // text after the qualifier is still read as a name, and the
        // resolver splits it when no session holds it.
        assert_eq!(
            SessionRef::parse("host-1:review-2.corner-cases"),
            SessionRef::Full {
                qualifier: "host-1".to_string(),
                name: name("review-2.corner-cases"),
            }
        );
        for not_a_handle in [
            "review",
            "0f3a9c2e",
            "0f3a9c2e-1b2c-4d5e-8f90-123456789abc",
            "0f3a9c2e-1b2c-4d5e-8f90-123456789abc.corner-cases",
            "@",
            "@Foo",
            ":name",
            "host:",
            "host:Foo",
            "a b:name",
            "a/b:name",
            "~/x:name",
            "",
            "@@x",
        ] {
            assert_eq!(
                SessionRef::parse(not_a_handle),
                SessionRef::NotAHandle,
                "{not_a_handle:?}"
            );
        }
    }

    #[test]
    fn sh_areq1_child_ids_split_into_parent_and_suffix() {
        assert_eq!(
            split_child_session_id("0f3a.corner-cases"),
            Some(("0f3a", "corner-cases"))
        );
        assert_eq!(split_child_session_id("0f3a"), None);
        assert_eq!(split_child_session_id(".x"), None);
        assert_eq!(split_child_session_id("x."), None);
    }

    #[test]
    fn sh_areq6_full_and_short_display() {
        let handle = SessionHandle {
            scope: HandleScopeKind::Host,
            qualifier: "nixos-ci-bare-002".to_string(),
            name: SessionName::parse("webui-term-links@agent-upgrades").unwrap(),
        };
        assert_eq!(
            handle.full(),
            "nixos-ci-bare-002:webui-term-links@agent-upgrades"
        );
        assert_eq!(handle.short(), "@webui-term-links@agent-upgrades");
        for kind in [
            HandleScopeKind::Host,
            HandleScopeKind::Workspace,
            HandleScopeKind::Project,
            HandleScopeKind::Org,
        ] {
            assert_eq!(HandleScopeKind::parse(kind.as_str()), Some(kind));
        }
        assert!(is_valid_qualifier("nixos-ci-bare-002"));
        assert!(is_valid_qualifier("Zaharys-MacBook.local"));
        // Host names compare case-insensitively (RFC 4343), so the qualifier
        // is folded to lowercase and a typed handle matches it.
        assert_eq!(
            qualifier_from_device_name("Zaharys-MacBook.local"),
            "zaharys-macbook.local"
        );
        assert_eq!(qualifier_from_device_name(" Work Mac "), "work-mac");
        assert_eq!(qualifier_from_device_name(" @:/ "), "unknown-device");
        for bad in ["", "a b", "a:b", "a/b", "~", "a@b", "a\tb"] {
            assert!(!is_valid_qualifier(bad), "{bad:?}");
        }
    }
}
