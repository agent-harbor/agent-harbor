// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provenance header every packed bundle starts with.
//!
//! The header names the revision a pack was made from, so a reviewer's
//! finding can cite it and a pack of uncommitted edits is told apart from one
//! of the commit: the `ah` version, and for every repository that holds a
//! packed file its name, `HEAD` commit, commit date and whether its tracked
//! files differ from `HEAD`, followed by every packed file's git blob id, its
//! state against `HEAD` and the part it is packed in.
//!
//! The exact line format is normative and is specified in
//! `specs/CLI/ai-workflow.md` § "Planned Changes: Bundle Provenance,
//! Splitting, Primer Cap and Sized Listing" → "Provenance header". In short:
//!
//! ```text
//! <!-- ah-bundle-provenance 1
//! tool ah <version>
//! bundle <name>
//! part <i> <n>
//! repo <path> <name> <commit> <date> <clean|dirty>
//! file <part|*> <blob12> <clean|modified|new> <path>
//! end ah-bundle-provenance -->
//! ```
//!
//! Fields are separated by one space and never contain one: every field is
//! written with [`encode_field`] and read back with [`decode_field`]. `-`
//! stands for "not known" (a file in no git repository).
//!
//! Git is asked through its command-line interface, the same plumbing a
//! script reading the header would use to check it: `git hash-object`
//! (<https://git-scm.com/docs/git-hash-object>) for the blob id of the packed
//! content, `git ls-tree` (<https://git-scm.com/docs/git-ls-tree>) for the blob
//! `HEAD` holds, `git status --porcelain`
//! (<https://git-scm.com/docs/git-status#_porcelain_format_version_1>) for the
//! tree state.

use ah_process_output::ReliableOutput as _;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The first line of the header block; the number is the format version.
pub const HEADER_FIRST_LINE: &str = "<!-- ah-bundle-provenance 1";
/// The last line of the header block.
pub const HEADER_LAST_LINE: &str = "end ah-bundle-provenance -->";

/// How many hex digits of a blob id the header records.
const BLOB_ID_DIGITS: usize = 12;

/// How many paths one `git` invocation is given, so a large bundle never
/// exceeds the platform's argument-length limit.
const PATHS_PER_GIT_CALL: usize = 200;

/// A packed file's content compared with what `HEAD` holds at its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// The packed content is the blob `HEAD` holds.
    Clean,
    /// `HEAD` holds a different blob at the path.
    Modified,
    /// `HEAD` holds nothing at the path (untracked, or added but uncommitted).
    New,
    /// The file is in no git repository.
    Unknown,
}

impl FileState {
    fn as_field(self) -> &'static str {
        match self {
            FileState::Clean => "clean",
            FileState::Modified => "modified",
            FileState::New => "new",
            FileState::Unknown => "-",
        }
    }
}

/// One packed file, as the header records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    /// The file's position in the bundle's packing order (primer files
    /// first), which callers use to say which part it is packed in.
    pub index: usize,
    /// Whether the file is a primer file (repeated in every part).
    pub primer: bool,
    /// The path the pack's section heading shows, with `/` separators.
    pub path: String,
    /// The full blob id of the packed content, when the file is in git.
    pub blob: Option<String>,
    /// The content's state against `HEAD`.
    pub state: FileState,
}

/// One repository holding packed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRecord {
    /// The repository's top directory relative to the bundle's repository
    /// (`.` when the same); `.` for the no-repository group.
    pub path: String,
    /// The repository's name (see [`repository_name`]).
    pub name: Option<String>,
    /// The full object id of `HEAD`; `None` outside git or before the first
    /// commit.
    pub commit: Option<String>,
    /// The committer date of `HEAD` in strict ISO 8601.
    pub date: Option<String>,
    /// Whether a tracked file differs from `HEAD`; `None` outside git.
    pub dirty: Option<bool>,
    /// The packed files the repository holds, in packing order.
    pub files: Vec<FileRecord>,
}

/// The provenance of one packed bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    /// The `ah` version that packed the bundle.
    pub tool_version: String,
    /// The bundle's name.
    pub bundle: String,
    /// The repositories holding packed files, ordered by path.
    pub repos: Vec<RepoRecord>,
}

/// A file about to be packed: where it is and how the pack names it.
pub struct PackedPath<'a> {
    /// The file on disk (as the bundle's globs found it).
    pub abs: &'a Path,
    /// The path the pack's section heading shows.
    pub display: &'a str,
    /// Whether it is a primer file.
    pub primer: bool,
}

impl Provenance {
    /// Collect the provenance of `files`, packed in this order from the
    /// bundle repository `root`.
    pub fn collect(bundle: &str, root: &Path, files: &[PackedPath<'_>]) -> Result<Self> {
        let root = std::fs::canonicalize(root)
            .with_context(|| format!("cannot resolve the bundle repository {}", root.display()))?;

        // Group the files by the repository that holds them: the nearest
        // directory at or above each file with a `.git` entry, so a file in a
        // submodule belongs to the submodule. `None` collects files in no git
        // repository.
        let mut tops: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        let mut groups: BTreeMap<Option<PathBuf>, Vec<(usize, PathBuf)>> = BTreeMap::new();
        for (index, file) in files.iter().enumerate() {
            let abs = std::fs::canonicalize(file.abs)
                .with_context(|| format!("cannot resolve {}", file.abs.display()))?;
            let dir = abs.parent().map(Path::to_path_buf).unwrap_or_default();
            let top = tops.entry(dir.clone()).or_insert_with(|| git_top_of(&dir)).clone();
            groups.entry(top).or_default().push((index, abs));
        }

        let mut repos = Vec::new();
        for (top, members) in groups {
            let mut record = match &top {
                Some(top) => repo_record(top, &root)?,
                None => RepoRecord {
                    path: ".".to_string(),
                    name: None,
                    commit: None,
                    date: None,
                    dirty: None,
                    files: Vec::new(),
                },
            };
            let (blobs, head_blobs) = match &top {
                Some(top) => {
                    let rels = members
                        .iter()
                        .map(|(_, abs)| repo_relative(top, abs))
                        .collect::<Result<Vec<_>>>()?;
                    let blobs = hash_objects(top, &rels)?;
                    let head = if record.commit.is_some() {
                        head_blobs(top, &rels)?
                    } else {
                        HashMap::new()
                    };
                    let head_of: Vec<Option<String>> =
                        rels.iter().map(|rel| head.get(rel).cloned()).collect();
                    (blobs.into_iter().map(Some).collect(), head_of)
                }
                None => (vec![None; members.len()], vec![None; members.len()]),
            };
            for (((index, _), blob), head) in members.iter().zip(blobs).zip(head_blobs) {
                let state = match (&blob, &head) {
                    (None, _) => FileState::Unknown,
                    (Some(_), None) => FileState::New,
                    (Some(blob), Some(head)) if blob == head => FileState::Clean,
                    (Some(_), Some(_)) => FileState::Modified,
                };
                let file = &files[*index];
                record.files.push(FileRecord {
                    index: *index,
                    primer: file.primer,
                    path: file.display.replace('\\', "/"),
                    blob,
                    state,
                });
            }
            repos.push(record);
        }
        repos.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));

        Ok(Provenance {
            tool_version: crate::version_string(),
            bundle: bundle.to_string(),
            repos,
        })
    }

    /// Render the header of part `part` of `parts`. `part_of` names the part
    /// each non-primer file (by packing index) is packed in; primer files are
    /// always `*`.
    pub fn render(&self, part: usize, parts: usize, part_of: &dyn Fn(usize) -> String) -> String {
        self.render_with(&part.to_string(), &parts.to_string(), part_of)
    }

    /// [`Self::render`] with the `part` record's fields given as text, so a
    /// caller can render the widest header a split could produce.
    pub fn render_with(
        &self,
        part: &str,
        parts: &str,
        part_of: &dyn Fn(usize) -> String,
    ) -> String {
        let mut out = String::new();
        out.push_str(HEADER_FIRST_LINE);
        out.push('\n');
        out.push_str(&format!("tool ah {}\n", encode_field(&self.tool_version)));
        out.push_str(&format!("bundle {}\n", encode_field(&self.bundle)));
        out.push_str(&format!("part {part} {parts}\n"));
        for repo in &self.repos {
            out.push_str(&format!(
                "repo {} {} {} {} {}\n",
                encode_field(&repo.path),
                optional_field(repo.name.as_deref()),
                optional_field(repo.commit.as_deref()),
                optional_field(repo.date.as_deref()),
                match repo.dirty {
                    Some(true) => "dirty",
                    Some(false) => "clean",
                    None => "-",
                }
            ));
            for file in &repo.files {
                let part = if file.primer {
                    "*".to_string()
                } else {
                    part_of(file.index)
                };
                let blob = file
                    .blob
                    .as_deref()
                    .map(|blob| blob.chars().take(BLOB_ID_DIGITS).collect::<String>());
                out.push_str(&format!(
                    "file {part} {} {} {}\n",
                    optional_field(blob.as_deref()),
                    file.state.as_field(),
                    encode_field(&file.path)
                ));
            }
        }
        out.push_str(HEADER_LAST_LINE);
        out.push('\n');
        out
    }
}

/// `-` for a value that is not known, else the encoded value.
fn optional_field(value: Option<&str>) -> String {
    match value {
        Some(value) if !value.is_empty() => encode_field(value),
        _ => "-".to_string(),
    }
}

/// Encode one header field: `%`, bytes `0x00`–`0x20`, `0x7F`, and a `-`
/// that immediately follows a `-` become `%XX` (uppercase hex). A field that
/// is exactly `-` is written `%2D`, so it is not read as "not known".
///
/// The `--` rule keeps the header a valid XML comment (which may not contain
/// `--`, <https://www.w3.org/TR/xml/#sec-comments>) and stops it ending an HTML
/// comment early.
pub fn encode_field(value: &str) -> String {
    if value == "-" {
        return "%2D".to_string();
    }
    let mut out = Vec::with_capacity(value.len());
    let mut previous = None;
    for &byte in value.as_bytes() {
        let escape = byte == b'%'
            || byte <= 0x20
            || byte == 0x7F
            || (byte == b'-' && previous == Some(b'-'));
        if escape {
            out.extend_from_slice(format!("%{byte:02X}").as_bytes());
        } else {
            out.push(byte);
        }
        previous = Some(byte);
    }
    // Only ASCII bytes are replaced, by ASCII text, so the bytes of every
    // multi-byte character are copied whole and the result stays UTF-8.
    String::from_utf8(out)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

/// Decode a header field written by [`encode_field`]: every `%XX` becomes the
/// byte it names.
pub fn decode_field(field: &str) -> Result<String> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = field
                .get(i + 1..i + 3)
                .ok_or_else(|| anyhow::anyhow!("truncated escape in header field {field:?}"))?;
            let byte = u8::from_str_radix(hex, 16)
                .with_context(|| format!("bad escape %{hex} in header field {field:?}"))?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).with_context(|| format!("header field {field:?} is not UTF-8"))
}

/// The nearest directory at or above `dir` holding a `.git` entry (a
/// directory, or the file a worktree or submodule has).
fn git_top_of(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .map(Path::to_path_buf)
}

/// `path` relative to `base` with `/` separators: `.` when equal, `..`
/// segments when `path` is above `base`, and the absolute path when neither
/// contains the other.
fn relative_to(path: &Path, base: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(base) {
        let rel = rel.to_string_lossy().replace('\\', "/");
        return if rel.is_empty() { ".".to_string() } else { rel };
    }
    if let Ok(rest) = base.strip_prefix(path) {
        let depth = rest.components().count();
        return vec![".."; depth].join("/");
    }
    path.to_string_lossy().replace('\\', "/")
}

/// The header record of the repository whose top directory is `top`.
fn repo_record(top: &Path, root: &Path) -> Result<RepoRecord> {
    let commit = git_optional(top, &["rev-parse", "--verify", "-q", "HEAD^{commit}"])?;
    let date = match &commit {
        Some(_) => git_optional(
            top,
            &["log", "-1", "--no-show-signature", "--format=%cI", "HEAD"],
        )?,
        None => None,
    };
    let status = git_required(top, &["status", "--porcelain=v1", "--untracked-files=no"])?;
    Ok(RepoRecord {
        path: relative_to(top, root),
        name: Some(repository_name(top)?),
        commit,
        date,
        dirty: Some(!status.trim().is_empty()),
        files: Vec::new(),
    })
}

/// A repository's name: the last segment of its `origin` remote's URL without
/// a `.git` suffix, else its top directory's name. The remote names the
/// repository the same way in every clone and worktree; a directory name does
/// not.
fn repository_name(top: &Path) -> Result<String> {
    if let Some(url) = git_optional(top, &["config", "--get", "remote.origin.url"])? {
        let segment = url.trim_end_matches('/').rsplit(['/', ':', '\\']).next().unwrap_or_default();
        let name = segment.strip_suffix(".git").unwrap_or(segment);
        if !name.is_empty() {
            return Ok(name.to_string());
        }
    }
    Ok(top
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| top.to_string_lossy().into_owned()))
}

/// `abs` relative to the repository top `top`, as git names it.
fn repo_relative(top: &Path, abs: &Path) -> Result<String> {
    let rel = abs.strip_prefix(top).with_context(|| {
        format!(
            "{} is not inside its repository {}",
            abs.display(),
            top.display()
        )
    })?;
    let rel = rel.to_str().with_context(|| format!("{} is not a UTF-8 path", abs.display()))?;
    Ok(rel.replace('\\', "/"))
}

/// The blob ids `git hash-object` gives the files `rels` (relative to `top`),
/// with the repository's attributes and clean filters applied, so an
/// unchanged file gives the blob `HEAD` holds.
fn hash_objects(top: &Path, rels: &[String]) -> Result<Vec<String>> {
    let mut blobs = Vec::with_capacity(rels.len());
    for chunk in rels.chunks(PATHS_PER_GIT_CALL) {
        let mut args = vec!["hash-object", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let out = git_required(top, &args)?;
        let ids: Vec<String> = out.lines().map(|line| line.trim().to_string()).collect();
        if ids.len() != chunk.len() {
            anyhow::bail!(
                "git hash-object in {} printed {} ids for {} files",
                top.display(),
                ids.len(),
                chunk.len()
            );
        }
        blobs.extend(ids);
    }
    Ok(blobs)
}

/// The blob ids `HEAD` holds at the paths `rels` (relative to `top`); a path
/// `HEAD` does not hold as a blob is absent from the map.
fn head_blobs(top: &Path, rels: &[String]) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for chunk in rels.chunks(PATHS_PER_GIT_CALL) {
        let mut args = vec!["ls-tree", "-z", "--full-tree", "HEAD", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let out = git_required(top, &args)?;
        // Each entry is `<mode> SP <type> SP <object> TAB <path> NUL`.
        for entry in out.split('\0').filter(|entry| !entry.is_empty()) {
            let (meta, path) = entry
                .split_once('\t')
                .with_context(|| format!("unexpected git ls-tree entry {entry:?}"))?;
            let mut fields = meta.split(' ');
            let (_mode, kind, object) = (fields.next(), fields.next(), fields.next());
            if let (Some("blob"), Some(object)) = (kind, object) {
                map.insert(path.to_string(), object.to_string());
            }
        }
    }
    Ok(map)
}

/// A `git` command run in `top`, isolated from the caller's git environment:
/// a hook or a script that exports `GIT_DIR`, `GIT_WORK_TREE` or
/// `GIT_INDEX_FILE` would otherwise point it at another repository. It takes
/// no optional locks (`GIT_OPTIONAL_LOCKS=0`), so `git status` never rewrites
/// the index of a checkout another process uses, and reads pathspecs
/// literally (`GIT_LITERAL_PATHSPECS=1`), so a file named `*.md` is that file.
fn git_command(top: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(top)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_PREFIX")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(std::process::Stdio::null());
    command
}

/// Run `git args` in `top`; its stdout, or an error naming the command.
fn git_required(top: &Path, args: &[&str]) -> Result<String> {
    let output = git_command(top, args)
        .reliable_output()
        .with_context(|| format!("cannot run git {} in {}", args.join(" "), top.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} in {} failed ({}): {}",
            args.join(" "),
            top.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout)
        .with_context(|| format!("git {} printed non-UTF-8 output", args.join(" ")))
}

/// Run `git args` in `top`: its trimmed stdout, or `None` when it exits 1
/// with nothing on stdout (the "not there" answer of `rev-parse --verify -q`
/// and `config --get`). Any other failure is an error.
fn git_optional(top: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = git_command(top, args)
        .reliable_output()
        .with_context(|| format!("cannot run git {} in {}", args.join(" "), top.display()))?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(None);
    }
    if !output.status.success() {
        anyhow::bail!(
            "git {} in {} failed ({}): {}",
            args.join(" "),
            top.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let text = String::from_utf8(output.stdout)
        .with_context(|| format!("git {} printed non-UTF-8 output", args.join(" ")))?;
    let text = text.trim();
    Ok((!text.is_empty()).then(|| text.to_string()))
}
