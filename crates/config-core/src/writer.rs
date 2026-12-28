// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writing configuration files (`specs/Configuration.md`, "Writing
//! configuration files").
//!
//! Every Agent Harbor writer of a configuration file goes through this module:
//! `ah config set` / `--delete`, `ah servers add/remove`, onboarding, the TUI
//! Settings dialog, `ah server remote-tasks`, the always-on voice toggle of the
//! background process, `ah extensions` and the Extras store, and the workspace
//! file import. A write is a **patch** of the current file:
//!
//! - it is applied to the file's [`toml_edit`] document model, so comments,
//!   key order and formatting of everything the patch does not touch survive
//!   ([`parse_config_document`], [`set_dotted_item`], [`remove_dotted_item`]);
//! - it is published through the compare-and-swap commit ([`commit_patch_cas`],
//!   [`edit_config_cas`]), so a change another writer made between the read and
//!   the publish is never lost: the patch is re-applied on top of it.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// The `toml_edit` this module's document API is written against, so callers
/// build their patches with the same version.
pub use toml_edit;

/// Persist one dotted key into a TOML config file, leaving every other key,
/// comment and formatting alone.
///
/// Typed rather than string-only, because a boolean key written as the string
/// `"true"` reads back as a non-boolean and every consumer that pointer-reads it
/// falls through to its default — a setting that reports success and does
/// nothing. `ah server remote-tasks` writes `daemon.accept-remote-tasks` through
/// here for exactly that reason.
///
/// This is [`write_config_key_cas`] with the default [`CasOptions`]: the write is
/// atomic (temp file in the same directory, then a swap or rename), so an
/// interrupted run cannot leave the user with a truncated config; an existing
/// file's mode is carried onto the replacement (an operator who tightened
/// `config.toml` to `0600` must not have it widened back to the umask default);
/// and a concurrent change to the file is kept, not overwritten.
pub fn write_config_key(path: &Path, key: &str, value: toml::Value) -> Result<()> {
    write_config_key_cas(path, key, value, &CasOptions::default()).map(|_| ())
}

/// Apply one dotted key/value onto the TOML text `base`, preserving the rest of
/// the document (comments and formatting included), and render the result.
///
/// This is the **patch** in the compare-and-swap sense: it is a pure function
/// of the current file contents, so it can be re-applied onto a new base after
/// a conflict and keep both the concurrent writer's change and this one.
fn apply_dotted_patch(base: &str, key: &str, value: &toml::Value, path: &Path) -> Result<String> {
    let mut document = parse_config_document(base, path)?;
    set_dotted_item(&mut document, key, value)?;
    Ok(document.to_string())
}

/// Persist one dotted key through the full compare-and-swap commit described in
/// `specs/Configuration.md` ("Writing configuration files"): the edit is a
/// patch, serialized AH writers hold the advisory sidecar lock, and the publish
/// never overwrites a change made by a writer outside AH between the base read
/// and the swap.
///
/// Returns a [`CasReport`] naming the commit method actually used and how many
/// external conflicts were resolved along the way.
pub fn write_config_key_cas(
    path: &Path,
    key: &str,
    value: toml::Value,
    options: &CasOptions,
) -> Result<CasReport> {
    let path_for_err = path.to_path_buf();
    let patch = move |base: &str| -> Result<String> {
        apply_dotted_patch(base, key, &value, &path_for_err)
    };
    commit_patch_cas(path, &patch, options)
}

/// Replace `path` with `rendered` atomically, carrying the original's
/// permissions and leaving any symlink at `path` intact.
///
/// See [`write_config_key`] for why each step is there; the workspace-file
/// import writes through this too, so neither writer can leave a truncated
/// configuration file behind. Symlink handling is described on
/// [`write_text_atomically_with`].
pub fn write_text_atomically(path: &Path, rendered: &str) -> Result<()> {
    write_text_atomically_with(path, rendered, &AtomicWriteOptions::default())
}

/// Knobs for [`write_text_atomically_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AtomicWriteOptions {
    /// Unix permission bits for a file that does **not** exist yet. `None`
    /// leaves the process umask in charge. An existing file always keeps its
    /// own mode (see [`Self::private`] for the one narrowing exception).
    pub new_file_mode: Option<u32>,
    /// Strip group/other permission bits from the result, even when the file
    /// already exists. Only for content that is itself secret (an inline API
    /// key); a configuration file is never widened, and is narrowed only when
    /// it is about to hold a secret.
    pub private: bool,
}

/// Where a configuration write actually lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWriteTarget {
    /// The path the caller asked to write.
    pub requested: PathBuf,
    /// The regular file the write replaces: `requested` with every symlink in
    /// its chain followed. Equal to `requested` when it is not a symlink.
    pub resolved: PathBuf,
    /// Whether `requested` is a symlink (possibly a chain of them).
    pub via_symlink: bool,
}

/// The longest symlink chain followed before giving up, matching Linux's
/// `MAXSYMLINKS` (40). A longer chain is almost certainly a loop.
const MAX_SYMLINK_HOPS: usize = 40;

/// Follow the symlink chain at `path` (if any) to the file a write must
/// replace.
///
/// Configuration files are routinely managed by dotfiles tooling: GNU stow
/// links `~/.config/agent-harbor/config.toml` into a git checkout, and Home
/// Manager links it into `/nix/store`, whose entry is in turn often an
/// out-of-store link back into the dotfiles checkout. Replacing such a path by
/// `rename` would turn the link into a regular file, silently detaching the
/// configuration from its source of truth — so every writer resolves first and
/// replaces the *final* file instead.
///
/// The chain is followed hop by hop with `read_link` rather than with
/// `canonicalize`, because `canonicalize` fails on a dangling link and a
/// dangling link is still a statement about where the file should be created
/// (exactly like `echo > link` would). A relative link target is resolved
/// against the directory containing the link, as the kernel does.
pub fn resolve_write_target(path: &Path) -> Result<ConfigWriteTarget> {
    refuse_no_home_user_config(path)?;
    let mut current = path.to_path_buf();
    let mut hops = 0usize;
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    anyhow::bail!(
                        "config '{}' is a symlink chain longer than {MAX_SYMLINK_HOPS} links \
                         (a loop?); refusing to write through it",
                        path.display()
                    );
                }
                let target = std::fs::read_link(&current).map_err(|err| {
                    anyhow::anyhow!(
                        "failed to read symlink '{}' (on the way to config '{}'): {err}",
                        current.display(),
                        path.display()
                    )
                })?;
                current = if target.is_absolute() {
                    target
                } else {
                    // Joining (not normalizing) keeps `..` for the kernel to
                    // resolve physically, which is what link resolution does.
                    current.parent().map(|dir| dir.join(&target)).unwrap_or(target)
                };
            }
            Ok(_) => break,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "failed to inspect '{}' (on the way to config '{}'): {err}",
                    current.display(),
                    path.display()
                ));
            }
        }
    }

    let via_symlink = hops > 0;
    // Present the resolved file with a canonical directory so the error
    // messages name the real location (e.g. `/nix/store/...`), not a string of
    // `../` hops. The directory may legitimately be missing for a plain path
    // (it is created below), so fall back to the joined form.
    let resolved = if via_symlink {
        match (current.parent(), current.file_name()) {
            (Some(dir), Some(name)) => {
                dir.canonicalize().map(|dir| dir.join(name)).unwrap_or_else(|_| current.clone())
            }
            _ => current.clone(),
        }
    } else {
        current
    };
    Ok(ConfigWriteTarget {
        requested: path.to_path_buf(),
        resolved,
        via_symlink,
    })
}

/// A write to the user configuration file of a process with no home directory
/// fails, with words that say so rather than the "not a directory" the path
/// gives (`specs/Configuration.md` § Locations).
fn refuse_no_home_user_config(path: &Path) -> Result<()> {
    anyhow::ensure!(
        !crate::paths::is_no_home_user_config(path),
        "{}",
        crate::paths::NO_HOME_WRITE_REFUSAL
    );
    Ok(())
}

/// Whether `path` is a symlink itself, or sits in a directory that is one.
///
/// This is the "managed by dotfiles tooling" test used to decide whether a
/// secret may be written inline: GNU stow can *fold* a whole directory
/// (`~/.config/agent-harbor -> ~/dotfiles/...`), in which case the file is
/// a regular file but still lives in a (possibly committed) checkout.
pub fn is_managed_path(path: &Path) -> bool {
    let is_link =
        |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|meta| meta.file_type().is_symlink());
    is_link(path) || path.parent().is_some_and(|dir| !dir.as_os_str().is_empty() && is_link(dir))
}

/// The actionable error for a managed symlink whose target cannot be written.
fn managed_symlink_error(
    target: &ConfigWriteTarget,
    cause: &dyn std::fmt::Display,
) -> anyhow::Error {
    anyhow::anyhow!(
        "config '{}' is a managed symlink into a read-only location ('{}'): {cause}. \
         Agent Harbor will not replace the link with a regular file. Edit the source \
         file it is generated from (e.g. your dotfiles / Home Manager configuration) \
         and re-apply it, or replace the symlink with a writable file",
        target.requested.display(),
        target.resolved.display()
    )
}

/// Distinguishes concurrent writers inside one process (the PID alone does not).
static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The resolved destination of a write, with its directory and existing mode,
/// after the symlink chain has been followed and the managed-symlink guards
/// (`/nix/store`, read-only target, missing far-side directory) have passed.
struct PreparedTarget {
    target: ConfigWriteTarget,
    resolved: PathBuf,
    parent: PathBuf,
    current_mode: Option<u32>,
}

/// Resolve `path` to the regular file a write must replace, enforce the
/// managed-symlink guards, and make sure the destination directory exists.
///
/// Factored out of [`write_text_atomically_with`] so the compare-and-swap
/// commit ([`commit_patch_cas`]) lands in exactly the same place with exactly
/// the same link/read-only semantics.
fn prepare_write_target(path: &Path) -> Result<PreparedTarget> {
    let target = resolve_write_target(path)?;
    let resolved = target.resolved.clone();

    if target.via_symlink {
        if resolved.starts_with("/nix/store") {
            return Err(managed_symlink_error(
                &target,
                &"the Nix store is immutable",
            ));
        }
        if let Ok(meta) = std::fs::metadata(&resolved) {
            if meta.permissions().readonly() {
                return Err(managed_symlink_error(
                    &target,
                    &"the target file is read-only",
                ));
            }
        }
    }

    let parent = match resolved.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => anyhow::bail!("config path '{}' has no parent directory", path.display()),
    };
    if target.via_symlink {
        // Creating directories on the far side of a link would scatter files
        // through a tree the operator manages by other means.
        if !parent.is_dir() {
            anyhow::bail!(
                "config '{}' is a symlink to '{}', whose directory does not exist",
                path.display(),
                resolved.display()
            );
        }
    } else {
        std::fs::create_dir_all(&parent).map_err(|err| {
            anyhow::anyhow!(
                "failed to create config directory '{}': {err}",
                parent.display()
            )
        })?;
    }

    let current_mode = existing_mode(&resolved);
    Ok(PreparedTarget {
        target,
        resolved,
        parent,
        current_mode,
    })
}

/// Replace `path` with `rendered` atomically: a temporary file in the same
/// directory as the file being replaced, `fsync`, then `rename` over it.
///
/// **Symlinks are preserved.** When `path` is a symlink (or a chain of them),
/// the write targets the fully resolved final file: the temporary file is
/// created in *that* file's directory and renamed over *it*, so the link (and
/// every intermediate link) stays exactly as it was. If the resolved file is
/// not writable — it lives in the read-only `/nix/store`, it has no write
/// bits, or its directory refuses the temporary file — the call fails with an
/// error naming both the link and its target, and the link is left untouched.
/// It never falls back to replacing the link.
///
/// The existing file's permission bits are carried onto the replacement
/// (`rename` would otherwise reset them to the umask default); see
/// [`AtomicWriteOptions`] for new files and secret content.
pub fn write_text_atomically_with(
    path: &Path,
    rendered: &str,
    options: &AtomicWriteOptions,
) -> Result<()> {
    let prepared = prepare_write_target(path)?;
    let target = &prepared.target;
    let resolved = prepared.resolved.as_path();
    let parent = prepared.parent.as_path();
    let current_mode = prepared.current_mode;
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        resolved.file_name().and_then(|name| name.to_str()).unwrap_or("config.toml"),
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));

    let fail = |err: &dyn std::fmt::Display, what: &str| -> anyhow::Error {
        if target.via_symlink {
            managed_symlink_error(target, &format_args!("{what}: {err}"))
        } else {
            anyhow::anyhow!("{what} '{}': {err}", path.display())
        }
    };

    let mode = final_mode(current_mode, options);
    if let Err(err) = write_temp(&temp, rendered, mode.is_some()) {
        let _ = std::fs::remove_file(&temp);
        return Err(fail(&err, "failed to write config"));
    }

    if let Some(mode) = mode {
        if let Err(err) = set_mode(&temp, mode) {
            let _ = std::fs::remove_file(&temp);
            return Err(anyhow::anyhow!(
                "failed to carry the permissions of config '{}' onto its replacement: {err}",
                path.display()
            ));
        }
    }

    if let Err(err) = std::fs::rename(&temp, resolved) {
        let _ = std::fs::remove_file(&temp);
        return Err(fail(&err, "failed to replace config"));
    }

    // Best-effort directory fsync so the rename itself is durable.
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Create `temp` exclusively, write `rendered`, and `fsync` it.
///
/// `restricted` creates it `0600`, so content headed for a private file is
/// never briefly readable through a wide umask; otherwise the umask decides,
/// exactly as `File::create` would.
fn write_temp(temp: &Path, rendered: &str, restricted: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open.mode(if restricted { 0o600 } else { 0o666 });
    }
    #[cfg(not(unix))]
    let _ = restricted;
    let mut file = open.open(temp)?;
    file.write_all(rendered.as_bytes())?;
    file.sync_all()
}

/// Permission bits of the file a write replaces, if it exists.
#[cfg(unix)]
fn existing_mode(resolved: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(resolved).ok().map(|meta| meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn existing_mode(_resolved: &Path) -> Option<u32> {
    None
}

/// The mode to publish the replacement with: the existing file's, else the
/// requested new-file mode, else (`None`) whatever the umask produced;
/// narrowed to owner-only for secret content.
fn final_mode(existing: Option<u32>, options: &AtomicWriteOptions) -> Option<u32> {
    let narrow = |mode: u32| if options.private { mode & !0o077 } else { mode };
    match existing.or(options.new_file_mode) {
        Some(mode) => Some(narrow(mode)),
        None if options.private => Some(0o600),
        None => None,
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

pub fn insert_toml_dotted(root: &mut toml::Value, dotted: &str, value: toml::Value) -> Result<()> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }

    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        if !current.is_table() {
            *current = toml::Value::Table(Default::default());
        }
        let table = current
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
        current = table
            .entry((*part).to_string())
            .or_insert_with(|| toml::Value::Table(Default::default()));
    }

    let table = current
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
    table.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Remove the dotted key `dotted` from `root`, the inverse of
/// [`insert_toml_dotted`]. Returns whether a value was removed; a missing
/// key (or a non-table on the way) is `Ok(false)`, an empty segment is an
/// error.
pub fn remove_toml_dotted(root: &mut toml::Value, dotted: &str) -> Result<bool> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }

    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        let Some(table) = current.as_table_mut() else {
            return Ok(false);
        };
        let Some(next) = table.get_mut(*part) else {
            return Ok(false);
        };
        current = next;
    }

    let Some(table) = current.as_table_mut() else {
        return Ok(false);
    };
    Ok(table.remove(parts[parts.len() - 1]).is_some())
}

// ---------------------------------------------------------------------------
// Format-preserving patches (Configuration.md: "Compare-and-swap: never
// overwrite a concurrent change" — "a key-level edit that preserves formatting
// and comments")
// ---------------------------------------------------------------------------

/// Parse the configuration text `base` (the contents of `path`) as a
/// format-preserving [`toml_edit::Document`]. Empty or whitespace-only text is
/// an empty document.
///
/// A parse error names the file and the byte offset only: a TOML error renders
/// the offending source line, and a configuration value is as likely as not a
/// secret (an inline `api_key`), so the source text never reaches the message.
pub fn parse_config_document(base: &str, path: &Path) -> Result<toml_edit::Document> {
    if base.trim().is_empty() {
        // Keep the whitespace an operator left in an otherwise empty file.
        return Ok(toml_edit::Document::new());
    }
    base.parse::<toml_edit::Document>().map_err(|err| {
        let location =
            err.span().map(|span| format!(" at byte {}", span.start)).unwrap_or_default();
        anyhow::anyhow!(
            "failed to parse config '{}'{location}: invalid TOML",
            path.display()
        )
    })
}

/// Split a dotted configuration key into its segments, refusing an empty one.
fn dotted_segments(dotted: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }
    Ok(parts)
}

/// A new intermediate table: implicit, so creating `a.b.c` does not emit empty
/// `[a]` and `[a.b]` headers above `[a.b]`'s first key.
fn implicit_table() -> toml_edit::Table {
    let mut table = toml_edit::Table::new();
    table.set_implicit(true);
    table
}

/// Convert a [`toml::Value`] into a [`toml_edit::Value`] (an inline form: tables
/// become inline tables). Datetimes go through their RFC 3339 text, which both
/// crates parse identically.
fn edit_value(value: &toml::Value) -> Result<toml_edit::Value> {
    Ok(match value {
        toml::Value::String(text) => text.as_str().into(),
        toml::Value::Integer(number) => (*number).into(),
        toml::Value::Float(number) => (*number).into(),
        toml::Value::Boolean(flag) => (*flag).into(),
        toml::Value::Datetime(datetime) => datetime
            .to_string()
            .parse::<toml_edit::Datetime>()
            .map_err(|err| anyhow::anyhow!("invalid datetime '{datetime}': {err}"))?
            .into(),
        toml::Value::Array(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(edit_value(item)?);
            }
            toml_edit::Value::Array(array)
        }
        toml::Value::Table(table) => {
            let mut inline = toml_edit::InlineTable::new();
            for (key, item) in table {
                inline.insert(key, edit_value(item)?);
            }
            toml_edit::Value::InlineTable(inline)
        }
    })
}

/// Convert a [`toml::Value`] into the [`toml_edit::Item`] that holds it: a table
/// becomes a standard `[table]` (unless it must live inside an inline table),
/// anything else a value.
fn edit_item(value: &toml::Value, inline: bool) -> Result<toml_edit::Item> {
    match value {
        toml::Value::Table(table) if !inline => {
            let mut out = toml_edit::Table::new();
            for (key, item) in table {
                out.insert(key, edit_item(item, false)?);
            }
            Ok(toml_edit::Item::Table(out))
        }
        other => Ok(toml_edit::Item::Value(edit_value(other)?)),
    }
}

/// Whether `item` is an inline table (its children must be values).
fn is_inline_table(item: &toml_edit::Item) -> bool {
    matches!(
        item,
        toml_edit::Item::Value(toml_edit::Value::InlineTable(_))
    )
}

/// Replace `existing` by `replacement`, keeping `existing`'s decoration (the
/// whitespace and a trailing `# comment` on a value, the comment lines above a
/// table header) so the line reads as the operator left it.
fn replace_preserving_decor(existing: &mut toml_edit::Item, mut replacement: toml_edit::Item) {
    match (&*existing, &mut replacement) {
        (toml_edit::Item::Value(old), toml_edit::Item::Value(new)) => {
            *new.decor_mut() = old.decor().clone();
        }
        (toml_edit::Item::Table(old), toml_edit::Item::Table(new)) => {
            *new.decor_mut() = old.decor().clone();
            if let Some(position) = old.position() {
                new.set_position(position);
            }
        }
        _ => {}
    }
    *existing = replacement;
}

/// Set the key at `segments` in `document` to `value`, creating the tables on
/// the way, and leaving every other item, comment and blank line as it was.
///
/// The key's own comment lines and trailing comment are kept when it already
/// exists. A non-table in the way (`a = 1` when setting `a.b`) is replaced by a
/// table, as [`insert_toml_dotted`] does.
pub fn set_item_at(
    document: &mut toml_edit::Document,
    segments: &[&str],
    value: &toml::Value,
) -> Result<()> {
    let Some((last, parents)) = segments.split_last() else {
        anyhow::bail!("an empty configuration key cannot be set");
    };
    let invalid = || anyhow::anyhow!("configuration key '{}' is invalid", segments.join("."));
    // Invariant: `current` is table-like (the root always is, and every step
    // below makes the child one before descending into it).
    let mut current: &mut toml_edit::Item = document.as_item_mut();
    for part in parents {
        // Children of an inline table must be inline too.
        let inline = is_inline_table(current);
        let table = current.as_table_like_mut().ok_or_else(invalid)?;
        let needs_table = table.get(part).is_none_or(|item| item.as_table_like().is_none());
        if needs_table {
            let child = if inline {
                toml_edit::Item::Value(toml_edit::Value::InlineTable(Default::default()))
            } else {
                toml_edit::Item::Table(implicit_table())
            };
            match table.get_mut(part) {
                Some(existing) => *existing = child,
                None => {
                    table.insert(part, child);
                }
            }
        }
        current = table.get_mut(part).ok_or_else(invalid)?;
    }
    let inline = is_inline_table(current);
    let item = edit_item(value, inline)?;
    let table = current.as_table_like_mut().ok_or_else(invalid)?;
    match table.get_mut(last) {
        Some(existing) => replace_preserving_decor(existing, item),
        None => {
            table.insert(last, item);
        }
    }
    Ok(())
}

/// [`set_item_at`] for a dotted key (`daemon.accept-remote-tasks`).
pub fn set_dotted_item(
    document: &mut toml_edit::Document,
    dotted: &str,
    value: &toml::Value,
) -> Result<()> {
    set_item_at(document, &dotted_segments(dotted)?, value)
}

/// Remove the dotted key `dotted` from `document`, the inverse of
/// [`set_dotted_item`]. Returns whether an item was removed; a missing key (or a
/// non-table on the way) is `Ok(false)`, an empty segment is an error. Every
/// other item and comment is left as it was.
pub fn remove_dotted_item(document: &mut toml_edit::Document, dotted: &str) -> Result<bool> {
    let parts = dotted_segments(dotted)?;
    let (last, parents) = parts.split_last().expect("split yields at least one segment");
    let mut current: &mut toml_edit::Item = document.as_item_mut();
    for part in parents {
        let Some(table) = current.as_table_like_mut() else {
            return Ok(false);
        };
        let Some(next) = table.get_mut(part) else {
            return Ok(false);
        };
        current = next;
    }
    let Some(table) = current.as_table_like_mut() else {
        return Ok(false);
    };
    Ok(table.remove(last).is_some())
}

/// Commit an edit of the configuration file at `path` through the
/// compare-and-swap commit ([`commit_patch_cas`]), on its format-preserving
/// document model.
///
/// `edit` receives the parsed current file and changes it in place; it is
/// re-run on the new contents after a conflict, so it must be a function of the
/// document it is given (record anything it computes for the caller in a
/// `Cell`, overwritten on every run). An error from `edit` aborts the write and
/// leaves the file untouched.
pub fn edit_config_cas(
    path: &Path,
    edit: &dyn Fn(&mut toml_edit::Document) -> Result<()>,
    options: &CasOptions,
) -> Result<CasReport> {
    let patch = |base: &str| -> Result<String> {
        let mut document = parse_config_document(base, path)?;
        edit(&mut document)?;
        Ok(document.to_string())
    };
    commit_patch_cas(path, &patch, options)
}

/// Remove the dotted key `key` from the configuration file at `path` through
/// the compare-and-swap commit, preserving the rest of the file. A missing file
/// or a key the file does not set is an error naming both, and nothing is
/// written.
pub fn remove_config_key_cas(path: &Path, key: &str, options: &CasOptions) -> Result<CasReport> {
    if !path.exists() {
        anyhow::bail!("configuration file '{}' does not exist", path.display());
    }
    let edit = |document: &mut toml_edit::Document| -> Result<()> {
        if !remove_dotted_item(document, key)? {
            anyhow::bail!(
                "configuration key '{}' not found in {}",
                key,
                path.display()
            );
        }
        Ok(())
    };
    edit_config_cas(path, &edit, options)
}

/// Test seams of the compare-and-swap commit. Not part of the API.
#[doc(hidden)]
pub mod test_hooks {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static BEFORE_PUBLISH: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Run `body` with `hook` armed: the first compare-and-swap commit on this
    /// thread calls it once, with the destination path, after its patched
    /// content is staged and before it is published. A test uses it to play a
    /// writer outside AH editing the file inside the race window, and so prove
    /// that a given writer goes through the compare-and-swap commit and keeps
    /// that edit.
    pub fn with_external_edit_before_publish<R>(
        hook: impl FnOnce(&Path) + 'static,
        body: impl FnOnce() -> R,
    ) -> R {
        BEFORE_PUBLISH.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let result = body();
        BEFORE_PUBLISH.with(|slot| slot.borrow_mut().take());
        result
    }

    pub(super) fn fire(path: &Path) {
        if let Some(hook) = BEFORE_PUBLISH.with(|slot| slot.borrow_mut().take()) {
            hook(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Compare-and-swap commit (Configuration.md: "Writing configuration files")
// ---------------------------------------------------------------------------

/// Which mechanism published the final bytes.
///
/// Recorded on every commit so `ah config --explain` and the debug log can
/// report it, exactly as the spec requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitMethod {
    /// The platform atomic swap: `renameat2(RENAME_EXCHANGE)` on Linux,
    /// `renamex_np(RENAME_SWAP)` on macOS, `ReplaceFileW` on Windows.
    AtomicSwap,
    /// The fallback: re-verify the fingerprint, then a plain `rename`. Used when
    /// the filesystem rejects the atomic swap (and exercisable directly through
    /// [`CasOptions::disable_atomic_swap`]).
    CheckThenRename,
    /// The patch left the existing file exactly as it was, so nothing was
    /// written (its mtime, inode and any editor's view of it stay as they were).
    Unchanged,
}

/// Knobs for [`commit_patch_cas`] / [`write_config_key_cas`].
#[derive(Debug, Clone)]
pub struct CasOptions {
    /// Mode handling for the published file, as for a plain atomic write.
    pub atomic: AtomicWriteOptions,
    /// How many external conflicts to absorb (swap back + re-apply) before
    /// giving up with a conflict error. The spec's default is 5.
    pub max_conflicts: usize,
    /// Skip the atomic swap and go straight to check-then-rename. For
    /// filesystems known to reject the swap, and to exercise the fallback in
    /// tests on filesystems that do support it.
    pub disable_atomic_swap: bool,
}

impl Default for CasOptions {
    fn default() -> Self {
        Self {
            atomic: AtomicWriteOptions::default(),
            max_conflicts: 5,
            disable_atomic_swap: false,
        }
    }
}

/// The outcome of a compare-and-swap commit.
#[derive(Debug, Clone)]
pub struct CasReport {
    /// Which commit method published the bytes.
    pub method: CommitMethod,
    /// How many times an external writer was caught, swapped back and had this
    /// writer's patch re-applied on top of the new base.
    pub conflicts: usize,
    /// Where the write landed (link resolution as for a plain atomic write).
    pub target: ConfigWriteTarget,
}

/// A fingerprint of the base file: the authoritative SHA-256 of its contents,
/// plus `size` / `mtime` / device+inode kept as the spec's fast pre-check.
#[derive(Debug, Clone)]
struct Fingerprint {
    exists: bool,
    len: u64,
    sha256: [u8; 32],
    /// `(dev, ino, mtime_sec, mtime_nsec)` — a cheap pre-check that avoids
    /// re-hashing the destination when nothing about it changed.
    #[cfg(unix)]
    stat: Option<(u64, u64, i64, i64)>,
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

#[cfg(unix)]
fn stat_tuple(path: &Path) -> Option<(u64, u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec()))
}

/// Read `path` and fingerprint it. A missing file fingerprints as the empty
/// document, which is the correct base for creating a new config.
fn fingerprint_path(path: &Path) -> Result<(Vec<u8>, Fingerprint)> {
    refuse_no_home_user_config(path)?;
    match std::fs::read(path) {
        Ok(bytes) => {
            let fp = Fingerprint {
                exists: true,
                len: bytes.len() as u64,
                sha256: sha256(&bytes),
                #[cfg(unix)]
                stat: stat_tuple(path),
            };
            Ok((bytes, fp))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let fp = Fingerprint {
                exists: false,
                len: 0,
                sha256: sha256(&[]),
                #[cfg(unix)]
                stat: None,
            };
            Ok((Vec::new(), fp))
        }
        Err(err) => Err(anyhow::anyhow!(
            "failed to read config '{}': {err}",
            path.display()
        )),
    }
}

/// Whether `bytes` are the content the base fingerprint was taken of.
fn content_matches(bytes: &[u8], base: &Fingerprint) -> bool {
    bytes.len() as u64 == base.len && sha256(bytes) == base.sha256
}

/// Advisory lock on the sidecar `<file>.lock`, so AH's own writers serialize
/// against each other and the compare-and-swap only has to catch writers
/// outside AH (which never take this lock). `flock` on Unix, `LockFileEx` on
/// Windows — both via `fs2`.
struct SidecarLock {
    _file: std::fs::File,
}

impl SidecarLock {
    fn acquire(parent: &Path, resolved: &Path) -> Result<Self> {
        let name = resolved.file_name().and_then(|name| name.to_str()).unwrap_or("config.toml");
        let lock_path = parent.join(format!("{name}.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|err| {
                anyhow::anyhow!(
                    "failed to open config lock '{}': {err}",
                    lock_path.display()
                )
            })?;
        fs2::FileExt::lock_exclusive(&file).map_err(|err| {
            anyhow::anyhow!(
                "failed to lock config lock '{}': {err}",
                lock_path.display()
            )
        })?;
        Ok(Self { _file: file })
    }
}

impl Drop for SidecarLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self._file);
    }
}

/// The result of a successful atomic swap: it tells where the bytes that were
/// in place at the instant of the swap now live, and how to either discard them
/// (the swap was a valid compare-and-swap) or restore them (a conflict).
enum Swapped {
    /// Linux/macOS exchange: `temp` now holds the file that was at the
    /// destination; the destination holds this writer's patched bytes.
    #[cfg(unix)]
    Exchange { temp: PathBuf },
    /// Windows `ReplaceFileW`: the destination holds this writer's bytes and the
    /// replaced file was handed back as `backup`. `temp` was consumed by the
    /// call.
    #[cfg(windows)]
    ReplaceFile { temp: PathBuf, backup: PathBuf },
}

impl Swapped {
    /// The path now holding the bytes that were at the destination.
    fn outgoing(&self) -> &Path {
        match self {
            #[cfg(unix)]
            Swapped::Exchange { temp } => temp,
            #[cfg(windows)]
            Swapped::ReplaceFile { backup, .. } => backup,
        }
    }

    /// Valid compare-and-swap: drop the file we swapped out.
    fn commit(self) {
        match self {
            #[cfg(unix)]
            Swapped::Exchange { temp } => {
                let _ = std::fs::remove_file(&temp);
            }
            #[cfg(windows)]
            Swapped::ReplaceFile { backup, temp } => {
                let _ = std::fs::remove_file(&backup);
                let _ = std::fs::remove_file(&temp);
            }
        }
    }

    /// Conflict: put the other writer's bytes back at `dest`, discarding ours.
    fn restore(self, dest: &Path) -> std::io::Result<()> {
        match self {
            #[cfg(unix)]
            Swapped::Exchange { temp } => {
                // Swap again: dest <- their bytes, temp <- our bytes; drop ours.
                atomic_exchange(&temp, dest)?;
                let _ = std::fs::remove_file(&temp);
                Ok(())
            }
            #[cfg(windows)]
            Swapped::ReplaceFile { backup, temp } => {
                std::fs::rename(&backup, dest)?;
                let _ = std::fs::remove_file(&temp);
                Ok(())
            }
        }
    }
}

/// `true` if the OS error means "this filesystem does not support the atomic
/// swap", which is the cue to fall back to check-then-rename rather than fail.
///
/// For `renameat2(RENAME_EXCHANGE)` with fixed, valid flags, `EINVAL` is the
/// kernel's "this filesystem does not implement the exchange" (alongside
/// `ENOSYS`/`ENOTSUP`); `EXDEV` means the temp landed on a different mount.
fn is_unsupported(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::Unsupported
        || matches!(err.raw_os_error(), Some(e) if UNSUPPORTED_ERRNOS.contains(&e))
}

#[cfg(unix)]
const UNSUPPORTED_ERRNOS: &[i32] = &[
    libc::EINVAL,
    libc::ENOSYS,
    libc::ENOTSUP,
    libc::EOPNOTSUPP,
    libc::EXDEV,
];

#[cfg(not(unix))]
const UNSUPPORTED_ERRNOS: &[i32] = &[];

/// Atomically exchange the files at `a` and `b` (both must exist).
///
/// Linux: `renameat2(RENAME_EXCHANGE)`. macOS: `renamex_np(RENAME_SWAP)`.
/// Other Unix: reports unsupported so the caller falls back.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn atomic_exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let ca = CString::new(a.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let cb = CString::new(b.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;

    // The raw syscall rather than libc's `renameat2()` wrapper: the `libc`
    // crate declares that wrapper for glibc only, so calling it broke the
    // static musl release builds (`cannot find function renameat2`, v0.6.9).
    // glibc's wrapper is this same syscall, so glibc builds are unchanged.
    // https://man7.org/linux/man-pages/man2/rename.2.html
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_SWAP) };

    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// No kernel atomic file swap on this Unix; the caller falls back.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn atomic_exchange(_a: &Path, _b: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Attempt the platform atomic swap of `temp` over `dest`.
///
/// `Ok(Some(_))` — swapped; the handle says where the previous destination
/// bytes are. `Ok(None)` — the filesystem does not support the swap; the caller
/// falls back to check-then-rename. `Err` — a real failure.
#[cfg(unix)]
fn try_atomic_swap(temp: &Path, dest: &Path) -> std::io::Result<Option<Swapped>> {
    match atomic_exchange(temp, dest) {
        Ok(()) => Ok(Some(Swapped::Exchange {
            temp: temp.to_path_buf(),
        })),
        Err(err) if is_unsupported(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn try_atomic_swap(temp: &Path, dest: &Path) -> std::io::Result<Option<Swapped>> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

    let wide =
        |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let backup = dest.with_extension("ah-cas-backup");
    let dest_w = wide(dest);
    let repl_w = wide(temp);
    let backup_w = wide(&backup);

    let ok = unsafe {
        ReplaceFileW(
            dest_w.as_ptr(),
            repl_w.as_ptr(),
            backup_w.as_ptr(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok != 0 {
        Ok(Some(Swapped::ReplaceFile {
            temp: temp.to_path_buf(),
            backup,
        }))
    } else {
        let err = std::io::Error::last_os_error();
        if is_unsupported(&err) {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

/// Write `rendered` to a fresh temp file beside `resolved`, carrying the
/// destination's mode (or the configured new-file mode) onto it. Returns the
/// temp path.
fn write_temp_beside(
    parent: &Path,
    resolved: &Path,
    rendered: &str,
    options: &AtomicWriteOptions,
) -> Result<PathBuf> {
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        resolved.file_name().and_then(|name| name.to_str()).unwrap_or("config.toml"),
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mode = final_mode(existing_mode(resolved), options);
    if let Err(err) = write_temp(&temp, rendered, mode.is_some()) {
        let _ = std::fs::remove_file(&temp);
        return Err(anyhow::anyhow!(
            "failed to write config temp '{}': {err}",
            temp.display()
        ));
    }
    if let Some(mode) = mode {
        if let Err(err) = set_mode(&temp, mode) {
            let _ = std::fs::remove_file(&temp);
            return Err(anyhow::anyhow!(
                "failed to carry the permissions of config '{}' onto its replacement: {err}",
                resolved.display()
            ));
        }
    }
    Ok(temp)
}

/// Commit `patch` onto the configuration file at `path` with compare-and-swap.
///
/// The algorithm is the one in `specs/Configuration.md`: read the base and
/// fingerprint it, write the patched bytes to a temp file, atomically swap it
/// over the destination, then compare the file swapped out against the base. If
/// it matches, the swap was a valid compare-and-swap; if it does not, an
/// external writer raced us — swap their version back, re-read it as the new
/// base, re-apply the same patch, and retry (up to `max_conflicts`). Where the
/// filesystem rejects the swap, fall back to check-then-rename and record it.
///
/// AH's own writers serialize through the advisory sidecar lock, so the only
/// races this has to catch are writers outside AH, which do not take the lock.
pub fn commit_patch_cas(
    path: &Path,
    patch: &dyn Fn(&str) -> Result<String>,
    options: &CasOptions,
) -> Result<CasReport> {
    let prepared = prepare_write_target(path)?;
    let resolved = prepared.resolved.as_path();
    let parent = prepared.parent.as_path();

    let _lock = SidecarLock::acquire(parent, resolved)?;

    let mut conflicts = 0usize;
    loop {
        let (base_bytes, base_fp) = fingerprint_path(resolved)?;
        let base_text = String::from_utf8(base_bytes)
            .map_err(|_| anyhow::anyhow!("config '{}' is not valid UTF-8", resolved.display()))?;
        let rendered = patch(&base_text)?;
        // A `private` write still has to narrow the file's mode, so it publishes
        // even an unchanged document.
        if base_fp.exists && rendered == base_text && !options.atomic.private {
            return Ok(CasReport {
                method: CommitMethod::Unchanged,
                conflicts,
                target: prepared.target,
            });
        }
        let temp = write_temp_beside(parent, resolved, &rendered, &options.atomic)?;
        test_hooks::fire(resolved);

        // The atomic swap needs an existing destination to exchange with; a
        // check-then-rename cleanly creates a missing file too.
        let want_swap = !options.disable_atomic_swap && base_fp.exists;
        let swapped = if want_swap {
            match try_atomic_swap(&temp, resolved) {
                Ok(outcome) => outcome,
                Err(err) => {
                    let _ = std::fs::remove_file(&temp);
                    return Err(anyhow::anyhow!(
                        "failed to swap config '{}' into place: {err}",
                        resolved.display()
                    ));
                }
            }
        } else {
            None
        };

        if let Some(swapped) = swapped {
            // Step 4: compare the file swapped out with the base fingerprint.
            let outgoing = match std::fs::read(swapped.outgoing()) {
                Ok(bytes) => bytes,
                Err(err) => {
                    // Best effort: put things back before reporting.
                    let _ = swapped.restore(resolved);
                    return Err(anyhow::anyhow!(
                        "failed to read swapped-out config '{}': {err}",
                        resolved.display()
                    ));
                }
            };
            if content_matches(&outgoing, &base_fp) {
                swapped.commit();
                sync_parent(parent);
                return Ok(CasReport {
                    method: CommitMethod::AtomicSwap,
                    conflicts,
                    target: prepared.target,
                });
            }
            // Conflict: restore their version, then retry on the new base.
            swapped.restore(resolved).map_err(|err| {
                anyhow::anyhow!(
                    "failed to restore a concurrent writer's config '{}' after a \
                     compare-and-swap conflict: {err}",
                    resolved.display()
                )
            })?;
            sync_parent(parent);
            conflicts += 1;
            if conflicts > options.max_conflicts {
                anyhow::bail!(
                    "config '{}' kept changing under compare-and-swap after \
                     {} conflicts; another writer is updating it continuously",
                    resolved.display(),
                    options.max_conflicts
                );
            }
            continue;
        }

        // Fallback: check-then-rename. Re-verify the fingerprint immediately
        // before the plain rename; this narrows the race but cannot close it.
        let unchanged = fallback_unchanged(resolved, &base_fp)?;
        if unchanged {
            if let Err(err) = std::fs::rename(&temp, resolved) {
                let _ = std::fs::remove_file(&temp);
                return Err(anyhow::anyhow!(
                    "failed to replace config '{}': {err}",
                    resolved.display()
                ));
            }
            sync_parent(parent);
            return Ok(CasReport {
                method: CommitMethod::CheckThenRename,
                conflicts,
                target: prepared.target,
            });
        }
        let _ = std::fs::remove_file(&temp);
        conflicts += 1;
        if conflicts > options.max_conflicts {
            anyhow::bail!(
                "config '{}' kept changing under compare-and-swap after \
                 {} conflicts; another writer is updating it continuously",
                resolved.display(),
                options.max_conflicts
            );
        }
    }
}

/// Whether the destination is still the base, for the check-then-rename
/// fallback: the device/inode/size/mtime pre-check short-circuits an unchanged
/// file, and the SHA-256 of the current contents is the authority otherwise.
fn fallback_unchanged(resolved: &Path, base: &Fingerprint) -> Result<bool> {
    if !base.exists {
        // Creating a new file: "unchanged" means still absent.
        return Ok(!resolved.exists());
    }
    #[cfg(unix)]
    if let (Some(base_stat), Some(now_stat)) = (base.stat, stat_tuple(resolved)) {
        if base_stat == now_stat {
            return Ok(true);
        }
    }
    let (now_bytes, _) = fingerprint_path(resolved)?;
    Ok(content_matches(&now_bytes, base))
}

/// Best-effort directory `fsync` so a rename/swap is durable.
fn sync_parent(parent: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = parent;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).expect("read")
    }

    fn temp_files_in(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    /// A plain (non-symlink) path keeps the historical behaviour: created when
    /// missing, replaced in place, no temp files left behind.
    #[test]
    #[serial_test::parallel(env)]
    fn plain_path_is_created_and_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");
        write_text_atomically(&path, "a = 1\n").expect("create");
        assert_eq!(read(&path), "a = 1\n");
        write_text_atomically(&path, "a = 2\n").expect("replace");
        assert_eq!(read(&path), "a = 2\n");
        assert!(!std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        let target = resolve_write_target(&path).expect("resolve");
        assert!(!target.via_symlink);
        assert_eq!(target.resolved, path);
        assert!(temp_files_in(path.parent().unwrap()).is_empty());
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode_of(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    fn is_symlink(path: &Path) -> bool {
        std::fs::symlink_metadata(path).unwrap().file_type().is_symlink()
    }

    /// THE bug: a write through `~/.config/agent-harbor/config.toml ->
    /// ~/dotfiles/.../config.toml` must update the dotfiles file and keep the
    /// link, not replace the link with a regular file.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn write_through_symlink_updates_target_and_keeps_link() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source_dir = dir.path().join("dotfiles");
        std::fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("config.toml");
        std::fs::write(&source, "old = true\n").unwrap();
        set_mode_of(&source, 0o640);
        let link_dir = dir.path().join("home").join(".config").join("agent-harbor");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("config.toml");
        std::os::unix::fs::symlink(&source, &link).unwrap();

        write_config_key(&link, "ui", toml::Value::String("tui".into())).expect("write");

        assert!(is_symlink(&link), "the link must survive the write");
        assert_eq!(std::fs::read_link(&link).unwrap(), source);
        let content = read(&source);
        assert!(content.contains("old = true") && content.contains("ui = \"tui\""));
        assert_eq!(
            mode_of(&source),
            0o640,
            "the target's mode must be preserved"
        );
        assert!(temp_files_in(&link_dir).is_empty());
        assert!(temp_files_in(&source_dir).is_empty());
    }

    /// The Home Manager shape: link -> intermediate link -> (relative) writable
    /// file. Every hop stays a link; the final file is updated.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn write_through_two_level_chain_with_relative_hop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let source = repo.join("config.toml");
        std::fs::write(&source, "a = 1\n").unwrap();
        let middle_dir = dir.path().join("hm-files");
        std::fs::create_dir_all(&middle_dir).unwrap();
        let middle = middle_dir.join("config.toml");
        std::os::unix::fs::symlink("../repo/config.toml", &middle).unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&middle, &link).unwrap();

        let target = resolve_write_target(&link).expect("resolve");
        assert!(target.via_symlink);
        assert_eq!(target.resolved, source.canonicalize().unwrap());

        write_text_atomically(&link, "a = 2\n").expect("write");
        assert!(is_symlink(&link) && is_symlink(&middle));
        assert_eq!(read(&source), "a = 2\n");
    }

    /// A link whose target file is read-only fails with an error naming both
    /// paths, and neither the link nor the target changes.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn read_only_target_errors_and_leaves_link_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        let source = store.join("config.toml");
        std::fs::write(&source, "a = 1\n").unwrap();
        set_mode_of(&source, 0o444);
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&source, &link).unwrap();

        let err = write_text_atomically(&link, "a = 2\n").expect_err("read-only target");
        let message = format!("{err:#}");
        assert!(message.contains("managed symlink"), "{message}");
        assert!(message.contains(&link.display().to_string()), "{message}");
        assert!(
            message.contains(&store.canonicalize().unwrap().display().to_string()),
            "{message}"
        );
        assert!(is_symlink(&link));
        assert_eq!(read(&source), "a = 1\n");
        assert_eq!(mode_of(&source), 0o444);
    }

    /// A writable file in a read-only directory (the directory refuses the
    /// temporary file) fails the same way and leaves the link alone.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn read_only_target_directory_errors_and_leaves_link_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        let source = store.join("config.toml");
        std::fs::write(&source, "a = 1\n").unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&source, &link).unwrap();

        set_mode_of(&store, 0o555);
        let probe_denied = std::fs::write(store.join("probe"), "").is_err();
        let result = write_text_atomically(&link, "a = 2\n");
        set_mode_of(&store, 0o755);
        if !probe_denied {
            // Running as root: directory permissions are not enforced, so the
            // scenario cannot be constructed.
            return;
        }
        let message = format!("{:#}", result.expect_err("read-only directory"));
        assert!(message.contains("managed symlink"), "{message}");
        assert!(message.contains("Edit the source"), "{message}");
        assert!(is_symlink(&link));
        assert_eq!(read(&source), "a = 1\n");
    }

    /// A link into `/nix/store` is refused before anything is attempted.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn nix_store_target_is_refused_with_actionable_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let link = dir.path().join("config.toml");
        let store_target =
            "/nix/store/00000000000000000000000000000000-home-manager-files/config.toml";
        std::os::unix::fs::symlink(store_target, &link).unwrap();
        let message = format!("{:#}", write_text_atomically(&link, "a = 1\n").unwrap_err());
        assert!(message.contains(store_target), "{message}");
        assert!(message.contains("Edit the source"), "{message}");
        assert!(is_symlink(&link));
    }

    /// `private` narrows an existing file to owner-only; without it an
    /// existing file's mode is never changed, and `new_file_mode` applies
    /// only to files that do not exist yet.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn modes_are_preserved_and_narrowed_only_on_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let opts = AtomicWriteOptions {
            new_file_mode: Some(0o600),
            private: false,
        };
        write_text_atomically_with(&path, "a = 1\n", &opts).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        set_mode_of(&path, 0o644);
        write_text_atomically_with(&path, "a = 2\n", &opts).unwrap();
        assert_eq!(mode_of(&path), 0o644, "an existing file keeps its mode");
        let private = AtomicWriteOptions {
            new_file_mode: None,
            private: true,
        };
        write_text_atomically_with(&path, "a = 3\n", &private).unwrap();
        assert_eq!(mode_of(&path), 0o600, "private strips group/other bits");
    }

    /// A symlink chain that loops is reported, not followed forever.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn symlink_loop_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.toml");
        let b = dir.path().join("b.toml");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let message = format!("{:#}", write_text_atomically(&a, "x = 1\n").unwrap_err());
        assert!(message.contains("loop"), "{message}");
        assert!(is_symlink(&a) && is_symlink(&b));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn managed_path_detects_file_and_folded_directory_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("config.toml"), "").unwrap();
        assert!(!is_managed_path(&real.join("config.toml")));
        let file_link = dir.path().join("file-link.toml");
        std::os::unix::fs::symlink(real.join("config.toml"), &file_link).unwrap();
        assert!(is_managed_path(&file_link));
        let folded = dir.path().join("folded");
        std::os::unix::fs::symlink(&real, &folded).unwrap();
        assert!(is_managed_path(&folded.join("config.toml")));
    }

    // ----- Compare-and-swap commit (M16 / Configuration.md) -----

    /// A write that races an external edit swaps back, re-applies the patch on
    /// the new base, and keeps **both** changes.
    ///
    /// The race is made deterministic by having this writer's patch commit the
    /// external writer's change on its very first evaluation — i.e. in the
    /// window between the base read and the swap — so the swapped-out file no
    /// longer matches the base and a conflict is forced exactly once.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_cas_detects_concurrent_writer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();

        let calls = std::cell::Cell::new(0usize);
        let patch = |base: &str| -> Result<String> {
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 {
                // An external writer commits between our base read and the swap.
                std::fs::write(&path, "a = 1\ntheirs = true\n").unwrap();
            }
            apply_dotted_patch(
                base,
                "ours",
                &toml::Value::Boolean(true),
                Path::new("config.toml"),
            )
        };

        let report = commit_patch_cas(&path, &patch, &CasOptions::default()).expect("cas write");

        assert_eq!(report.method, CommitMethod::AtomicSwap);
        assert_eq!(
            report.conflicts, 1,
            "exactly one external writer was caught"
        );

        let text = read(&path);
        let doc: toml::Value = text.parse().expect("final config parses");
        assert_eq!(
            doc.get("a").and_then(toml::Value::as_integer),
            Some(1),
            "{text}"
        );
        assert_eq!(
            doc.get("theirs").and_then(toml::Value::as_bool),
            Some(true),
            "the concurrent writer's change must survive: {text}"
        );
        assert_eq!(
            doc.get("ours").and_then(toml::Value::as_bool),
            Some(true),
            "this writer's patch must be re-applied on the new base: {text}"
        );
        assert!(
            temp_files_in(dir.path()).is_empty(),
            "no temp files left behind"
        );
    }

    /// Where the filesystem does not offer an atomic swap, the writer falls back
    /// to check-then-rename and records that it did.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_cas_fallback_without_exchange() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();

        // `disable_atomic_swap` stands in for a filesystem that rejects
        // RENAME_EXCHANGE, driving the exact fallback path.
        let options = CasOptions {
            disable_atomic_swap: true,
            ..CasOptions::default()
        };
        let patch = |base: &str| -> Result<String> {
            apply_dotted_patch(
                base,
                "ours",
                &toml::Value::Boolean(true),
                Path::new("config.toml"),
            )
        };

        let report = commit_patch_cas(&path, &patch, &options).expect("cas fallback write");

        assert_eq!(
            report.method,
            CommitMethod::CheckThenRename,
            "the fallback method must be recorded"
        );
        assert_eq!(report.conflicts, 0);

        let text = read(&path);
        let doc: toml::Value = text.parse().expect("final config parses");
        assert_eq!(
            doc.get("a").and_then(toml::Value::as_integer),
            Some(1),
            "{text}"
        );
        assert_eq!(
            doc.get("ours").and_then(toml::Value::as_bool),
            Some(true),
            "{text}"
        );
        assert!(
            temp_files_in(dir.path()).is_empty(),
            "no temp files left behind"
        );
    }

    /// A commented file every format-preservation test patches.
    const COMMENTED: &str = "# Agent Harbor user configuration\n\
        # (kept in a dotfiles repository)\n\
        \n\
        remote-server = \"https://hub.example.test\" # the team hub\n\
        \n\
        # Daemon settings\n\
        [daemon]\n\
        # leave this on\n\
        autostart = true\n\
        \n\
        [servers.dev]\n\
        url = \"https://dev.example.test\"\n";

    fn assert_commented_kept(text: &str) {
        for line in [
            "# Agent Harbor user configuration",
            "# (kept in a dotfiles repository)",
            "# the team hub",
            "# Daemon settings",
            "# leave this on",
            "url = \"https://dev.example.test\"",
        ] {
            assert!(text.contains(line), "lost `{line}`:\n{text}");
        }
    }

    /// Self-Hosted-Fleet M9: a patch write keeps every comment and the keys it
    /// does not touch, and keeps the comments on the key it replaces.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_patch_write_preserves_comments_and_unrelated_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, COMMENTED).unwrap();

        write_config_key(
            &path,
            "daemon.accept-remote-tasks",
            toml::Value::Boolean(true),
        )
        .expect("set a new key");
        write_config_key(&path, "daemon.autostart", toml::Value::Boolean(false))
            .expect("replace an existing key");
        write_config_key(
            &path,
            "remote-server",
            toml::Value::String("https://other.example.test".into()),
        )
        .expect("replace a commented root key");

        let text = read(&path);
        assert_commented_kept(&text);
        assert!(text.contains("autostart = false"), "{text}");
        assert!(text.contains("accept-remote-tasks = true"), "{text}");
        assert!(
            text.contains("remote-server = \"https://other.example.test\" # the team hub"),
            "the trailing comment stays on the replaced key:\n{text}"
        );
        let doc: toml::Value = text.parse().expect("parses");
        assert_eq!(
            doc["servers"]["dev"]["url"].as_str(),
            Some("https://dev.example.test")
        );

        let report = remove_config_key_cas(&path, "daemon.autostart", &CasOptions::default())
            .expect("remove");
        assert_eq!(report.conflicts, 0);
        let text = read(&path);
        assert!(!text.contains("autostart ="), "{text}");
        assert!(text.contains("accept-remote-tasks = true"), "{text}");
        assert!(
            text.contains("# the team hub") && text.contains("[servers.dev]"),
            "{text}"
        );

        let missing = remove_config_key_cas(&path, "daemon.autostart", &CasOptions::default())
            .unwrap_err()
            .to_string();
        assert!(missing.contains("not found"), "{missing}");
        assert!(temp_files_in(dir.path()).is_empty());
    }

    /// Every TOML value type converts into the document model and reads back
    /// equal; new nested tables do not emit empty headers; an inline table on
    /// the way keeps its children inline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_patch_value_types_and_nesting() {
        let mut document =
            parse_config_document("inline = { a = 1 }\n", Path::new("c.toml")).expect("parse");
        let table: toml::Value = toml::from_str(
            "s = \"x\"\ni = 3\nf = 1.5\nb = true\nd = 2026-10-23T10:00:00Z\n\
             arr = [1, 2]\nnested = { k = \"v\" }\n",
        )
        .unwrap();
        for (key, value) in table.as_table().unwrap() {
            set_dotted_item(&mut document, &format!("deep.er.{key}"), value).unwrap();
        }
        set_dotted_item(&mut document, "inline.b", &toml::Value::Integer(2)).unwrap();
        set_dotted_item(&mut document, "inline.c.d", &toml::Value::Integer(4)).unwrap();
        let text = document.to_string();
        assert!(!text.contains("[deep]\n"), "no empty parent header: {text}");
        let back: toml::Value = text.parse().expect("renders valid TOML");
        assert_eq!(back["deep"]["er"], table, "{text}");
        assert!(
            text.contains("inline = { a = 1"),
            "inline stays inline: {text}"
        );
        assert_eq!(back["inline"]["c"]["d"].as_integer(), Some(4), "{text}");
        assert!(dotted_segments("a..b").is_err());
        assert!(!remove_dotted_item(&mut document, "deep.nope.x").unwrap());
        assert!(remove_dotted_item(&mut document, "deep.er.s").unwrap());
    }

    /// A parse error never quotes the file: a value may be a secret.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_parse_error_does_not_echo_the_source() {
        let error = parse_config_document(
            "api_key = \"sk-INVENTED-SECRET-0001\"\nbroken = [\n",
            Path::new("c.toml"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("c.toml") && error.contains("invalid TOML"),
            "{error}"
        );
        assert!(!error.contains("INVENTED-SECRET"), "{error}");
    }

    /// The race-window seam: an external edit made between staging and publish
    /// is detected, kept, and this writer's patch re-applied on top, with the
    /// file's comments intact. This is the seam the per-writer tests of the CLI,
    /// TUI and extension writers use.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_cas_hook_external_edit_is_kept_with_comments() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, COMMENTED).unwrap();

        let report = test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# added in an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || {
                write_config_key_cas(
                    &path,
                    "daemon.accept-remote-tasks",
                    toml::Value::Boolean(true),
                    &CasOptions::default(),
                )
            },
        )
        .expect("cas write");
        assert_eq!(report.conflicts, 1, "the external edit was caught once");
        let text = read(&path);
        assert_commented_kept(&text);
        assert!(
            text.contains("# added in an editor") && text.contains("theirs = true"),
            "{text}"
        );
        assert!(text.contains("accept-remote-tasks = true"), "{text}");
        assert!(temp_files_in(dir.path()).is_empty());
    }

    /// A write to the user configuration file of a process with no home
    /// directory fails, with words that say no home directory is known.
    #[test]
    #[serial_test::serial(env)]
    fn a_write_without_a_home_says_no_home_directory_is_known() {
        let _env = crate::test_env::EnvSnapshot::take();
        for name in [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "APPDATA",
            "AH_HOME",
            "AH_USER_CONFIG_LOCATION",
        ] {
            std::env::remove_var(name);
        }
        let root = tempfile::tempdir().expect("tempdir");
        let user = crate::paths::resolve_user_config_path(&root.path().join("system.toml"));
        let error = write_config_key(&user, "ui", toml::Value::String("tui".into()))
            .expect_err("a write without a home fails");
        assert_eq!(
            error.to_string(),
            crate::paths::NO_HOME_WRITE_REFUSAL,
            "a write without a home says no home directory is known"
        );
    }
}
