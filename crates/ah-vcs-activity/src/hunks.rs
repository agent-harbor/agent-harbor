// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lines added, removed and edited, from a zero-context patch
//! (`specs/VCS-Activity-Metrics.md` § "Lines").
//!
//! The patch is what `git log -p --unified=0 --inter-hunk-context=0` prints
//! (Git's patch format, <https://git-scm.com/docs/diff-generate-patch>,
//! which follows GNU diff's unified format,
//! <https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html>).
//! With zero context every hunk is one contiguous changed region, so each
//! hunk header `@@ -a,s +c,t @@` (an omitted count is 1) gives:
//!
//! * `edited = min(s, t)`, the lines replaced in place;
//! * `added = t − edited` and `removed = s − edited`, the remainder.
//!
//! So `added + edited` and `removed + edited` equal what `git diff
//! --numstat` reports for the file with the same diff algorithm.
//!
//! A file with no hunk (a binary file, a pure rename, a mode change, a
//! submodule ignored with `--ignore-submodules=all`) counts no lines. A
//! file's path is its new path (`+++ b/<path>`), or its old one when it was
//! deleted.

/// The lines one file of a commit changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileLines {
    /// The file's path in the commit (its new path; the old one for a
    /// deletion).
    pub path: String,
    /// Lines added beyond those replaced.
    pub added: u64,
    /// Lines removed beyond those replaced.
    pub removed: u64,
    /// Lines replaced in place.
    pub edited: u64,
}

/// The `(s, t)` counts of a hunk header `@@ -a[,s] +c[,t] @@…`; an omitted
/// count is 1. `None` when `line` is not a hunk header.
pub fn hunk_counts(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |range: &str| -> Option<u64> {
        match range.split_once(',') {
            Some((start, count)) => {
                start.parse::<u64>().ok()?;
                count.parse().ok()
            }
            None => {
                range.parse::<u64>().ok()?;
                Some(1)
            }
        }
    };
    Some((count(old)?, count(new)?))
}

/// The lines of one hunk of `s` old and `t` new lines:
/// `(added, removed, edited)`.
pub fn hunk_lines(s: u64, t: u64) -> (u64, u64, u64) {
    let edited = s.min(t);
    (t - edited, s - edited, edited)
}

/// A path as Git prints it in a `---`/`+++` line: `a/<path>`, `b/<path>`,
/// or C-quoted (`"b/caf\303\251.rs"`) when it holds a byte Git quotes
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-corequotePath>).
/// `None` for `/dev/null`.
fn patch_path(raw: &str) -> Option<String> {
    // Git appends a TAB to a name that contains a space, so a patch tool can
    // tell where the name ends.
    let raw = raw.strip_suffix('\t').unwrap_or(raw);
    if raw == "/dev/null" {
        return None;
    }
    let unquoted = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        unquote_c(&raw[1..raw.len() - 1])
    } else {
        raw.to_string()
    };
    let path = unquoted
        .strip_prefix("a/")
        .or_else(|| unquoted.strip_prefix("b/"))
        .unwrap_or(&unquoted);
    Some(path.to_string())
}

/// Undo Git's C-style quoting of a path (`\\`, `\"`, `\t`, `\n`, `\a`,
/// `\b`, `\f`, `\r`, `\v` and three-digit octal bytes); bytes that are not
/// UTF-8 are replaced.
fn unquote_c(quoted: &str) -> String {
    let bytes = quoted.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != b'\\' || index + 1 >= bytes.len() {
            out.push(byte);
            index += 1;
            continue;
        }
        let next = bytes[index + 1];
        let simple = match next {
            b'\\' => Some(b'\\'),
            b'"' => Some(b'"'),
            b't' => Some(b'\t'),
            b'n' => Some(b'\n'),
            b'a' => Some(0x07),
            b'b' => Some(0x08),
            b'f' => Some(0x0c),
            b'r' => Some(b'\r'),
            b'v' => Some(0x0b),
            _ => None,
        };
        if let Some(simple) = simple {
            out.push(simple);
            index += 2;
            continue;
        }
        let octal = bytes.get(index + 1..index + 4).and_then(|digits| {
            digits.iter().all(|digit| (b'0'..=b'7').contains(digit)).then(|| {
                digits.iter().fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'))
            })
        });
        match octal.and_then(|value| u8::try_from(value).ok()) {
            Some(value) => {
                out.push(value);
                index += 4;
            }
            None => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Every file of one commit's zero-context patch with its line counts, in
/// patch order. Files with no hunk are absent.
///
/// The parser follows each hunk's counts: after a header announcing `s` old
/// and `t` new lines it consumes exactly that many `-` and `+` lines (and
/// the `\ No newline at end of file` markers), so a changed line whose text
/// starts with `++ ` or `-- ` is never taken for a file header.
pub fn parse_patch(patch: &str) -> Vec<FileLines> {
    let mut files: Vec<FileLines> = Vec::new();
    let mut current: Option<FileLines> = None;
    let mut old_path: Option<String> = None;
    let mut remaining: u64 = 0;
    let flush = |current: &mut Option<FileLines>, files: &mut Vec<FileLines>| {
        if let Some(file) = current.take() {
            if file.added + file.removed + file.edited > 0 {
                files.push(file);
            }
        }
    };
    for line in patch.lines() {
        if remaining > 0 {
            if line.starts_with('\\') {
                continue;
            }
            if line.starts_with('-') || line.starts_with('+') {
                remaining -= 1;
                continue;
            }
            // A line that is not part of the hunk: the patch is not what the
            // header announced. Stop consuming and read it as a header.
            remaining = 0;
        }
        if line.starts_with("diff --git ") {
            flush(&mut current, &mut files);
            old_path = None;
            continue;
        }
        if let Some(raw) = line.strip_prefix("--- ") {
            old_path = patch_path(raw);
            continue;
        }
        if let Some(raw) = line.strip_prefix("+++ ") {
            flush(&mut current, &mut files);
            let path = patch_path(raw).or_else(|| old_path.clone()).unwrap_or_default();
            current = Some(FileLines {
                path,
                ..FileLines::default()
            });
            continue;
        }
        if let Some((s, t)) = hunk_counts(line) {
            if let Some(file) = current.as_mut() {
                let (added, removed, edited) = hunk_lines(s, t);
                file.added += added;
                file.removed += removed;
                file.edited += edited;
            }
            remaining = s + t;
        }
    }
    flush(&mut current, &mut files);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunk_headers_with_and_without_counts() {
        assert_eq!(hunk_counts("@@ -3,3 +3,5 @@ fn main() {"), Some((3, 5)));
        assert_eq!(hunk_counts("@@ -0,0 +1 @@"), Some((0, 1)));
        assert_eq!(hunk_counts("@@ -7 +6,0 @@"), Some((1, 0)));
        assert_eq!(hunk_counts("@@@ -1,2 -1,2 +1,3 @@@"), None);
        assert_eq!(hunk_counts("+@@ -1 +1 @@"), None);
    }

    #[test]
    fn edited_is_the_smaller_side_of_each_hunk() {
        assert_eq!(hunk_lines(3, 5), (2, 0, 3));
        assert_eq!(hunk_lines(5, 3), (0, 2, 3));
        assert_eq!(hunk_lines(0, 4), (4, 0, 0));
    }

    #[test]
    fn a_patch_of_several_files_renames_and_odd_lines() {
        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n\
index 1..2 100644\n\
--- a/src/lib.rs\n\
+++ b/src/lib.rs\n\
@@ -1,3 +1,5 @@\n\
-a\n-b\n-c\n\
+++ not a header\n+--- nor this\n+x\n+y\n+z\n\
@@ -10 +12,0 @@\n\
-gone\n\
diff --git a/old.md b/new.md\n\
similarity index 90%\n\
rename from old.md\n\
rename to new.md\n\
--- a/old.md\n\
+++ b/new.md\n\
@@ -2 +2 @@\n\
-x\n+y\n\
diff --git a/pure.txt b/moved.txt\n\
similarity index 100%\n\
rename from pure.txt\n\
rename to moved.txt\n\
diff --git a/logo.png b/logo.png\n\
Binary files a/logo.png and b/logo.png differ\n\
diff --git a/gone.rs b/gone.rs\n\
deleted file mode 100644\n\
--- a/gone.rs\n\
+++ /dev/null\n\
@@ -1,2 +0,0 @@\n\
-a\n-b\n\
diff --git \"a/caf\\303\\251 x.rs\" \"b/caf\\303\\251 x.rs\"\n\
--- \"a/caf\\303\\251 x.rs\"\n\
+++ \"b/caf\\303\\251 x.rs\"\n\
@@ -0,0 +1 @@\n\
+new\n\\ No newline at end of file\n";
        let files = parse_patch(patch);
        assert_eq!(
            files,
            vec![
                FileLines {
                    path: "src/lib.rs".into(),
                    added: 2,
                    removed: 1,
                    edited: 3
                },
                FileLines {
                    path: "new.md".into(),
                    added: 0,
                    removed: 0,
                    edited: 1
                },
                FileLines {
                    path: "gone.rs".into(),
                    added: 0,
                    removed: 2,
                    edited: 0
                },
                FileLines {
                    path: "café x.rs".into(),
                    added: 1,
                    removed: 0,
                    edited: 0
                },
            ]
        );
    }
}
