// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a configuration write lands, with which mode, and what the patched
//! file looks like (`specs/Configuration.md` §"Writing configuration files";
//! the `config_core::writer` doc comments).
//!
//! - A chain of links is followed up to Linux's `MAXSYMLINKS` (40) links and
//!   the write lands on the file at its end; a longer chain is refused. A
//!   path that cannot be inspected has no write target.
//! - A `private` write (`AtomicWriteOptions::private`) is owner-only, also
//!   when the file is new and the process umask would leave it readable to
//!   group and others.
//! - A new nested key is written under one standard `[a.b]` section, without
//!   empty parent headers (`implicit_table`, `edit_item`), and a table value
//!   that replaces a key inside an inline table stays inline.
//! - `insert_toml_dotted` / `remove_toml_dotted` set and remove a dotted key
//!   on a plain `toml::Value`, replacing a non-table in the way when setting.

mod support;

use std::path::Path;

use config_core::writer;
use support::logged;

/// The text of the file at `path`.
fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))
}

/// Unix-only helpers: links, permission bits and the process umask.
#[cfg(unix)]
mod unix {
    use std::path::Path;

    /// Whether `path` is itself a symlink.
    pub fn is_symlink(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    }

    /// The permission bits of the file at `path`.
    pub fn mode_of(path: &Path) -> Result<u32, String> {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o777)
            .map_err(|err| format!("stat {}: {err}", path.display()))
    }

    /// Sets the process umask until dropped, then puts the previous one back.
    /// The umask is process-wide: a test holding this is `serial(umask)`.
    pub struct Umask(libc::mode_t);

    impl Umask {
        pub fn set(mask: libc::mode_t) -> Self {
            // SAFETY: umask(2) only swaps the calling process's file mode
            // creation mask; it cannot fail and touches no memory.
            Self(unsafe { libc::umask(mask) })
        }
    }

    impl Drop for Umask {
        fn drop(&mut self) {
            // SAFETY: as in `Umask::set`.
            unsafe { libc::umask(self.0) };
        }
    }
}

/// A chain of exactly 40 links (Linux's `MAXSYMLINKS`) is followed to the
/// file at its end and the write lands there with every link kept; with a
/// 41st link the chain is too long and the write is refused.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#links-are-preserved-the-write-lands-at-the-destination
#[cfg(unix)]
#[test]
fn a_forty_link_chain_is_followed_and_a_longer_one_is_refused() {
    logged(
        "a_forty_link_chain_is_followed_and_a_longer_one_is_refused",
        |log| {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let real = dir.path().join("real.toml");
            std::fs::write(&real, "a = 1\n").map_err(|err| err.to_string())?;
            // link-01 -> real.toml, link-02 -> link-01, ..., link-41 -> link-40,
            // each target relative to the link's own directory.
            let mut previous = "real.toml".to_owned();
            let mut links = Vec::new();
            for hop in 1..=41 {
                let name = format!("link-{hop:02}.toml");
                let link = dir.path().join(&name);
                std::os::unix::fs::symlink(&previous, &link).map_err(|err| err.to_string())?;
                links.push(link);
                previous = name;
            }
            let forty = &links[39];
            let forty_one = &links[40];

            let target = writer::resolve_write_target(forty)
                .map_err(|err| format!("a 40-link chain is not followed: {err:#}"))?;
            ensure!(log, target.via_symlink, "the path is a link: {target:?}");
            ensure_eq!(
                log,
                target.resolved,
                real.canonicalize().map_err(|err| err.to_string())?,
                "the write target is the file at the end of the chain"
            );
            writer::write_text_atomically(forty, "a = 2\n")
                .map_err(|err| format!("the write through 40 links failed: {err:#}"))?;
            ensure_eq!(
                log,
                read(&real)?,
                "a = 2\n".to_owned(),
                "the file at the end of the chain is written"
            );
            ensure!(
                log,
                links.iter().all(|link| unix::is_symlink(link)),
                "every link of the chain is still a link"
            );

            let message = match writer::resolve_write_target(forty_one) {
                Ok(target) => {
                    return Err(format!("a 41-link chain was followed: {target:?}"));
                }
                Err(err) => format!("{err:#}"),
            };
            ensure!(
                log,
                message.contains(&forty_one.display().to_string()),
                "the refusal names the path: {message}"
            );
            ensure!(
                log,
                writer::write_text_atomically(forty_one, "a = 3\n").is_err(),
                "a write through 41 links is refused"
            );
            ensure_eq!(
                log,
                read(&real)?,
                "a = 2\n".to_owned(),
                "the refused write changes nothing"
            );
            ensure!(
                log,
                links.iter().all(|link| unix::is_symlink(link)),
                "the refused write replaces no link"
            );
            Ok(())
        },
    );
}

/// A path that cannot be inspected, because one of its directories is a
/// regular file, has no write target, whether it is written to directly or
/// is the target of a link: resolving it is an error naming it, and a write
/// through the link changes nothing.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#links-are-preserved-the-write-lands-at-the-destination
#[cfg(unix)]
#[test]
fn a_path_that_cannot_be_inspected_has_no_write_target() {
    logged(
        "a_path_that_cannot_be_inspected_has_no_write_target",
        |log| {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let notes = dir.path().join("notes.txt");
            std::fs::write(&notes, "a regular file\n").map_err(|err| err.to_string())?;
            let under_a_file = notes.join("config.toml");

            let message = match writer::resolve_write_target(&under_a_file) {
                Ok(target) => {
                    return Err(format!(
                        "a path under a regular file has a write target: {target:?}"
                    ));
                }
                Err(err) => format!("{err:#}"),
            };
            log.line(format!("direct: {message}"));
            ensure!(
                log,
                message.contains(&under_a_file.display().to_string()),
                "the error names the path: {message}"
            );

            let link = dir.path().join("config.toml");
            std::os::unix::fs::symlink(&under_a_file, &link).map_err(|err| err.to_string())?;
            let message = match writer::resolve_write_target(&link) {
                Ok(target) => {
                    return Err(format!(
                        "a link to a path under a regular file has a write target: {target:?}"
                    ));
                }
                Err(err) => format!("{err:#}"),
            };
            log.line(format!("through a link: {message}"));
            ensure!(
                log,
                message.contains(&link.display().to_string())
                    && message.contains(&under_a_file.display().to_string()),
                "the error names the link and the path it leads to: {message}"
            );

            let written = writer::write_config_key(&link, "ui", toml::Value::String("tui".into()));
            ensure!(log, written.is_err(), "the write is refused: {written:?}");
            ensure!(log, unix::is_symlink(&link), "the link is kept");
            ensure_eq!(
                log,
                read(&notes)?,
                "a regular file\n".to_owned(),
                "the regular file in the way is untouched"
            );
            Ok(())
        },
    );
}

/// A `private` write leaves no permission bits for group and others, also
/// on a file it creates without a `new_file_mode` while the umask would let
/// group and others read it, through the plain atomic write and through the
/// compare-and-swap commit.
///
/// @tag config-core
/// @tag unit
#[cfg(unix)]
#[test]
#[serial_test::serial(umask)]
fn a_private_write_is_owner_only_under_a_permissive_umask() {
    logged(
        "a_private_write_is_owner_only_under_a_permissive_umask",
        |log| {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let private = writer::AtomicWriteOptions {
                new_file_mode: None,
                private: true,
            };
            let _umask = unix::Umask::set(0o022);

            // The premise: with this umask an ordinary new file, whose mode
            // the umask decides, is readable to group and others.
            let ordinary = dir.path().join("ordinary.toml");
            writer::write_text_atomically(&ordinary, "editor = \"vim\"\n")
                .map_err(|err| format!("{err:#}"))?;
            ensure_eq!(
                log,
                unix::mode_of(&ordinary)?,
                0o644,
                "the umask is in charge of an ordinary new file"
            );

            let plain = dir.path().join("plain.toml");
            writer::write_text_atomically_with(&plain, "api_key = \"invented\"\n", &private)
                .map_err(|err| format!("{err:#}"))?;
            let mode = unix::mode_of(&plain)?;
            ensure_eq!(
                log,
                mode & 0o077,
                0,
                "a private new file grants nothing to group and others: {mode:o}"
            );
            ensure_eq!(
                log,
                mode & 0o600,
                0o600,
                "its owner can read and write it: {mode:o}"
            );

            let committed = dir.path().join("committed.toml");
            let options = writer::CasOptions {
                atomic: private,
                ..writer::CasOptions::default()
            };
            writer::write_config_key_cas(
                &committed,
                "servers.dev.api_key",
                toml::Value::String("invented".into()),
                &options,
            )
            .map_err(|err| format!("{err:#}"))?;
            let mode = unix::mode_of(&committed)?;
            ensure_eq!(
                log,
                mode & 0o077,
                0,
                "a private compare-and-swap commit of a new file grants nothing to group and \
                 others: {mode:o}"
            );
            ensure_eq!(
                log,
                mode & 0o600,
                0o600,
                "its owner can read and write it: {mode:o}"
            );
            Ok(())
        },
    );
}

/// A key nested in tables that do not exist yet is written under one
/// standard `[a.b]` section header, with no empty header for the parent
/// table and no inline table.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_new_nested_key_is_written_under_one_section_header() {
    logged(
        "a_new_nested_key_is_written_under_one_section_header",
        |log| {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let path = dir.path().join("config.toml");

            writer::write_config_key(
                &path,
                "servers.dev.url",
                toml::Value::String("https://dev.example.test".into()),
            )
            .map_err(|err| format!("{err:#}"))?;
            ensure_eq!(
                log,
                read(&path)?,
                "[servers.dev]\nurl = \"https://dev.example.test\"\n".to_owned(),
                "one section for the new key, no empty [servers] header"
            );

            // A second key in a sibling section of the same parent.
            writer::write_config_key(
                &path,
                "servers.prod.url",
                toml::Value::String("https://prod.example.test".into()),
            )
            .map_err(|err| format!("{err:#}"))?;
            let text = read(&path)?;
            ensure!(
                log,
                text.contains("[servers.dev]\nurl = \"https://dev.example.test\"\n")
                    && text.contains("[servers.prod]\nurl = \"https://prod.example.test\"\n"),
                "each key under its own section header:\n{text}"
            );
            ensure!(
                log,
                !text.contains("[servers]") && !text.contains('{'),
                "no empty parent header and no inline table:\n{text}"
            );
            Ok(())
        },
    );
}

/// A table value that replaces a key inside an inline table is written
/// inline in its place, and the inline table's other keys are kept.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_table_value_replacing_a_key_inside_an_inline_table_stays_inline() {
    logged(
        "a_table_value_replacing_a_key_inside_an_inline_table_stays_inline",
        |log| {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let path = dir.path().join("config.toml");
            std::fs::write(&path, "tools = { editor = \"vim\", pager = \"less\" }\n")
                .map_err(|err| err.to_string())?;
            let pager: toml::Value = toml::from_str("command = \"less\"\nargs = [\"-R\"]\n")
                .map_err(|err| err.to_string())?;

            writer::write_config_key(&path, "tools.pager", pager.clone())
                .map_err(|err| format!("{err:#}"))?;

            let text = read(&path)?;
            log.line(format!("written:\n{text}"));
            let document: toml::Value =
                text.parse().map_err(|err| format!("does not parse: {err}\n{text}"))?;
            ensure_eq!(
                log,
                document.get("tools").and_then(|tools| tools.get("pager")),
                Some(&pager),
                "the new table is in place of the old value"
            );
            ensure_eq!(
                log,
                document
                    .get("tools")
                    .and_then(|tools| tools.get("editor"))
                    .and_then(toml::Value::as_str),
                Some("vim"),
                "the inline table's other key is kept"
            );
            ensure!(
                log,
                text.lines().filter(|line| line.starts_with("tools = {")).count() == 1
                    && !text.contains("[tools"),
                "`tools` is still one inline table:\n{text}"
            );
            Ok(())
        },
    );
}

/// `insert_toml_dotted` sets a dotted key on a plain `toml::Value`, creating
/// the tables on the way and replacing a non-table in the way, and
/// `remove_toml_dotted`, its inverse, removes it and reports whether it did.
///
/// @tag config-core
/// @tag unit
#[test]
fn dotted_keys_are_set_and_removed_on_a_plain_toml_value() {
    logged(
        "dotted_keys_are_set_and_removed_on_a_plain_toml_value",
        |log| {
            let url = |text: &str| toml::Value::String(text.to_owned());
            let lookup = |root: &toml::Value, dotted: &str| -> Option<toml::Value> {
                dotted.split('.').try_fold(root, |value, part| value.get(part)).cloned()
            };

            let mut root: toml::Value =
                toml::from_str("editor = \"vim\"\nservers = 1\n").map_err(|err| err.to_string())?;
            writer::insert_toml_dotted(&mut root, "servers.dev.url", url("https://dev"))
                .map_err(|err| format!("{err:#}"))?;
            ensure_eq!(
                log,
                lookup(&root, "servers.dev.url"),
                Some(url("https://dev")),
                "the key is set, `servers = 1` in the way replaced by a table"
            );
            writer::insert_toml_dotted(&mut root, "servers.dev.url", url("https://dev2"))
                .map_err(|err| format!("{err:#}"))?;
            ensure_eq!(
                log,
                lookup(&root, "servers.dev.url"),
                Some(url("https://dev2")),
                "setting it again replaces the value"
            );
            writer::insert_toml_dotted(&mut root, "ui", url("tui"))
                .map_err(|err| format!("{err:#}"))?;
            ensure_eq!(
                log,
                lookup(&root, "ui"),
                Some(url("tui")),
                "a one-segment key"
            );
            ensure_eq!(
                log,
                lookup(&root, "editor"),
                Some(url("vim")),
                "other keys are kept"
            );
            ensure!(
                log,
                writer::insert_toml_dotted(&mut root, "servers..url", url("x")).is_err(),
                "an empty segment is refused"
            );

            let removed = writer::remove_toml_dotted(&mut root, "servers.dev.url")
                .map_err(|err| format!("{err:#}"))?;
            ensure!(log, removed, "removing a key that is set reports it");
            ensure_eq!(
                log,
                lookup(&root, "servers.dev.url"),
                None,
                "the key is gone"
            );
            ensure_eq!(
                log,
                lookup(&root, "ui"),
                Some(url("tui")),
                "other keys are kept"
            );
            for missing in ["servers.dev.url", "nope.url", "ui.url"] {
                let removed = writer::remove_toml_dotted(&mut root, missing)
                    .map_err(|err| format!("{missing}: {err:#}"))?;
                ensure!(
                    log,
                    !removed,
                    "{missing}: a key that is not set (or a non-table on the way) is no removal"
                );
            }
            ensure!(
                log,
                writer::remove_toml_dotted(&mut root, ".url").is_err(),
                "an empty segment is refused"
            );
            Ok(())
        },
    );
}
