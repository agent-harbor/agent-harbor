// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for Org-mode status files.
//!
//! This module uses `orgize` for Org document structure. Regexes are kept only
//! for scoped field formats inside already-identified Org subtrees, such as
//! verification list item fields and Key Source Files entries. Document
//! keywords (`#+PROPERTY:`) come from the oq engine's keyword data, the same
//! document view the declarative milestone schema is evaluated over.

use anyhow::Result;
use orgize::Org;
use orgize::ast::{Headline, Keyword, List, ListItem, Section as OrgSection};
use regex::Regex;
use rowan::ast::AstNode;
use std::collections::HashMap;
use std::path::Path;

/// A parsed status file.
#[derive(Debug)]
pub struct StatusFile {
    /// Document title from `#+TITLE:`
    pub title: Option<String>,

    /// Line number of the title
    pub title_line: Option<usize>,

    /// Any `#+PROPERTY:` lines found (these are errors - should use :PROPERTIES: blocks)
    pub inline_properties: Vec<InlineProperty>,

    /// Top-level sections (`*`)
    pub sections: Vec<Section>,

    /// Raw content lines for additional analysis
    pub lines: Vec<String>,

    /// The unmodified source, which the declarative milestone-file schema is
    /// evaluated over (`ah-lib/specs/milestones-file.schema.toml`).
    pub source: String,
}

/// An inline property (#+PROPERTY: syntax) - these are errors in our format.
#[derive(Debug)]
pub struct InlineProperty {
    pub name: String,
    #[allow(dead_code)]
    pub value: String,
    pub line: usize,
}

/// A section in the document.
#[derive(Debug)]
pub struct Section {
    /// Section level (1 = `*`, 2 = `**`, etc.)
    pub level: usize,

    /// Section title (text after the stars)
    pub title: String,

    /// Line number where section starts
    pub line: usize,

    /// Properties from :PROPERTIES: drawer
    pub properties: HashMap<String, PropertyValue>,

    /// The drawer's property keys, lowercased, in the order the drawer lists
    /// them.
    ///
    /// `properties` is a map, so it cannot answer "are the required properties
    /// in the specified order?" — a question
    /// `ah-lib/specs/Issue-Files.md` § "Required properties" asks and
    /// `ah-lib/specs/Milestones-Files.md` does not. Kept beside the map rather
    /// than replacing it so every existing rule reads unchanged.
    pub property_order: Vec<String>,

    /// Lines inside the `:PROPERTIES:` drawer that are not `:key: value` pairs.
    ///
    /// A property drawer is one line per property, so a value that wraps onto a
    /// second line is not a long value — it is an unparseable drawer. The
    /// continuation line lands here, which is what lets a rule report it as a
    /// drawer violation instead of silently dropping it.
    pub drawer_stray_lines: Vec<ContentLine>,

    /// Subsections
    pub subsections: Vec<Section>,

    /// Content lines (between header and first subsection or property drawer)
    pub content: Vec<ContentLine>,

    /// Verification entries (if this is a Verification section)
    pub verification_entries: Vec<VerificationEntry>,

    /// File paths (if this is a Key Source Files section)
    pub file_paths: Vec<FilePath>,
}

/// A property value with its line number.
#[derive(Debug, Clone)]
pub struct PropertyValue {
    pub value: String,
    pub line: usize,
}

/// A line of content with its line number.
#[derive(Debug)]
pub struct ContentLine {
    pub text: String,
    pub line: usize,
}

/// A verification entry parsed from a Verification section.
#[derive(Debug)]
pub struct VerificationEntry {
    pub test_name: Option<String>,
    pub file: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub vacuity_guard: Option<String>,
    pub negative_control: Option<String>,
    pub falsifying_mutation: Option<String>,
    pub allowed_mocks: Option<String>,
    pub start_line: usize,
}

/// A file path entry from Key Source Files section.
#[derive(Debug)]
pub struct FilePath {
    pub path: String,
    #[allow(dead_code)]
    pub description: Option<String>,
    pub line: usize,
}

impl StatusFile {
    /// Parse a status file from its content.
    pub fn parse(content: &str, _path: &Path) -> Result<Self> {
        let lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let line_index = LineIndex::new(content);
        let org = Org::parse(content);
        let document = org.document();

        let title = document.title();
        let title_line = document
            .keywords()
            .find(|keyword| keyword_key(keyword).eq_ignore_ascii_case("TITLE"))
            .map(|keyword| line_index.line_for(keyword.start()));

        let inline_properties = preamble_inline_properties(content, &lines)?;

        let sections = document
            .headlines()
            .map(|headline| parse_headline(&headline, &line_index))
            .collect();

        Ok(StatusFile {
            title,
            title_line,
            inline_properties,
            sections,
            lines,
            source: content.to_string(),
        })
    }

    /// Find a top-level section by title prefix.
    pub fn find_section(&self, title_prefix: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.title.starts_with(title_prefix))
    }
}

struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(content: &str) -> Self {
        let mut starts = vec![0];
        for (offset, byte) in content.bytes().enumerate() {
            if byte == b'\n' && offset + 1 < content.len() {
                starts.push(offset + 1);
            }
        }
        Self { starts }
    }

    fn line_for(&self, offset: rowan::TextSize) -> usize {
        let offset = u32::from(offset) as usize;
        match self.starts.binary_search(&offset) {
            Ok(index) => index + 1,
            Err(index) => index.max(1),
        }
    }
}

fn parse_headline(headline: &Headline, line_index: &LineIndex) -> Section {
    let title = headline.title_raw().trim().to_string();
    let content = section_content(headline.section(), line_index);
    let verification_entries = if title == "Verification" {
        parse_verification_entries(headline, line_index)
    } else {
        Vec::new()
    };
    let file_paths = if title == "Key Source Files" {
        parse_file_paths(headline.section(), line_index)
    } else {
        Vec::new()
    };

    let drawer = parse_drawer_lines(headline, line_index);

    Section {
        level: headline.level(),
        title,
        line: line_index.line_for(headline.start()),
        properties: parse_properties(headline, line_index),
        property_order: drawer.order,
        drawer_stray_lines: drawer.stray,
        subsections: headline.headlines().map(|child| parse_headline(&child, line_index)).collect(),
        content,
        verification_entries,
        file_paths,
    }
}

fn parse_properties(headline: &Headline, line_index: &LineIndex) -> HashMap<String, PropertyValue> {
    let mut properties = HashMap::new();

    if let Some(drawer) = headline.properties() {
        for (key, value) in drawer.iter() {
            properties.insert(
                key.to_string().to_lowercase(),
                PropertyValue {
                    value: value.to_string().trim().to_string(),
                    line: line_index.line_for(key.start()),
                },
            );
        }
    }

    for property in raw_headline_properties(headline) {
        properties.entry(property.key.to_lowercase()).or_insert(PropertyValue {
            value: property.value,
            line: line_index.line_for(headline.start()) + property.relative_line,
        });
    }

    properties
}

/// The `:PROPERTIES:` drawer of one headline, read as raw lines.
struct DrawerLines {
    /// Lowercased property keys in drawer order.
    order: Vec<String>,
    /// Drawer lines that are not `:key: value` pairs.
    stray: Vec<ContentLine>,
}

/// Read one headline's property drawer as raw lines.
///
/// Separate from [`parse_properties`] because that function answers "what is
/// the value of this property" through a `HashMap`, which discards both the
/// order and anything that was not a pair. Both are rules in
/// `ah-lib/specs/Issue-Files.md`.
fn parse_drawer_lines(headline: &Headline, line_index: &LineIndex) -> DrawerLines {
    let mut drawer = DrawerLines {
        order: Vec::new(),
        stray: Vec::new(),
    };
    let headline_line = line_index.line_for(headline.start());

    let mut in_drawer = false;
    for (offset, line) in headline.raw().lines().enumerate().skip(1) {
        let trimmed = line.trim();
        if !in_drawer {
            if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
                in_drawer = true;
            } else if trimmed.starts_with('*') {
                break;
            }
            continue;
        }
        if trimmed.eq_ignore_ascii_case(":END:") {
            break;
        }
        match parse_property_line(trimmed) {
            Some((key, _)) => drawer.order.push(key.to_lowercase()),
            None => drawer.stray.push(ContentLine {
                text: trimmed.to_string(),
                line: headline_line + offset,
            }),
        }
    }

    drawer
}

struct RawHeadlineProperty {
    key: String,
    value: String,
    relative_line: usize,
}

fn raw_headline_properties(headline: &Headline) -> Vec<RawHeadlineProperty> {
    let raw = headline.raw();
    let mut lines = raw.lines().enumerate();
    let _heading = lines.next();

    while let Some((_line_index, line)) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            let mut properties = Vec::new();
            for (line_index, property_line) in lines {
                let trimmed = property_line.trim();
                if trimmed.eq_ignore_ascii_case(":END:") {
                    break;
                }
                if let Some((key, value)) = parse_property_line(trimmed) {
                    properties.push(RawHeadlineProperty {
                        key,
                        value,
                        relative_line: line_index,
                    });
                }
            }
            return properties;
        }
        break;
    }

    Vec::new()
}

fn parse_property_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix(':')?;
    let (key, value) = rest.split_once(':')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), value.trim().to_string()))
}

fn section_content(section: Option<OrgSection>, line_index: &LineIndex) -> Vec<ContentLine> {
    let Some(section) = section else {
        return Vec::new();
    };

    let start_line = line_index.line_for(section.start());
    section
        .raw()
        .lines()
        .enumerate()
        .map(|(offset, text)| ContentLine {
            text: text.to_string(),
            line: start_line + offset,
        })
        .collect()
}

fn keyword_key(keyword: &Keyword) -> String {
    keyword.key().to_string()
}

fn split_property_keyword_value(raw: &str) -> (String, String) {
    let raw = raw.trim();
    let Some(split_at) = raw.find(char::is_whitespace) else {
        return (raw.to_string(), String::new());
    };

    let (name, value) = raw.split_at(split_at);
    (name.to_string(), value.trim().to_string())
}

/// The `#+PROPERTY:` keywords of the document preamble that are not part of a
/// literal example, from oq's keyword data.
///
/// The preamble is everything before the first heading: the scope `ah lint`
/// has always checked for `#+PROPERTY:` (the zeroth section's keywords), kept
/// so diagnostics stay identical to the pre-oq linter. (`ah-lib/specs/
/// Milestones-Files.md` § "Property Syntax Validation" rule 4 says "anywhere in
/// the file"; widening the scope is a separate, recorded change.) oq
/// already omits keyword-like lines inside real Org literal blocks; the
/// Markdown-fence exemption is Agent Harbor policy, applied here over the raw
/// lines (see [`literal_example_lines`]) and never pushed into oq.
fn preamble_inline_properties(content: &str, lines: &[String]) -> Result<Vec<InlineProperty>> {
    let document = oq_core::parse(content)?.value;
    let first_heading = document["children"][0]["line"].as_u64();
    let in_example = literal_example_lines(lines);
    let mut properties = Vec::new();
    for keyword in document["keywords"].as_array().into_iter().flatten() {
        if keyword["key"].as_str() != Some("property") {
            continue;
        }
        let Some(line) = keyword["line"].as_u64() else {
            continue;
        };
        if first_heading.is_some_and(|heading| line >= heading) {
            continue;
        }
        let line = usize::try_from(line)?;
        if in_example.get(line - 1).copied().unwrap_or(false) {
            continue;
        }
        let (name, value) =
            split_property_keyword_value(keyword["value"].as_str().unwrap_or_default());
        properties.push(InlineProperty { name, value, line });
    }
    Ok(properties)
}

/// For each raw line, whether it lies inside a literal example: an Org block
/// (`#+begin_<kind>` up to `#+end_<kind>`) or a fenced Markdown example (a line
/// opening with ```` ``` ````, optionally followed by an info string, up to a
/// line that is exactly ```` ``` ````). Existing AH files embed such Markdown
/// examples in Org prose, so keyword-like lines inside them are examples, not
/// document metadata. An opening delimiter line is not inside its example;
/// the closing one is.
///
/// Closing a fence returns to ordinary text. The previous scan re-opened the
/// block on every fence line, so a closing fence suppressed every later
/// `#+PROPERTY:` violation in the file.
fn literal_example_lines(lines: &[String]) -> Vec<bool> {
    #[derive(Clone, Copy, PartialEq)]
    enum Block {
        Text,
        Org,
        Fence,
    }
    let mut block = Block::Text;
    lines
        .iter()
        .map(|line| {
            let inside = block != Block::Text;
            let trimmed = line.trim().to_lowercase();
            block = match block {
                Block::Text if trimmed.starts_with("#+begin_") => Block::Org,
                Block::Text if trimmed.starts_with("```") => Block::Fence,
                Block::Org if trimmed.starts_with("#+end_") => Block::Text,
                Block::Fence if trimmed == "```" => Block::Text,
                unchanged => unchanged,
            };
            inside
        })
        .collect()
}

/// Parse verification entries from Org list items inside a Verification section.
///
/// Format expected:
/// ```org
/// - test_name: some_test
///   file: path/to/file.rs
///   description: What this tests
///   status: passing
/// ```
fn parse_verification_entries(
    headline: &Headline,
    line_index: &LineIndex,
) -> Vec<VerificationEntry> {
    let parsed: Vec<_> = headline
        .syntax()
        .descendants()
        .filter_map(List::cast)
        .flat_map(|list| list.items())
        .filter_map(|item| parse_verification_item(&item, line_index))
        .collect();
    if !parsed.is_empty() {
        return parsed;
    }

    raw_list_entries(headline, line_index)
        .into_iter()
        .filter_map(|(start_line, text)| parse_verification_text(&text, start_line))
        .collect()
}

fn parse_verification_item(item: &ListItem, line_index: &LineIndex) -> Option<VerificationEntry> {
    parse_verification_text(&list_item_text(item), line_index.line_for(item.start()))
}

fn parse_verification_text(text: &str, start_line: usize) -> Option<VerificationEntry> {
    let mut entry = VerificationEntry {
        test_name: None,
        file: None,
        description: None,
        status: None,
        vacuity_guard: None,
        negative_control: None,
        falsifying_mutation: None,
        allowed_mocks: None,
        start_line,
    };

    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "test_name" => entry.test_name = Some(value.trim().to_string()),
            "file" => entry.file = Some(value.trim().to_string()),
            "description" => entry.description = Some(value.trim().to_string()),
            "status" => entry.status = Some(value.trim().to_string()),
            "vacuity_guard" | "anti_vacuity" => {
                entry.vacuity_guard = Some(value.trim().to_string())
            }
            "negative_control" | "control_arm" => {
                entry.negative_control = Some(value.trim().to_string())
            }
            "falsifying_mutation" | "mutation" | "falsifier" => {
                entry.falsifying_mutation = Some(value.trim().to_string())
            }
            "allowed_mocks" => entry.allowed_mocks = Some(value.trim().to_string()),
            _ => {}
        }
    }

    (entry.test_name.is_some()
        || entry.file.is_some()
        || entry.description.is_some()
        || entry.status.is_some()
        || entry.vacuity_guard.is_some()
        || entry.negative_control.is_some()
        || entry.falsifying_mutation.is_some()
        || entry.allowed_mocks.is_some())
    .then_some(entry)
}

fn raw_list_entries(headline: &Headline, line_index: &LineIndex) -> Vec<(usize, String)> {
    let mut entries = Vec::new();
    let mut current = Vec::new();
    let mut current_line = 0;
    let mut in_properties = false;
    let headline_line = line_index.line_for(headline.start());

    for (offset, line) in headline.raw().lines().enumerate().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            in_properties = true;
            continue;
        }
        if in_properties {
            if trimmed.eq_ignore_ascii_case(":END:") {
                in_properties = false;
            }
            continue;
        }
        if trimmed.starts_with('*') {
            break;
        }

        if let Some(entry) = strip_list_marker_prefix(trimmed) {
            if !current.is_empty() {
                entries.push((current_line, current.join("\n").trim().to_string()));
                current.clear();
            }
            current_line = headline_line + offset;
            current.push(entry.trim().to_string());
        } else if !current.is_empty() {
            current.push(trimmed.to_string());
        }
    }

    if !current.is_empty() {
        entries.push((current_line, current.join("\n").trim().to_string()));
    }

    entries.into_iter().filter(|(_, entry)| !entry.is_empty()).collect()
}

fn strip_list_marker_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return Some(rest);
    }

    let index = trimmed.find(['.', ')'])?;
    let (candidate, rest) = trimmed.split_at(index + 1);
    if candidate[..candidate.len() - 1].chars().all(|c| c.is_ascii_digit()) && rest.starts_with(' ')
    {
        Some(&rest[1..])
    } else {
        None
    }
}

/// Org emphasis delimiters a Key Source Files entry may wrap its path in.
///
/// `=verbatim=` is the house style across the milestone files; `~code~` and
/// `` `code` `` occur too. A delimiter is stripped only when it brackets the
/// whole token, so a path that merely *contains* one is left alone.
const PATH_EMPHASIS_DELIMITERS: [char; 3] = ['=', '~', '`'];

/// Remove a matched pair of Org emphasis delimiters from around `token`.
fn strip_path_emphasis(token: &str) -> &str {
    for delimiter in PATH_EMPHASIS_DELIMITERS {
        let width = delimiter.len_utf8();
        if token.len() > 2 * width && token.starts_with(delimiter) && token.ends_with(delimiter) {
            return &token[width..token.len() - width];
        }
    }
    token
}

/// Parse file paths from Key Source Files Org list items.
///
/// An entry is `<path>` optionally followed by a dash-separated description.
/// Two details of that shape are load-bearing and were both wrong before:
///
///  * **The path is Org-quoted.** `- =crates/ah-cli/src/main.rs= — the CLI`
///    names `crates/ah-cli/src/main.rs`, not `=crates/ah-cli/src/main.rs=`.
///    Leaving the delimiters on meant *every* verbatim-quoted entry resolved
///    to a path that cannot exist.
///  * **The description separator is a dash surrounded by whitespace** — an
///    em dash in the house style. Splitting on a bare `-` matched the first
///    hyphen *inside* the path instead: `=crates/ah-cli/src/…=` was read as
///    the path `=crates/ah` with `cli/src/…` as its description.
///
/// Together these made [`check_file_paths`](super::rules) incapable of doing
/// its job in either direction: it reported a truncated non-path for every
/// hyphenated entry, and a genuinely missing file was indistinguishable from
/// that noise, because both are merely "does not exist". Auditing
/// `milestones/Computer-Use/Computer-Use.milestones.org` this way produced 123
/// errors and zero true positives while two cited files really were absent.
///
/// Line number suffixes (`:123`, `:123-456`, `:123-...`) are stripped for
/// validation, after the emphasis delimiters so that `=path.rs:12=` works.
fn parse_file_paths(section: Option<OrgSection>, line_index: &LineIndex) -> Vec<FilePath> {
    // A dash flanked by whitespace: em dash, en dash, or ASCII hyphen. The
    // flanking whitespace is what keeps this off hyphens inside a path.
    let description_re = Regex::new(r"\s+[—–-]\s+").unwrap();
    let line_suffix_re = Regex::new(r":\d+(-\d+|-\.\.\.)?$").unwrap();

    section
        .into_iter()
        .flat_map(|section| section.syntax().children().filter_map(List::cast))
        .flat_map(|list| list.items())
        .filter_map(|item| {
            let text = list_item_text(&item);
            let first_line = text.lines().next()?.trim();

            let (path_part, description) = match description_re.find(first_line) {
                Some(separator) => {
                    let description = first_line[separator.end()..].trim();
                    (
                        &first_line[..separator.start()],
                        (!description.is_empty()).then(|| description.to_string()),
                    )
                }
                None => (first_line, None),
            };

            let token = path_part.split_whitespace().next()?;
            let clean_path = line_suffix_re.replace(strip_path_emphasis(token), "").to_string();
            if clean_path.is_empty() {
                return None;
            }

            Some(FilePath {
                path: clean_path,
                description,
                line: line_index.line_for(item.start()),
            })
        })
        .collect()
}

fn list_item_text(item: &ListItem) -> String {
    let raw = item.raw();
    let mut lines = raw.lines();
    let Some(first) = lines.next() else {
        return String::new();
    };

    let mut text = Vec::new();
    text.push(strip_list_marker(first).to_string());
    text.extend(lines.map(|line| line.trim().to_string()));
    text.join("\n").trim().to_string()
}

fn strip_list_marker(line: &str) -> &str {
    let trimmed = line.trim_start();
    let after_bullet = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("* "))
    {
        rest
    } else if let Some(index) = trimmed.find(['.', ')']) {
        let (candidate, rest) = trimmed.split_at(index + 1);
        if candidate[..candidate.len() - 1].chars().all(|c| c.is_ascii_digit())
            && rest.starts_with(' ')
        {
            &rest[1..]
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    after_bullet
        .strip_prefix("[X] ")
        .or_else(|| after_bullet.strip_prefix("[x] "))
        .or_else(|| after_bullet.strip_prefix("[ ] "))
        .or_else(|| after_bullet.strip_prefix("[-] "))
        .unwrap_or(after_bullet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Verifies that parser extracts #+TITLE and its line number.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_title() {
        let content = "#+TITLE: Test Status\n\n* Introduction\n";
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.title, Some("Test Status".to_string()));
        assert_eq!(file.title_line, Some(1));
    }

    /// Verifies that parser detects #+PROPERTY inline properties.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_inline_properties() {
        let content = "#+TITLE: Test\n#+PROPERTY: next_steps Do something\n";
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.inline_properties.len(), 1);
        assert_eq!(file.inline_properties[0].name, "next_steps");
    }

    /// Verifies that parser ignores #+PROPERTY inside code blocks.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inline_property_in_code_block_ignored() {
        let content = r#"#+TITLE: Test

```org
#+PROPERTY: next_steps This is in a code block
```
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.inline_properties.len(), 0);
    }

    /// Rejection twin of `test_inline_property_in_code_block_ignored`: the
    /// same fenced example, then a real `#+PROPERTY:` after the closing fence.
    /// The closing fence ends the example, so the later keyword is reported.
    /// (The previous scan treated the closing fence as a new opening one and
    /// suppressed it.)
    #[test]
    #[serial_test::parallel(env)]
    fn test_inline_property_after_closed_fence_is_reported() {
        let content = r#"#+TITLE: Test

```org
#+PROPERTY: next_steps This is in a code block
```
#+PROPERTY: current_milestone M1
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let found: Vec<_> =
            file.inline_properties.iter().map(|p| (p.name.as_str(), p.line)).collect();
        assert_eq!(found, [("current_milestone", 6)]);
    }

    /// The exemption also covers Org literal blocks, and a second fence opened
    /// after a closed one exempts its content again; a keyword after a heading
    /// is outside the preamble scope.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inline_property_exemptions_follow_each_example() {
        let content = r#"#+TITLE: Test
#+begin_example
#+PROPERTY: in_org_example x
#+end_example
```
#+PROPERTY: in_first_fence x
```
#+PROPERTY: between_examples x
```text
#+PROPERTY: in_second_fence x
```
#+PROPERTY: after_examples x
* Document
#+PROPERTY: after_heading x
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let found: Vec<_> =
            file.inline_properties.iter().map(|p| (p.name.as_str(), p.line)).collect();
        assert_eq!(found, [("between_examples", 8), ("after_examples", 12)]);
    }

    /// Verifies that parser extracts section properties from :PROPERTIES: drawer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_section_with_properties() {
        let content = r#"#+TITLE: Test

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :END:
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let section = file.find_section("Document").unwrap();
        assert!(section.properties.contains_key("next_steps"));
        assert_eq!(
            section.properties.get("next_steps").unwrap().value,
            "Do something"
        );
    }

    /// Verifies that parser extracts verification entries from Verification section.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_verification_entries() {
        let content = r#"#+TITLE: Test

* Milestones

** M0: Test Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Verification
    - test_name: test_something
      file: crates/foo/src/lib.rs
      description: Tests something
      status: passing

    - test_name: test_other
      description: Tests other thing
      status: pending
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let milestones = file.find_section("Milestones").unwrap();
        let m0 = &milestones.subsections[0];
        let verification = m0.subsections.iter().find(|s| s.title == "Verification").unwrap();

        assert_eq!(verification.verification_entries.len(), 2);
        assert_eq!(
            verification.verification_entries[0].test_name,
            Some("test_something".to_string())
        );
        assert_eq!(
            verification.verification_entries[0].file,
            Some("crates/foo/src/lib.rs".to_string())
        );
        assert_eq!(
            verification.verification_entries[0].status,
            Some("passing".to_string())
        );

        assert_eq!(verification.verification_entries[1].file, None);
        assert_eq!(
            verification.verification_entries[1].status,
            Some("pending".to_string())
        );
    }

    /// Verifies that parser extracts high-assurance verification properties and their aliases.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_verification_entries_extended_properties() {
        let content = r#"#+TITLE: Test

* Milestones

** M0: Test Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Verification
    - test_name: test_with_canonical_fields
      file: crates/foo/src/lib.rs
      description: Tests with canonical fields
      status: passing
      vacuity_guard: Asserts non-empty output
      negative_control: Empty input produces error
      falsifying_mutation: Removing write loop breaks assertion
      allowed_mocks: Simulated clock to avoid sleep

    - test_name: test_with_aliases
      file: crates/foo/src/lib.rs
      description: Tests with aliases
      status: passing
      anti_vacuity: Asserts list count > 0
      control_arm: Baseline unaffected
      mutation: Inverting condition fails test
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let milestones = file.find_section("Milestones").unwrap();
        let m0 = &milestones.subsections[0];
        let verification = m0.subsections.iter().find(|s| s.title == "Verification").unwrap();

        assert_eq!(verification.verification_entries.len(), 2);

        let e0 = &verification.verification_entries[0];
        assert_eq!(
            e0.vacuity_guard,
            Some("Asserts non-empty output".to_string())
        );
        assert_eq!(
            e0.negative_control,
            Some("Empty input produces error".to_string())
        );
        assert_eq!(
            e0.falsifying_mutation,
            Some("Removing write loop breaks assertion".to_string())
        );
        assert_eq!(
            e0.allowed_mocks,
            Some("Simulated clock to avoid sleep".to_string())
        );

        let e1 = &verification.verification_entries[1];
        assert_eq!(e1.vacuity_guard, Some("Asserts list count > 0".to_string()));
        assert_eq!(e1.negative_control, Some("Baseline unaffected".to_string()));
        assert_eq!(
            e1.falsifying_mutation,
            Some("Inverting condition fails test".to_string())
        );
        assert_eq!(e1.allowed_mocks, None);
    }

    /// Verifies that falsifier alias is also parsed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_verification_entries_falsifier_alias() {
        let content = r#"#+TITLE: Test

* Milestones

** M0: Test Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Verification
    - test_name: test_falsifier
      description: Tests falsifier alias
      status: pending
      falsifier: Deleting handler makes route 404
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let milestones = file.find_section("Milestones").unwrap();
        let m0 = &milestones.subsections[0];
        let verification = m0.subsections.iter().find(|s| s.title == "Verification").unwrap();

        let e = &verification.verification_entries[0];
        assert_eq!(
            e.falsifying_mutation,
            Some("Deleting handler makes route 404".to_string())
        );
    }

    /// Parse a one-milestone document whose Key Source Files section is
    /// `entries`, and return the extracted `(path, description)` pairs.
    fn key_source_files(entries: &str) -> Vec<(String, Option<String>)> {
        let content = format!(
            "#+TITLE: Test\n\n* Milestones\n\n** M0: Test Milestone\n   \
             :PROPERTIES:\n   :status: completed\n   :END:\n\n\
             *** Key Source Files\n{entries}"
        );
        let file = StatusFile::parse(&content, &PathBuf::from("test.milestones.org")).unwrap();
        let milestones = file.find_section("Milestones").unwrap();
        let section = milestones.subsections[0]
            .subsections
            .iter()
            .find(|s| s.title == "Key Source Files")
            .unwrap();
        section
            .file_paths
            .iter()
            .map(|entry| (entry.path.clone(), entry.description.clone()))
            .collect()
    }

    /// A hyphen *inside* the path is not the description separator.
    ///
    /// The regression: splitting on a bare `-` read
    /// `=crates/ah-cli/src/use_cmd/desktop/capture.rs=` as the path
    /// `=crates/ah` with `cli/src/…` as its description, so every hyphenated
    /// entry — which is nearly all of them, given the `ah-*` crate naming —
    /// became a false positive under `--check-paths`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_key_source_path_keeps_hyphens_inside_the_path() {
        let parsed = key_source_files(
            "    - =crates/ah-cli/src/use_cmd/desktop/capture.rs= — screenshot and recording\n",
        );
        assert_eq!(
            parsed,
            vec![(
                "crates/ah-cli/src/use_cmd/desktop/capture.rs".to_string(),
                Some("screenshot and recording".to_string())
            )]
        );
    }

    /// Org emphasis delimiters are not part of the path.
    ///
    /// `=verbatim=` is the house style; `~code~` and `` `code` `` occur too.
    /// Leaving them on made every quoted entry name a path that cannot exist.
    #[test]
    #[serial_test::parallel(env)]
    fn test_key_source_path_strips_org_emphasis() {
        for entry in [
            "    - =crates/ah-domain-types/src/lib.rs= — module registration\n",
            "    - ~crates/ah-domain-types/src/lib.rs~ — module registration\n",
            "    - `crates/ah-domain-types/src/lib.rs` — module registration\n",
        ] {
            assert_eq!(
                key_source_files(entry),
                vec![(
                    "crates/ah-domain-types/src/lib.rs".to_string(),
                    Some("module registration".to_string())
                )],
                "emphasis not stripped for entry {entry:?}"
            );
        }
    }

    /// An entry may carry no description at all, and an ASCII ` - ` separator
    /// works as well as the house em dash. A line-number suffix is stripped
    /// for validation, and must be stripped *after* the delimiters so that
    /// `=path.rs:12=` resolves.
    #[test]
    #[serial_test::parallel(env)]
    fn test_key_source_path_separator_and_suffix_variants() {
        assert_eq!(
            key_source_files("    - =crates/ah-cli/src/use_cmd/desktop/ocr.rs=\n"),
            vec![("crates/ah-cli/src/use_cmd/desktop/ocr.rs".to_string(), None)]
        );
        assert_eq!(
            key_source_files("    - crates/ah-cli/src/main.rs - the CLI entry point\n"),
            vec![(
                "crates/ah-cli/src/main.rs".to_string(),
                Some("the CLI entry point".to_string())
            )]
        );
        assert_eq!(
            key_source_files("    - =crates/ah-cli/src/main.rs:12-34= — a range\n"),
            vec![(
                "crates/ah-cli/src/main.rs".to_string(),
                Some("a range".to_string())
            )]
        );
    }

    /// The extractor must not silently drop entries: a rule that reports "no
    /// dangling paths" over an empty parse is the failure mode that let two
    /// deleted files stay cited for eight months.
    #[test]
    #[serial_test::parallel(env)]
    fn test_key_source_paths_are_all_extracted() {
        let parsed = key_source_files(
            "    - =crates/ah-cli/src/use_cmd/desktop/capture.rs= — screenshot and recording\n\
             \x20   - =crates/ah-cli/src/use_cmd/desktop/ocr.rs= — OCR\n\
             \x20   - crates/ah-domain-types/src/desktop_requests.rs — shared request model\n",
        );
        assert_eq!(
            parsed.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec![
                "crates/ah-cli/src/use_cmd/desktop/capture.rs",
                "crates/ah-cli/src/use_cmd/desktop/ocr.rs",
                "crates/ah-domain-types/src/desktop_requests.rs",
            ]
        );
    }
}
