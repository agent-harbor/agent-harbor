// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Patch bundles and repository URLs as `ah cloud land` reads and records
//! them, through the crate's public API
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Patch bundles
//! (CLD-AREQ8)" and § "`ah cloud land` (CLD-AREQ9)"): the size a bundle may
//! have, and the user information taken out of the lines git prints about a
//! remote, with nothing else taken.
//!
//! # Mocks
//!
//! None: the functions tested are pure and read only their arguments; no git
//! runs and no file is written. The bundle is hand-made `git format-patch
//! --stdout --base` output (the form § Patch bundles fixes) padded to the size
//! limit, and git's lines are hand-written in the shape git prints them.

use ah_claude_cloud::bundle::{BundleError, BundlePatch, PatchBundle, parse_bundle};
use ah_claude_cloud::repo_url::redact_urls_in;

/// The session's commit, on the bundle's `From ` line.
const COMMIT: &str = "147b054d0c42f9013db4f2689c12ff28f6908673";
/// The landing-branch commit the bundle was made on (`--base`).
const BASE: &str = "2c1b67202ffa55ad312cd7bfa0b8ecb2f2667899";

/// A bundle may hold up to 16 MiB (§ "Patch bundles (CLD-AREQ8)", "Limits":
/// at most 16 MiB): a well-formed bundle of exactly 16 MiB is read to its
/// end, its `base-commit:` trailer included, and one byte more is refused as
/// too large.
#[test]
fn a_bundle_of_sixteen_mebibytes_is_read_and_one_byte_more_is_refused() {
    const SIXTEEN_MIB: usize = 16 * 1024 * 1024;
    let head = format!(
        "From {COMMIT} Mon Sep 17 00:00:00 2001\n\
         From: A U Thor <author@example.com>\n\
         Date: Mon, 16 Nov 2026 22:25:35 +0000\n\
         Subject: [PATCH] data: add the large fixture\n\
         \n\
         ---\n data/large.txt | 1 +\n\
         \n\
         diff --git a/data/large.txt b/data/large.txt\n\
         +"
    );
    let tail = format!("\n\nbase-commit: {BASE}\n-- \n2.43.0\n");
    let mut bytes = Vec::with_capacity(SIXTEEN_MIB + 1);
    bytes.extend_from_slice(head.as_bytes());
    bytes.extend_from_slice(&vec![b'x'; SIXTEEN_MIB - head.len() - tail.len()]);
    bytes.extend_from_slice(tail.as_bytes());
    assert_eq!(bytes.len(), SIXTEEN_MIB);

    assert_eq!(
        parse_bundle(&bytes),
        Ok(PatchBundle {
            patches: vec![BundlePatch {
                commit: COMMIT.to_owned(),
                subject: "data: add the large fixture".to_owned(),
            }],
            base_commit: Some(BASE.to_owned()),
        })
    );

    bytes.push(b'\n');
    assert_eq!(parse_bundle(&bytes), Err(BundleError::TooLarge));
}

/// Only a URL's own user information is taken out of what git printed
/// (§ "`ah cloud land` (CLD-AREQ9)": its output is kept with URLs without
/// user information): a URL's authority ends at whitespace, so a URL without
/// a path keeps its host, and an `@` further along the line, such as an
/// e-mail address in git's message, is left where it is.
#[test]
fn text_after_a_url_without_a_path_is_kept() {
    let plain = "fatal: unable to access https://git.example.com: ask admin@example.com";
    assert_eq!(redact_urls_in(plain), plain);
    assert_eq!(
        redact_urls_in(
            "fatal: unable to access https://user:pass@git.example.com: ask admin@example.com"
        ),
        plain
    );
    let two_lines = "To https://git.example.com\nhint: ask admin@example.com";
    assert_eq!(redact_urls_in(two_lines), two_lines);
}
