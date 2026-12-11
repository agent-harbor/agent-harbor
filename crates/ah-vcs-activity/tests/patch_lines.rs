// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The paths and lines of a zero-context patch
//! (`specs/VCS-Activity-Metrics.md` § "Lines";
//! `ah_vcs_activity::hunks::parse_patch`): Git's patch format
//! (<https://git-scm.com/docs/diff-generate-patch>), which follows GNU diff's
//! unified format, with the paths Git C-quotes
//! (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-corequotePath>).
//!
//! * `vam_quoted_paths_are_read_with_every_c_escape`: a path holding the
//!   bytes Git writes as `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r`, `\"` and
//!   `\\` is read back byte for byte, and the file's lines are its own.
//! * `vam_a_hunk_consumes_exactly_the_lines_its_header_announces`: once a
//!   hunk's announced lines are read, the next `---`/`+++` pair is a file
//!   header again, even with no `diff` line before it.
//!
//! # Mocks
//!
//! None: the patches are text as `git log -p --unified=0` and GNU diff print
//! them.

use ah_vcs_activity::hunks::{FileLines, parse_patch};

/// Every simple C escape of a quoted path decodes to its byte, so the file
/// type (and the counts) belong to the real path.
#[test]
fn vam_quoted_paths_are_read_with_every_c_escape() {
    let quoted = r#""b/a\ab\bc\td\ne\vf\fg\rh\"i\\j.md""#;
    let old = r#""a/a\ab\bc\td\ne\vf\fg\rh\"i\\j.md""#;
    let patch = format!(
        "diff --git {old} {quoted}\n\
         --- {old}\n\
         +++ {quoted}\n\
         @@ -1,2 +1,3 @@\n\
         -one\n-two\n+uno\n+dos\n+tres\n"
    );
    assert_eq!(
        parse_patch(&patch),
        vec![FileLines {
            path: "a\u{7}b\u{8}c\td\ne\u{b}f\u{c}g\rh\"i\\j.md".into(),
            added: 1,
            removed: 0,
            edited: 2,
        }]
    );
}

/// A hunk consumes exactly the `-` and `+` lines its header announces: the
/// file header that follows them is read as one, so the second file's lines
/// are not added to the first's.
#[test]
fn vam_a_hunk_consumes_exactly_the_lines_its_header_announces() {
    let patch = "--- a/one.rs\n\
                 +++ b/one.rs\n\
                 @@ -1 +1 @@\n\
                 -a\n\
                 +b\n\
                 --- a/two.md\n\
                 +++ b/two.md\n\
                 @@ -0,0 +1,2 @@\n\
                 +x\n\
                 +y\n";
    assert_eq!(
        parse_patch(patch),
        vec![
            FileLines {
                path: "one.rs".into(),
                added: 0,
                removed: 0,
                edited: 1,
            },
            FileLines {
                path: "two.md".into(),
                added: 2,
                removed: 0,
                edited: 0,
            },
        ]
    );
}
