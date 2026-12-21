// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session values **merged into a settings file of an Agent Harbor-managed
//! home**, and removed again key by key at teardown
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Delivery of
//! session settings; the README's delivery rule 2).
//!
//! Some agents read a setting only from a file in their home that is not
//! Agent Harbor's alone: the launcher rewrites it at every launch (Copilot
//! `~/.copilot/config.json`, Grok `$GROK_HOME/config.toml`, Qwen
//! `~/.qwen/settings.json`), or the agent writes its own state into it
//! (Cursor CLI `~/.cursor/cli-config.json`, Copilot's login). Such a file is
//! never created or replaced whole. Instead:
//!
//! - delivery records, before the agent starts, the value each session key
//!   has in the file (or that it is absent) — [`KeyedFile::deliver`];
//! - the session's values reach the file either through the launcher's own
//!   rewrite ([`LAUNCHER_SETTINGS_FLAG`], merged over the launcher's keys by
//!   [`merge_launcher_settings`]) or, for a file no launcher writes, by
//!   delivery itself;
//! - teardown puts back exactly those keys — the recorded value, or no key —
//!   and keeps every other key, whoever wrote it ([`KeyedRestore::restore`]).
//!
//! Only a managed home is ever written this way; the user's own home is not.
//!
//! A file whose table holds **whole entries** ([`KeyedMerge::WholeEntries`]:
//! Cursor's `~/.cursor/mcp.json`, one MCP server per name under
//! `mcpServers`) is merged entry by entry instead. A managed home
//! is shared by every session of its agent, so an entry of a name the file
//! already has belongs to another session or to the user: it is left exactly
//! as it is, never merged into, and delivery refuses it
//! ([`DeliveryError::EntryOccupied`]; the planner reports it
//! `location-occupied` first, [`entry_names`]). An entry delivery adds is
//! written whole, and teardown removes only the entries this session wrote,
//! each only while it is still exactly what delivery wrote; one changed
//! since is left and reported ([`DeliveryError::EntriesChanged`]).
//!
//! Delivery's merge into a file it writes itself, and teardown's restore of
//! a file, hold an exclusive lock on the directory the file is in from the
//! read to the replace ([`Dir::lock`], at most [`EXCLUDE_LOCK_WAIT`], as for
//! the repository's `info/exclude`), so sessions that start or end together
//! keep each other's values. Only these two take the lock: a file
//! a launcher rewrites is only read at delivery, and the launcher's own
//! rewrite takes no lock. The lock is a `flock(2)` and is taken on Unix
//! only; elsewhere [`Dir::lock`] takes none and returns at once.
//!
//! Every read, write, directory creation and removal of the merge, at
//! delivery and at teardown, reaches the file from the managed home one
//! directory at a time without entering a symbolic link
//! ([`super::beneath`], SEC-899): a directory on the way, or the file
//! itself, that is a link is refused and left where it is, and so is a home
//! that is no longer the directory planned for. An existing file is read
//! through a descriptor opened without following a link and replaced as a
//! whole, keeping its read, write and execute bits ([`Dir::replace`]); one
//! with more than one hard link, one that is not a regular file and one
//! the current user does not own are neither rewritten nor removed. A
//! missing one is created exclusively.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::beneath::{Dir, ExistingFile, FileIdentity, Root};
use super::delivery::{DeliveryError, EXCLUDE_LOCK_WAIT, io_error};

/// The marker argument that hands a launcher the session's values for the
/// settings file it rewrites. Launchers remove it (and its value) from the
/// agent-config arguments before building the agent's command line, so the
/// agent never sees it.
pub const LAUNCHER_SETTINGS_FLAG: &str = "--ah-agent-config-native-settings";

/// A settings file's syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyedFormat {
    /// JSON (an object at the top).
    Json,
    /// TOML (a table at the top).
    Toml,
}

/// How a [`KeyedFile`]'s values are merged into the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum KeyedMerge {
    /// Each leaf of the values is one key: it is set over the file's own
    /// value, and that value (or its absence) is put back at teardown.
    #[default]
    Keys,
    /// Each key of the table at this path of the values (`["mcpServers"]`)
    /// is one whole entry. An entry is written whole, and only where the
    /// file has no entry of that name ([`DeliveryError::EntryOccupied`]
    /// otherwise); teardown removes it only while it is still exactly what
    /// delivery wrote. Only a file delivery writes itself
    /// ([`KeyedFile::write`]) takes whole entries.
    WholeEntries(Vec<String>),
}

/// Session values for one file of a managed home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedFile {
    /// The managed home the file belongs to; [`Self::path`] must stay inside
    /// it without passing through a symbolic link ([`unsafe_location`] when
    /// planned, [`super::beneath`] from the planned home whenever the file is
    /// read or written).
    pub home: PathBuf,
    /// The file.
    pub path: PathBuf,
    /// Its syntax.
    pub format: KeyedFormat,
    /// The session's values, as a JSON object (each leaf is one key).
    pub values: Value,
    /// Whether delivery writes the values itself (`true`) or the launcher's
    /// rewrite does (`false`, via [`LAUNCHER_SETTINGS_FLAG`]).
    pub write: bool,
    /// Key by key, or whole entries.
    pub merge: KeyedMerge,
}

/// Each session key (its path in the document) and its value before the
/// session (`None`: absent).
type Originals = Vec<(Vec<String>, Option<Value>)>;

/// What teardown puts back in one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedRestore {
    /// The managed home as delivery reached it.
    home: Root,
    path: PathBuf,
    format: KeyedFormat,
    /// Each session key and its value before the session (`None`: absent).
    originals: Originals,
    /// Tables the session's keys created, deepest last.
    created_parents: Vec<Vec<String>>,
    /// Whether delivery created the file.
    created_file: bool,
    /// The file's identity when delivery created it ([`FileIdentity::of`];
    /// `None` when it did not create it, or its descriptor could not be
    /// examined).
    created_identity: Option<FileIdentity>,
    /// The whole entries delivery wrote ([`KeyedMerge::WholeEntries`]);
    /// `None` for a key-by-key merge.
    entries: Option<WrittenEntries>,
}

/// The whole entries one delivery wrote into a file's table, each with its
/// content as delivery wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WrittenEntries {
    /// The table's path in the document.
    table: Vec<String>,
    /// Each entry's name and its content ([`entry_bytes`]).
    written: Vec<(String, Vec<u8>)>,
}

/// Why `path` is not a safe place to merge into inside the managed home
/// `home`, or `None` when it is: it must lie lexically under `home` with only
/// ordinary components (no `..`, no root or prefix), and no component that
/// exists may be a symbolic link.
///
/// This is the planner's report only (`location-unsafe`; planning reads and
/// never writes). It is not what keeps delivery and teardown inside the
/// home: they reach the file through [`super::beneath`], which makes the
/// same checks again at every step it takes (SEC-899).
pub fn unsafe_location(home: &Path, path: &Path) -> Option<PathBuf> {
    let Ok(relative) = path.strip_prefix(home) else {
        return Some(path.to_path_buf());
    };
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Some(path.to_path_buf());
    }
    let mut cursor = home.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        match cursor.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => return Some(cursor),
            Ok(_) => {}
            // Nothing below a missing component exists either.
            Err(_) => break,
        }
    }
    None
}

/// The leaf paths of a JSON object (an array is a leaf).
pub fn leaves(value: &Value) -> Vec<Vec<String>> {
    fn walk(value: &Value, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                for (key, child) in map {
                    prefix.push(key.clone());
                    walk(child, prefix, out);
                    prefix.pop();
                }
            }
            _ if !prefix.is_empty() => out.push(prefix.clone()),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut Vec::new(), &mut out);
    out
}

fn get<'a>(document: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(document, |cursor, key| cursor.get(key))
}

fn get_mut<'a>(document: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(document, |cursor, key| cursor.get_mut(key))
}

fn set(document: &mut Value, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut cursor = document;
    for key in parents {
        if !cursor.is_object() {
            *cursor = Value::Object(Map::new());
        }
        cursor = cursor
            .as_object_mut()
            .expect("made an object above")
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if !cursor.is_object() {
        *cursor = Value::Object(Map::new());
    }
    cursor
        .as_object_mut()
        .expect("made an object above")
        .insert(last.clone(), value);
}

fn remove(document: &mut Value, path: &[String]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut cursor = document;
    for key in parents {
        match cursor.get_mut(key) {
            Some(next) => cursor = next,
            None => return,
        }
    }
    if let Some(map) = cursor.as_object_mut() {
        map.remove(last);
    }
}

/// An entry's content as teardown compares it with what delivery wrote: its
/// compact JSON rendering, which the same value always renders to.
fn entry_bytes(entry: &Value) -> Vec<u8> {
    serde_json::to_vec(entry).unwrap_or_default()
}

/// The names of the entries the table at `table` holds in `path` now, read
/// from the managed home `home` without following a symbolic link
/// ([`super::beneath`]); empty when the file or the table is absent. `None`
/// when the file cannot be read or parsed, or the table is not a table:
/// delivery then refuses the file and says why.
///
/// For the planner, which reports an entry the file already has
/// `location-occupied`. Delivery checks again under the
/// directory's lock and refuses an entry that is there by then.
pub fn entry_names(
    home: &Path,
    path: &Path,
    format: KeyedFormat,
    table: &[String],
) -> Option<BTreeSet<String>> {
    let Some((dir, name)) = Dir::existing_parent_of(&Root::planned(home), path).ok()? else {
        return Some(BTreeSet::new());
    };
    let Some(mut file) = dir.open_existing_read_only(&name).ok()? else {
        return Some(BTreeSet::new());
    };
    let existing = read_all(path, &mut file).ok()?;
    let document = parse_bytes(path, &existing.contents, format).ok()?;
    match get(&document, table) {
        None => Some(BTreeSet::new()),
        Some(Value::Object(entries)) => Some(entries.keys().cloned().collect()),
        Some(_) => None,
    }
}

/// `extra` over `base`: objects merge key by key and `extra`'s other values
/// replace `base`'s (the session's values win over the launcher's defaults).
pub fn merge_over(base: &mut Value, extra: Value) {
    match (base, extra) {
        (Value::Object(base), Value::Object(extra)) => {
            for (key, value) in extra {
                match base.get_mut(&key) {
                    Some(existing) => merge_over(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, extra) => *base = extra,
    }
}

/// Parse a settings file's text as a JSON value.
pub fn parse(text: &str, format: KeyedFormat) -> Result<Value, String> {
    match format {
        KeyedFormat::Json if text.trim().is_empty() => Ok(Value::Object(Map::new())),
        KeyedFormat::Json => serde_json::from_str::<Value>(text)
            .map_err(|error| error.to_string())
            .and_then(|value| {
                value
                    .is_object()
                    .then_some(value)
                    .ok_or_else(|| "the top level is not an object".to_string())
            }),
        KeyedFormat::Toml => toml::from_str::<toml::Table>(text)
            .map_err(|error| error.to_string())
            .and_then(|table| serde_json::to_value(table).map_err(|error| error.to_string())),
    }
}

/// Render a JSON object in the file's syntax.
pub fn render(value: &Value, format: KeyedFormat) -> Result<String, String> {
    match format {
        KeyedFormat::Json => serde_json::to_string_pretty(value).map_err(|error| error.to_string()),
        KeyedFormat::Toml => toml::Value::try_from(value)
            .map_err(|error| error.to_string())
            .and_then(|value| match value {
                toml::Value::Table(table) => {
                    toml::to_string_pretty(&table).map_err(|error| error.to_string())
                }
                _ => Err("the top level is not a table".to_string()),
            }),
    }
}

/// Split the agent-config arguments into the session's values for a
/// launcher-rewritten file (the documents after [`LAUNCHER_SETTINGS_FLAG`],
/// merged in order) and the arguments for the agent.
pub fn split_launcher_settings(args: &[String]) -> (Option<Value>, Vec<String>) {
    let mut settings: Option<Value> = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        if args[index] == LAUNCHER_SETTINGS_FLAG {
            if let Some(document) = args
                .get(index + 1)
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .filter(Value::is_object)
            {
                match &mut settings {
                    Some(existing) => merge_over(existing, document),
                    None => settings = Some(document),
                }
            }
            index += 2;
            continue;
        }
        rest.push(args[index].clone());
        index += 1;
    }
    (settings, rest)
}

/// For a launcher's rewrite of its settings file: merge the session's
/// values (from the agent-config arguments) over `document`, the launcher's
/// own rewrite. Returns the arguments that remain for the agent.
pub fn merge_launcher_settings(document: &mut Value, agent_config_args: &[String]) -> Vec<String> {
    let (settings, rest) = split_launcher_settings(agent_config_args);
    if let Some(settings) = settings {
        merge_over(document, settings);
    }
    rest
}

fn parse_error(path: &Path, problem: String) -> DeliveryError {
    DeliveryError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, problem),
    }
}

/// The document in `contents`, the bytes of `path`.
fn parse_bytes(path: &Path, contents: &[u8], format: KeyedFormat) -> Result<Value, DeliveryError> {
    let text =
        std::str::from_utf8(contents).map_err(|error| parse_error(path, error.to_string()))?;
    parse(text, format).map_err(|problem| parse_error(path, problem))
}

/// `value` in the file's syntax, as bytes for `path`.
fn render_bytes(path: &Path, value: &Value, format: KeyedFormat) -> Result<Vec<u8>, DeliveryError> {
    render(value, format)
        .map(String::into_bytes)
        .map_err(|problem| parse_error(path, problem))
}

impl KeyedFile {
    /// Record each session key's current value and, for a file no launcher
    /// writes, merge the values in (creating the file and its directory when
    /// absent; `created_dirs` gets each directory created). The file is
    /// reached from `home`, the managed home as the plan recorded it (it
    /// must be [`Self::home`]), without entering a symbolic link; an
    /// existing file is read through a descriptor and replaced as a whole.
    /// A file delivery writes is read and replaced while delivery holds the
    /// lock of its directory, on Unix ([`Dir::lock`]; [`DeliveryError::Busy`]
    /// after [`EXCLUDE_LOCK_WAIT`]).
    ///
    /// With [`KeyedMerge::WholeEntries`], an entry of a name the file
    /// already has is refused ([`DeliveryError::EntryOccupied`]) and the
    /// file is left as it is: nothing is merged into an existing entry.
    pub fn deliver(
        &self,
        home: &Root,
        created_dirs: &mut Vec<PathBuf>,
    ) -> Result<KeyedRestore, DeliveryError> {
        if home.path() != self.home {
            return Err(DeliveryError::NotPlannedRoot {
                path: self.home.clone(),
            });
        }
        if !self.write {
            return self.record_for_launcher(home);
        }
        // The directory, created with its missing ancestors, is locked from
        // the read to the replace: another session's change of the file is
        // wholly before this one or wholly after it.
        let (dir, name) = Dir::parent_of(home, &self.path, Some(created_dirs))?;
        let _locked = dir.lock(EXCLUDE_LOCK_WAIT)?;
        let existing = dir.read_for_rewrite(&name)?;
        let mut document = match &existing {
            Some(existing) => parse_bytes(&self.path, &existing.contents, self.format)?,
            None => Value::Object(Map::new()),
        };
        let mut restore = KeyedRestore {
            home: home.clone(),
            path: self.path.clone(),
            format: self.format,
            originals: Vec::new(),
            created_parents: Vec::new(),
            created_file: existing.is_none(),
            created_identity: None,
            entries: None,
        };
        match &self.merge {
            KeyedMerge::Keys => {
                (restore.originals, restore.created_parents) = self.originals(&document);
                merge_over(&mut document, self.values.clone());
            }
            KeyedMerge::WholeEntries(table) => {
                restore.created_parents = missing_tables(&document, table);
                restore.entries = Some(self.add_entries(&mut document, table)?);
            }
        }
        let bytes = render_bytes(&self.path, &document, self.format)?;
        match existing {
            Some(existing) => dir.replace(&name, &bytes, &existing.permissions)?,
            // Absent: created exclusively, never through a link.
            None => {
                let mut file = dir.create_file(&name)?;
                restore.created_identity = FileIdentity::of(&file, &self.path).ok();
                file.write_all(&bytes).map_err(io_error(&self.path))?;
            }
        }
        Ok(restore)
    }

    /// For a file the launcher rewrites: only record each session key's
    /// value in the file as it is now (or that it is absent). Whole entries
    /// are written only into a file delivery writes itself.
    fn record_for_launcher(&self, home: &Root) -> Result<KeyedRestore, DeliveryError> {
        if let KeyedMerge::WholeEntries(_) = self.merge {
            return Err(parse_error(
                &self.path,
                "whole entries are written only into a file delivery writes itself".to_string(),
            ));
        }
        let mut document = None;
        if let Some((dir, name)) = Dir::existing_parent_of(home, &self.path)? {
            if let Some(mut file) = dir.open_existing_read_only(&name)? {
                let existing = read_all(&self.path, &mut file)?;
                document = Some(parse_bytes(&self.path, &existing.contents, self.format)?);
            }
        }
        let (originals, created_parents) =
            self.originals(&document.unwrap_or_else(|| Value::Object(Map::new())));
        Ok(KeyedRestore {
            home: home.clone(),
            path: self.path.clone(),
            format: self.format,
            originals,
            created_parents,
            created_file: false,
            created_identity: None,
            entries: None,
        })
    }

    /// Each session key and its value in `document` (`None`: absent), and
    /// the tables the session's keys create there, shallowest first.
    fn originals(&self, document: &Value) -> (Originals, Vec<Vec<String>>) {
        let mut originals = Vec::new();
        let mut created_parents: Vec<Vec<String>> = Vec::new();
        for leaf in leaves(&self.values) {
            for depth in 1..leaf.len() {
                let parent = leaf[..depth].to_vec();
                if get(document, &parent).is_none() && !created_parents.contains(&parent) {
                    created_parents.push(parent);
                }
            }
            originals.push((leaf.clone(), get(document, &leaf).cloned()));
        }
        created_parents.sort_by_key(Vec::len);
        (originals, created_parents)
    }

    /// Write each entry of the values' table at `table` into `document`'s
    /// table, whole. Refused, with `document` unchanged, when `document`
    /// already has an entry of one of those names, or something on the way
    /// to the table is not a table.
    fn add_entries(
        &self,
        document: &mut Value,
        table: &[String],
    ) -> Result<WrittenEntries, DeliveryError> {
        for depth in 1..=table.len() {
            if get(document, &table[..depth]).is_some_and(|value| !value.is_object()) {
                return Err(parse_error(
                    &self.path,
                    format!("{} is not a table", table[..depth].join(".")),
                ));
            }
        }
        let ours: Vec<(&String, &Value)> = get(&self.values, table)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .collect();
        let present = get(document, table).and_then(Value::as_object);
        if let Some((name, _)) = ours
            .iter()
            .find(|(name, _)| present.is_some_and(|present| present.contains_key(*name)))
        {
            return Err(DeliveryError::EntryOccupied {
                path: self.path.clone(),
                entry: (*name).clone(),
            });
        }
        let mut written = Vec::with_capacity(ours.len());
        for (name, entry) in ours {
            let mut at = table.to_vec();
            at.push(name.clone());
            set(document, &at, entry.clone());
            written.push((name.clone(), entry_bytes(entry)));
        }
        Ok(WrittenEntries {
            table: table.to_vec(),
            written,
        })
    }
}

/// The tables on the way to `table`, `table` itself included, that
/// `document` does not have, shallowest first.
fn missing_tables(document: &Value, table: &[String]) -> Vec<Vec<String>> {
    (1..=table.len())
        .map(|depth| table[..depth].to_vec())
        .filter(|parent| get(document, parent).is_none())
        .collect()
}

impl WrittenEntries {
    /// Remove from `document` each entry delivery wrote that is still
    /// exactly what it wrote, and return the names of those that are there
    /// but changed, which stay. An entry that is gone needs no removal.
    fn take_out(&self, document: &mut Value) -> Vec<String> {
        let mut changed = Vec::new();
        let Some(table) = get_mut(document, &self.table).and_then(Value::as_object_mut) else {
            return changed;
        };
        for (name, content) in &self.written {
            match table.get(name) {
                None => {}
                Some(entry) if entry_bytes(entry) == *content => {
                    table.remove(name);
                }
                Some(_) => changed.push(name.clone()),
            }
        }
        changed
    }
}

/// All of `file`, an open handle on `path`, with its permissions.
fn read_all(path: &Path, file: &mut File) -> Result<ExistingFile, DeliveryError> {
    let permissions = file.metadata().map_err(io_error(path))?.permissions();
    let mut contents = Vec::new();
    file.read_to_end(&mut contents).map_err(io_error(path))?;
    Ok(ExistingFile {
        contents,
        permissions,
    })
}

impl KeyedRestore {
    /// Put back each session key's value from before the session (or remove
    /// it), drop the tables only the session created once they are empty,
    /// and keep every other key. A file delivery created and nothing else
    /// has written to is removed, while it is still the file delivery
    /// created; one the agent replaced with a new file is kept, without the
    /// session's values. The file is reached from the managed home
    /// as at delivery: a symbolic link on the way, or in the file's place,
    /// is refused and left, with whatever it points to, and so are a home
    /// that is no longer the one delivery used, something that is not a
    /// regular file, a file with more than one hard link and a file the
    /// current user does not own ([`Dir::read_for_rewrite`]). The file is
    /// replaced as a whole, keeping its read, write and execute bits
    /// ([`Dir::replace`]), while teardown holds the lock of its directory,
    /// on Unix ([`Dir::lock`]; [`DeliveryError::Busy`] after
    /// [`EXCLUDE_LOCK_WAIT`]).
    ///
    /// Whole entries ([`KeyedMerge::WholeEntries`]): only the entries this
    /// delivery wrote are removed, each only while it is still exactly what
    /// delivery wrote. An entry changed since stays, with every other entry,
    /// and is reported ([`DeliveryError::EntriesChanged`], after the file is
    /// rewritten without the others).
    pub fn restore(&self) -> Result<(), DeliveryError> {
        let Some((dir, name)) = Dir::existing_parent_of(&self.home, &self.path)? else {
            return Ok(());
        };
        let _locked = dir.lock(EXCLUDE_LOCK_WAIT)?;
        let Some(existing) = dir.read_for_rewrite(&name)? else {
            return Ok(());
        };
        let mut document = parse_bytes(&self.path, &existing.contents, self.format)?;
        for (path, original) in &self.originals {
            match original {
                Some(value) => set(&mut document, path, value.clone()),
                None => remove(&mut document, path),
            }
        }
        let changed = match &self.entries {
            Some(entries) => entries.take_out(&mut document),
            None => Vec::new(),
        };
        for parent in self.created_parents.iter().rev() {
            if get(&document, parent)
                .is_some_and(|value| value.as_object().is_some_and(Map::is_empty))
            {
                remove(&mut document, parent);
            }
        }
        if self.created_file && document.as_object().is_some_and(Map::is_empty) {
            let removed = match self.created_identity {
                Some(identity) => dir.remove_created_file(&name, identity),
                None => dir.remove_file(&name),
            };
            match removed {
                // Not the file delivery created: kept, and rewritten below.
                Err(DeliveryError::NotDeliveredFile { .. }) => {}
                other => return other,
            }
        }
        let bytes = render_bytes(&self.path, &document, self.format)?;
        dir.replace(&name, &bytes, &existing.permissions)?;
        if changed.is_empty() {
            Ok(())
        } else {
            Err(DeliveryError::EntriesChanged {
                path: self.path.clone(),
                entries: changed,
            })
        }
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(dir: &Path, name: &str, format: KeyedFormat, values: Value, write: bool) -> KeyedFile {
        KeyedFile {
            home: dir.to_path_buf(),
            path: dir.join(name),
            format,
            values,
            write,
            merge: KeyedMerge::Keys,
        }
    }

    /// Delivery merges the values over the agent's state and teardown removes
    /// only them: the agent's keys, and one it wrote during the session, stay.
    #[test]
    fn written_values_are_removed_and_agent_state_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cli-config.json");
        std::fs::write(
            &path,
            r#"{"authInfo": {"token": "t"}, "notifications": true}"#,
        )
        .unwrap();
        let keyed = file(
            dir.path(),
            "cli-config.json",
            KeyedFormat::Json,
            json!({"notifications": false, "attribution": {"attributeCommitsToAgent": false}}),
            true,
        );
        let mut created = Vec::new();
        let restore = keyed.deliver(&Root::planned(&keyed.home), &mut created).unwrap();
        let during: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(during["notifications"], false);
        assert_eq!(during["attribution"]["attributeCommitsToAgent"], false);
        assert_eq!(during["authInfo"]["token"], "t");
        // The agent writes state during the session.
        let mut agent = during.clone();
        agent["lastModel"] = json!("m");
        std::fs::write(&path, agent.to_string()).unwrap();
        restore.restore().unwrap();
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after,
            json!({"authInfo": {"token": "t"}, "notifications": true, "lastModel": "m"})
        );
    }

    /// A file delivery created and nobody else wrote to goes at teardown.
    #[test]
    fn a_created_file_with_only_session_values_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let keyed = file(
            dir.path(),
            "sub/x.json",
            KeyedFormat::Json,
            json!({"a": {"b": 1}}),
            true,
        );
        let mut created = Vec::new();
        let restore = keyed.deliver(&Root::planned(&keyed.home), &mut created).unwrap();
        assert_eq!(created, vec![dir.path().join("sub")]);
        restore.restore().unwrap();
        assert!(!dir.path().join("sub/x.json").exists());
    }

    /// A launcher-written TOML file: delivery only records; the launcher's
    /// rewrite (simulated) adds its keys and the session's; teardown keeps
    /// the launcher's.
    #[test]
    fn launcher_rewritten_toml_keeps_the_launchers_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let keyed = file(
            dir.path(),
            "config.toml",
            KeyedFormat::Toml,
            json!({"ui": {"status_line": {"type": "command", "command": "ah"}}}),
            false,
        );
        let restore = keyed.deliver(&Root::planned(&keyed.home), &mut Vec::new()).unwrap();
        assert!(
            !path.exists(),
            "a launcher-rewritten file is not written by delivery"
        );
        let mut launcher = json!({"endpoints": {"models_base_url": "http://p"}});
        let args = vec![
            LAUNCHER_SETTINGS_FLAG.to_string(),
            keyed.values.to_string(),
            "--reasoning-effort".to_string(),
            "high".to_string(),
        ];
        let rest = merge_launcher_settings(&mut launcher, &args);
        assert_eq!(rest, ["--reasoning-effort", "high"]);
        std::fs::write(&path, render(&launcher, KeyedFormat::Toml).unwrap()).unwrap();
        restore.restore().unwrap();
        let after = parse(&std::fs::read_to_string(&path).unwrap(), KeyedFormat::Toml).unwrap();
        assert_eq!(after, json!({"endpoints": {"models_base_url": "http://p"}}));
    }

    /// A path that leaves the home lexically (`..`), the home itself, or a
    /// path outside it is refused; an ordinary path inside is not.
    #[test]
    fn a_path_leaving_the_home_is_unsafe() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        assert!(unsafe_location(&home, &home.join("../outside.json")).is_some());
        assert!(unsafe_location(&home, &home.join(".grok/../../outside.json")).is_some());
        assert!(unsafe_location(&home, &home).is_some());
        assert!(unsafe_location(&home, &dir.path().join("outside.json")).is_some());
        assert_eq!(
            unsafe_location(&home, &home.join(".copilot/config.json")),
            None
        );
    }

    /// The agent replaces the file with a symbolic link to a file outside the
    /// home during the session: teardown refuses to write through it, and
    /// the target is left byte for byte as it was. Delivery refuses a linked
    /// directory on the way the same way.
    #[cfg(unix)]
    #[test]
    fn teardown_and_delivery_refuse_a_symlinked_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        let outside = dir.path().join("outside.json");
        let outside_text = r#"{"notifications": "the user's own", "keep": 1}"#;
        std::fs::write(&outside, outside_text).unwrap();
        let path = home.join(".cursor/cli-config.json");
        let keyed = KeyedFile {
            home: home.clone(),
            path: path.clone(),
            format: KeyedFormat::Json,
            values: json!({"notifications": false}),
            write: true,
            merge: KeyedMerge::Keys,
        };
        let restore = keyed.deliver(&Root::planned(&keyed.home), &mut Vec::new()).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(restore.restore().is_err(), "teardown wrote through a link");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), outside_text);

        let linked_home = dir.path().join("home2");
        std::fs::create_dir(&linked_home).unwrap();
        std::os::unix::fs::symlink(dir.path(), linked_home.join(".cursor")).unwrap();
        let keyed = KeyedFile {
            home: linked_home.clone(),
            path: linked_home.join(".cursor/outside.json"),
            format: KeyedFormat::Json,
            values: json!({"notifications": false}),
            write: true,
            merge: KeyedMerge::Keys,
        };
        assert!(
            keyed.deliver(&Root::planned(&keyed.home), &mut Vec::new()).is_err(),
            "delivery wrote through a link"
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), outside_text);
    }

    /// `~/.cursor/mcp.json` of `home` with `servers` as whole entries.
    fn mcp_entries(home: &Path, servers: Value) -> KeyedFile {
        KeyedFile {
            home: home.to_path_buf(),
            path: home.join(".cursor/mcp.json"),
            format: KeyedFormat::Json,
            values: json!({ "mcpServers": servers }),
            write: true,
            merge: KeyedMerge::WholeEntries(vec!["mcpServers".to_string()]),
        }
    }

    /// An entry of the same name that is in the file when delivery
    /// writes (it appeared after the launch was planned) is refused as
    /// `location-occupied`, and the file is left byte for byte as it was:
    /// nothing is merged into the existing entry, and the launch's other
    /// entry is not written either.
    #[test]
    fn an_entry_already_in_the_file_at_delivery_is_refused_and_left_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".cursor/mcp.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let own = "{\"mcpServers\":{\"s\":{\"command\":\"theirs\",\"env\":{\"TOKEN\":\"t\"}}}}\n";
        std::fs::write(&path, own).unwrap();
        let keyed = mcp_entries(
            dir.path(),
            json!({"s": {"command": "ours", "args": ["--x"]}, "other": {"command": "o"}}),
        );
        let refused = keyed.deliver(&Root::planned(dir.path()), &mut Vec::new());
        assert!(
            matches!(&refused, Err(DeliveryError::EntryOccupied { entry, .. }) if entry == "s"),
            "{refused:?}"
        );
        assert!(refused.unwrap_err().to_string().contains("location-occupied"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), own);
    }

    /// Delivery writes each entry whole beside the entries already
    /// there, and teardown removes only its own, each while it is still
    /// what delivery wrote. One changed since is left as it was changed and
    /// reported; the session's other entry and the file's own still go and
    /// stay respectively.
    #[test]
    fn an_entry_changed_after_delivery_is_left_at_teardown_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".cursor/mcp.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"mcpServers": {"users": {"command": "u"}}}"#).unwrap();
        let ours = json!({
            "s": {"command": "ours", "env": {"A": "1"}, "cwd": "/w"},
            "t": {"url": "http://t", "headers": {"H": "v"}},
        });
        let keyed = mcp_entries(dir.path(), ours.clone());
        let restore = keyed.deliver(&Root::planned(dir.path()), &mut Vec::new()).unwrap();
        let during: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(during["mcpServers"]["s"], ours["s"]);
        assert_eq!(during["mcpServers"]["t"], ours["t"]);
        assert_eq!(during["mcpServers"]["users"], json!({"command": "u"}));

        let mut changed = during.clone();
        changed["mcpServers"]["s"]["env"]["A"] = json!("2");
        std::fs::write(&path, changed.to_string()).unwrap();
        let reported = restore.restore();
        assert!(
            matches!(&reported, Err(DeliveryError::EntriesChanged { entries, .. }) if entries == &["s"]),
            "{reported:?}"
        );
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after,
            json!({"mcpServers": {
                "users": {"command": "u"},
                "s": {"command": "ours", "env": {"A": "2"}, "cwd": "/w"},
            }})
        );
    }

    /// Whole entries go only into a file delivery writes itself.
    #[test]
    fn whole_entries_are_refused_for_a_launcher_rewritten_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut keyed = mcp_entries(dir.path(), json!({"s": {"command": "c"}}));
        keyed.write = false;
        assert!(keyed.deliver(&Root::planned(dir.path()), &mut Vec::new()).is_err());
        assert!(!keyed.path.exists());
    }

    #[test]
    fn session_values_win_over_the_launchers_defaults() {
        let mut launcher = json!({"telemetry": {"enabled": false}, "ui": {"hideTips": true}});
        merge_over(&mut launcher, json!({"telemetry": {"enabled": true}}));
        assert_eq!(
            launcher,
            json!({"telemetry": {"enabled": true}, "ui": {"hideTips": true}})
        );
    }
}
