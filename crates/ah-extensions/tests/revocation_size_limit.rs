// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The size budget of the EX7 revocation-list reader.
//!
//! `RevocationList::load` reads "at most 1 MiB" of a `revocations.toml`.
//! `specs/Extensions.md` says the same for both the registry reader (install)
//! and the installed-store reader (launch): "the final component must be a
//! regular, non-hard-linked file of at most 1 MiB". A list that fits the
//! budget must be read and enforced in full. Otherwise a registry or store
//! with a long revocation history would fail closed on every install and
//! launch, instead of refusing only the revoked versions. A list one byte
//! larger is refused, never truncated or ignored.

mod support;

use std::fs;
use std::io::Write;

use ah_extensions::revocation::REVOCATIONS_FILE;
use ah_extensions::{RevocationList, VersionIdentity};
use support::logged;

/// The byte budget that `RevocationList::load` documents ("at most 1 MiB").
const DOCUMENTED_LIMIT: usize = 1024 * 1024;

/// The one real entry of the fixture. It has no trailing newline, so the last
/// byte of the list is the closing quote of `reason`. The entry is honoured
/// only if every byte up to the limit was read and parsed.
const ENTRY: &str = concat!(
    "[[revocations]]\n",
    "name = \"figma-wireframing\"\n",
    "version = \"1.0.0\"\n",
    "reason = \"leaked credential in payload\"",
);

/// A valid `revocations.toml` of exactly `total` bytes. A leading TOML comment
/// pads the file, and [`ENTRY`] fills its final bytes.
fn revocation_list_of_size(total: usize) -> String {
    // The comment characters, the comment's newline, then the entry.
    let padding = total - ENTRY.len() - 1;
    let mut text = "#".repeat(padding);
    text.push('\n');
    text.push_str(ENTRY);
    assert_eq!(
        text.len(),
        total,
        "the fixture must have the requested size"
    );
    text
}

fn identity(name: &str, version: &str, content_hash: &str) -> VersionIdentity {
    VersionIdentity {
        name: name.to_string(),
        version: version.to_string(),
        content_hash: content_hash.to_string(),
    }
}

/// A revocation list of exactly the documented 1 MiB is loaded, and the entry
/// in its last bytes is enforced. This holds through `load` and through
/// `load_from_root`, which the install-time and launch-time checks call. One
/// more byte fails closed with a size-limit error.
///
/// Kills `crates/ah-extensions/src/revocation.rs:42:40: replace * with +`, in
/// the `MAX_REVOCATION_BYTES` constant. That mutant sets the limit to
/// `1024 + 1024` bytes, so the 1 MiB list is refused with "payload byte limit
/// exceeded" instead of being enforced. The sibling mutant `replace * with /`
/// (a 1-byte limit) fails the same way.
#[test]
fn revocation_list_at_the_one_mebibyte_limit_is_enforced_and_one_byte_more_fails_closed() {
    logged("revocation-size-limit", |log| {
        let root = tempfile::tempdir()?;
        let path = root.path().join(REVOCATIONS_FILE);
        let revoked = identity("figma-wireframing", "1.0.0", &"ab".repeat(32));
        let sibling = identity("figma-wireframing", "1.0.1", &"ab".repeat(32));

        // Exactly at the documented limit: read in full and enforced.
        fs::write(&path, revocation_list_of_size(DOCUMENTED_LIMIT))?;
        let list = RevocationList::load(&path).map_err(|error| {
            format!(
                "a {DOCUMENTED_LIMIT}-byte revocation list is within the documented 1 MiB \
                 limit and must load: {error:#}"
            )
        })?;
        writeln!(log, "at the limit: {:?}", list.revocations)?;
        assert_eq!(
            list.revocations.len(),
            1,
            "the single entry in the last bytes of the list is parsed"
        );
        let entry = list
            .revocation_for(&revoked)
            .expect("figma-wireframing@1.0.0 is revoked by the last entry of a 1 MiB list");
        assert_eq!(
            entry.reason.as_deref(),
            Some("leaked credential in payload"),
            "the refusal carries the listed reason"
        );
        assert!(
            !list.is_revoked(&sibling),
            "a version that the list does not name stays installable"
        );

        // The registry (install) and store (launch) entry point reads the same list.
        let from_root = RevocationList::load_from_root(root.path()).map_err(|error| {
            format!("load_from_root must read the same 1 MiB revocation list: {error:#}")
        })?;
        assert_eq!(
            from_root.revocations, list.revocations,
            "load_from_root sees the same entries as load"
        );

        // One byte over the limit: refused, not truncated or ignored.
        fs::write(&path, revocation_list_of_size(DOCUMENTED_LIMIT + 1))?;
        let error = RevocationList::load(&path)
            .expect_err("a revocation list one byte over 1 MiB must be refused");
        writeln!(log, "one byte over the limit: {error:#}")?;
        assert!(
            format!("{error:#}").contains("limit exceeded"),
            "the refusal names the size limit: {error:#}"
        );
        Ok(())
    });
}
