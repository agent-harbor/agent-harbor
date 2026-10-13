// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writing single keys into a configuration file.
//!
//! Shared by `ah config set`, the resident-mode commands and the background
//! process (`ah-background`), which records the always-on voice toggle from
//! its tray menu.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Persist one dotted key into a TOML config file, leaving every other key
/// alone.
///
/// Typed rather than string-only, because a boolean key written as the string
/// `"true"` reads back as a non-boolean and every consumer that pointer-reads it
/// falls through to its default — a setting that reports success and does
/// nothing. `ah server remote-tasks` writes `daemon.accept-remote-tasks` through
/// here for exactly that reason.
///
/// The write is atomic (temp file in the same directory, then rename), so an
/// interrupted run cannot leave the user with a truncated config. Replacing a
/// file by rename replaces its metadata too, so an existing file's mode is
/// carried onto the replacement: an operator who tightened `config.toml` to
/// `0600` must not have `ah config set` silently widen it back to the umask
/// default.
pub fn write_config_key(path: &Path, key: &str, value: toml::Value) -> Result<()> {
    let mut document = if path.exists() {
        let content = std::fs::read_to_string(path)
            .map_err(|err| anyhow::anyhow!("failed to read config '{}': {err}", path.display()))?;
        if content.trim().is_empty() {
            toml::Value::Table(Default::default())
        } else {
            content.parse::<toml::Value>().map_err(|err| {
                anyhow::anyhow!("failed to parse config '{}': {err}", path.display())
            })?
        }
    } else {
        toml::Value::Table(Default::default())
    };

    insert_toml_dotted(&mut document, key, value)?;
    let rendered = toml::to_string_pretty(&document)
        .map_err(|err| anyhow::anyhow!("failed to serialize config '{}': {err}", path.display()))?;
    write_text_atomically(path, &rendered)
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
    let target = resolve_write_target(path)?;
    let resolved = target.resolved.as_path();

    if target.via_symlink {
        if resolved.starts_with("/nix/store") {
            return Err(managed_symlink_error(
                &target,
                &"the Nix store is immutable",
            ));
        }
        if let Ok(meta) = std::fs::metadata(resolved) {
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

    let current_mode = existing_mode(resolved);
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        resolved.file_name().and_then(|name| name.to_str()).unwrap_or("config.toml"),
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));

    let fail = |err: &dyn std::fmt::Display, what: &str| -> anyhow::Error {
        if target.via_symlink {
            managed_symlink_error(&target, &format_args!("{what}: {err}"))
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
    if let Ok(dir) = std::fs::File::open(&parent) {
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
}
