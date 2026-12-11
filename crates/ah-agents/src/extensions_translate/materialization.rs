// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where [`materialize_in`](super::materialize_in) writes an outcome's native
//! files, and how [`Materialization::teardown`] takes back exactly what it
//! wrote (audit #560).
//!
//! **The root is reached without following a link.** A role's artifacts go
//! under `<task root>/.ah/roles/<role>`, inside the task's tree, which the
//! agent writes. An earlier session's agent could leave a symbolic link at
//! `.ah`, `.ah/roles` or `.ah/roles/<role>` (to `$HOME`, say). Materialize used
//! to make that root by its path and then open it by its path, so the link
//! was followed: materialize merged into the user's real `~/.cursor/mcp.json`
//! and wrote into `~/.cursor/skills`, and teardown then removed the whole
//! `~/.cursor/mcp.json`. A [`MaterializeRoot`] therefore names a directory the
//! caller trusts (the task root, opened by its path) and the names below it,
//! and every write and removal goes through `agent_config::delivery::confined`:
//! from the trusted directory one name at a time, each examined with
//! `fstatat(AT_SYMLINK_NOFOLLOW)`, opened with `O_NOFOLLOW | O_DIRECTORY` and
//! made with `mkdirat` in the directory before it, the file created with
//! `O_CREAT | O_EXCL | O_NOFOLLOW` or replaced by a new one renamed over its
//! name (`renameat`), and removed with `unlinkat`. A link at the root or at
//! any name on the way is refused, and nothing is written through it.
//!
//! **Teardown takes back only what materialize wrote, by record.** Teardown
//! used to recompute the artifact paths from the outcome and remove each file
//! whole, even a file materialize had merged into (the user's other MCP
//! servers and keys went with it) or replaced (a skill or a Codex
//! `config.toml` of the same name). Materialize now records, for each file,
//! what stood at its name before (nothing, or the bytes it replaced or merged
//! into) and the bytes it wrote, and the directories it made. Teardown then:
//!
//! - removes a file it created, and puts back the bytes of one it replaced,
//!   while the file still holds exactly the bytes materialize wrote (content
//!   identity: what was read is what is removed, `confined::update` checks
//!   that the name still holds the file it read, by device and inode);
//! - takes out of an MCP JSON file changed since only the servers
//!   materialize put there, while each still holds the value it put there,
//!   and puts back a server of the same name it replaced; every other key and
//!   server stays;
//! - leaves a skill or a Codex `config.toml` changed since as it is: it is no
//!   longer only materialize's;
//! - removes a symbolic link found at an artifact's own name (the link
//!   itself, never what it names), then puts back the file materialize
//!   replaced there, if any;
//! - removes the directories materialize made, innermost first, each only
//!   while it is empty.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use super::{
    ArtifactKind, MaterializedArtifact, McpConfigFormat, McpConfigTarget, McpDelivery,
    TranslationError, TranslationOutcome, codex_config_toml, mcp_config_target, skills_root_for,
};
use crate::agent_config::delivery::{Edit, PlantedLinks, Removal, confined};
use crate::mcp_config::merge_mcp_servers;

/// Where [`materialize_in`](super::materialize_in) writes: a directory the
/// caller trusts, and the names below it that lead to the root the artifacts
/// go under.
///
/// The trusted directory ([`MaterializeRoot::base`]) is opened by its path,
/// and made with its missing ancestors when it is missing: nothing at or above
/// it is the agent's. Every directory below it, the root's own included, is
/// reached one name at a time without following a symbolic link, and made with
/// `mkdirat` in the directory before it when it is missing. A link at any of
/// them is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterializeRoot {
    /// The directory trusted whole.
    base: PathBuf,
    /// The plain names (no `.`, `..`, root or prefix) from `base` to the root;
    /// empty when the root is `base` itself.
    below: PathBuf,
}

impl MaterializeRoot {
    /// A root the caller trusts whole: one it made (a staging directory), or
    /// the workspace or home it was given, where the agent can write below the
    /// root but not the root itself. Below it, each artifact is still reached
    /// without following a link.
    pub fn trusted(root: impl Into<PathBuf>) -> Self {
        Self {
            base: root.into(),
            below: PathBuf::new(),
        }
    }

    /// The root of role `role`'s artifacts in a task,
    /// `<task_root>/.ah/roles/<role>`. `task_root` is trusted; `.ah`, `roles`
    /// and `<role>` are in the task's tree, which the agent writes, so each is
    /// reached without following a link.
    ///
    /// `role` must be one plain directory name: not empty, not `.` or `..`,
    /// with no separator and no NUL byte. A role name is configuration, and it
    /// must not be able to name a directory elsewhere.
    pub fn role(task_root: impl Into<PathBuf>, role: &str) -> Result<Self, TranslationError> {
        let task_root = task_root.into();
        let mut components = Path::new(role).components();
        let plain = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(name)), None) if name == role
        ) && !role.contains('\0');
        if !plain {
            return Err(TranslationError::Materialize {
                path: task_root.join(".ah").join("roles"),
                message: format!(
                    "the role name {role:?} is not one plain directory name, so it cannot name a \
                     role's root under .ah/roles"
                ),
            });
        }
        Ok(Self {
            base: task_root,
            below: [".ah", "roles", role].iter().collect(),
        })
    }

    /// The root's path: [`MaterializeRoot::base`] and the names below it.
    pub fn path(&self) -> PathBuf {
        self.base.join(&self.below)
    }

    /// The directory trusted whole, from which every artifact is reached.
    pub fn base(&self) -> &Path {
        &self.base
    }
}

/// What stood at an artifact's name before materialize wrote it.
#[derive(Clone)]
enum Before {
    /// Nothing: materialize created the file.
    Missing,
    /// A file with these bytes, which materialize replaced or merged into.
    File(Vec<u8>),
    /// Not recorded ([`super::teardown`], given only the outcome): teardown
    /// takes back what materialize writes into an empty root, and never removes
    /// or restores more.
    Unknown,
}

/// How teardown treats an artifact that no longer holds what materialize wrote.
#[derive(Clone)]
enum Shape {
    /// The whole file is materialize's (a skill, Codex's `config.toml`): one
    /// changed since is left as it is.
    Whole,
    /// An MCP JSON file materialize merged these servers into: only they are
    /// taken out of one changed since.
    McpServers(Vec<String>),
}

/// One file materialize wrote, as teardown takes it back.
#[derive(Clone)]
struct Written {
    /// The file's path, under the root.
    path: PathBuf,
    /// How a change made since is treated.
    shape: Shape,
    /// What stood at the name before.
    before: Before,
    /// The bytes materialize wrote.
    wrote: Vec<u8>,
}

/// What one [`materialize_in`](super::materialize_in) wrote, and the record
/// [`Materialization::teardown`] takes it back by.
///
/// The record holds the bytes each file had before and the bytes written, so
/// it lives as long as the session it was materialized for. Its `Debug` shows
/// the paths only.
#[derive(Clone)]
pub struct Materialization {
    /// Where it was written.
    root: MaterializeRoot,
    /// The artifacts, as [`super::materialize`] reports them.
    artifacts: Vec<MaterializedArtifact>,
    /// The files written, in the order they were written.
    written: Vec<Written>,
    /// The directories materialize made, outermost first.
    made: Vec<PathBuf>,
}

impl std::fmt::Debug for Materialization {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Materialization")
            .field("root", &self.root)
            .field("artifacts", &self.artifacts)
            .field("made", &self.made)
            .finish_non_exhaustive()
    }
}

impl Materialization {
    /// Nothing written yet under `root`.
    pub(super) fn new(root: MaterializeRoot) -> Self {
        Self {
            root,
            artifacts: Vec::new(),
            written: Vec::new(),
            made: Vec::new(),
        }
    }

    /// The root the artifacts were written under.
    pub fn root(&self) -> PathBuf {
        self.root.path()
    }

    /// Where the artifacts were written, as materialize was given it.
    pub fn materialize_root(&self) -> &MaterializeRoot {
        &self.root
    }

    /// The native artifacts written.
    pub fn artifacts(&self) -> &[MaterializedArtifact] {
        &self.artifacts
    }

    /// The native artifacts written, without the teardown record.
    pub fn into_artifacts(self) -> Vec<MaterializedArtifact> {
        self.artifacts
    }

    /// The record of what materialize would have written for `outcome` into
    /// an empty `root`, for a teardown given only the outcome
    /// ([`super::teardown`]). Nothing is known of what stood at each name
    /// before ([`Before::Unknown`]), so this teardown removes a file only while
    /// it holds exactly what materialize writes into an empty root, takes only
    /// the outcome's servers out of an MCP file, and restores nothing. The
    /// skills' own directories count as made, as that teardown has always
    /// removed each once it is empty.
    pub(super) fn presumed(outcome: &TranslationOutcome, root: MaterializeRoot) -> Self {
        let mut presumed = Self::new(root);
        let at = presumed.root.path();
        for (path, kind, shape, mut contents) in planned_files(outcome, &at) {
            if kind == ArtifactKind::Skill {
                if let Some(dir) = path.parent() {
                    presumed.made.push(dir.to_path_buf());
                }
            }
            // The bytes materialize writes into an empty root; a merge into
            // nothing cannot fail but to serialize, and a file that cannot be
            // rendered was not written either.
            let Ok(wrote) = contents(None) else {
                continue;
            };
            presumed.written.push(Written {
                path: path.clone(),
                shape,
                before: Before::Unknown,
                wrote,
            });
            presumed.artifacts.push(MaterializedArtifact { path, kind });
        }
        presumed
    }

    /// Write `outcome`'s files under the root (see [`super::materialize_in`]),
    /// recording each as it is written. Every symbolic link met goes into
    /// `links`.
    pub(super) fn write(
        &mut self,
        outcome: &TranslationOutcome,
        links: &mut PlantedLinks,
    ) -> Result<(), TranslationError> {
        let root = self.root.path();
        for (path, kind, shape, mut contents) in planned_files(outcome, &root) {
            // What stood at the name, and what was written over it, as the
            // last read the write relied on saw them: `confined::update` reads
            // again when the file changed between its read and its write.
            let mut seen: Option<(Before, Vec<u8>)> = None;
            confined::update(&self.root.base, &path, links, &mut self.made, |current| {
                let wrote = contents(current).map_err(|message| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
                })?;
                let before = current.map_or(Before::Missing, |bytes| Before::File(bytes.to_vec()));
                seen = Some((before, wrote.clone()));
                Ok(Edit::Replace(wrote))
            })
            .map_err(|error| TranslationError::Materialize {
                path: path.clone(),
                message: format!("failed to write file: {error}"),
            })?;
            let Some((before, wrote)) = seen else {
                return Err(TranslationError::Materialize {
                    path,
                    message: "the file was not written".to_string(),
                });
            };
            self.written.push(Written {
                path: path.clone(),
                shape,
                before,
                wrote,
            });
            self.artifacts.push(MaterializedArtifact { path, kind });
        }
        Ok(())
    }

    /// Take back what materialize wrote (see the module): each file it
    /// created, replaced or merged into, then each directory it made, all
    /// reached from [`MaterializeRoot::base`] without following a link.
    /// Returns the files taken back: removed, or put back as they were.
    ///
    /// Safe to run twice, or after a materialize that failed: a file no longer
    /// holding what materialize wrote is not touched again. A symbolic link on
    /// the way to a file is not followed: the file beyond it is left, and
    /// teardown returns an error naming the link once it has taken back
    /// everything else. So does any other failure, the first one.
    pub fn teardown(&self) -> Result<Vec<PathBuf>, TranslationError> {
        let mut links = PlantedLinks::default();
        let mut taken_back = Vec::new();
        let mut first_error = None;
        for written in &self.written {
            match take_back(&self.root.base, written, &mut links) {
                Ok(true) => taken_back.push(written.path.clone()),
                Ok(false) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        // Innermost first: each directory was made before those inside it.
        for dir in self.made.iter().rev() {
            match confined::remove(&self.root.base, dir, Removal::EmptyDirectory, &mut links) {
                Ok(_) => {}
                // Gone already, or holding something now: not teardown's.
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::DirectoryNotEmpty
                            | std::io::ErrorKind::AlreadyExists
                            | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => tracing::warn!(
                    target: "ah::agent::extensions",
                    path = %dir.display(),
                    error = %error,
                    "Extensions teardown could not remove a directory materialize made"
                ),
            }
        }
        links.report();
        if let Some(error) = first_error {
            return Err(error);
        }
        if let Some(link) = links.left().next() {
            return Err(TranslationError::Materialize {
                path: link.to_path_buf(),
                message: "a symbolic link stands on the way to a materialized artifact; teardown \
                          did not follow it and left the artifact beyond it in place"
                    .to_string(),
            });
        }
        Ok(taken_back)
    }
}

/// The bytes of a planned file, from what stands at its name (`None` when
/// nothing does).
type Contents<'o> = Box<dyn FnMut(Option<&[u8]>) -> Result<Vec<u8>, String> + 'o>;

/// The files materialize writes for `outcome` under `root`: each one's path,
/// kind, shape, and how its bytes are made from what stands at its name.
fn planned_files<'o>(
    outcome: &'o TranslationOutcome,
    root: &Path,
) -> Vec<(PathBuf, ArtifactKind, Shape, Contents<'o>)> {
    let mut files: Vec<(PathBuf, ArtifactKind, Shape, Contents<'o>)> = Vec::new();

    // Skills → the agent's skill directory.
    if let Some(skills_root) = skills_root_for(outcome.agent, root) {
        for skill in &outcome.skills {
            let path = skills_root.join(&skill.name).join("SKILL.md");
            let content = skill.content.as_bytes();
            files.push((
                path,
                ArtifactKind::Skill,
                Shape::Whole,
                Box::new(move |_| Ok(content.to_vec())),
            ));
        }
    }

    // MCP servers → the agent's native config file, unless the launch
    // configuration delivers them (`McpDelivery::SessionLaunchConfig`): then
    // the file at the native path, if any, is not materialize's (a
    // repository's tracked `.mcp.json`).
    if !outcome.mcp_servers.is_empty() && outcome.mcp_delivery == McpDelivery::NativeFile {
        if let Some(McpConfigTarget { path, format }) = mcp_config_target(outcome.agent, root) {
            match format {
                McpConfigFormat::Json => {
                    let names =
                        outcome.mcp_servers.iter().map(|server| server.name.clone()).collect();
                    let servers = &outcome.mcp_servers;
                    files.push((
                        path,
                        ArtifactKind::McpConfig,
                        Shape::McpServers(names),
                        Box::new(move |current| merge_mcp_servers(current, servers)),
                    ));
                }
                McpConfigFormat::CodexToml => {
                    let toml = codex_config_toml(&outcome.mcp_servers);
                    files.push((
                        path,
                        ArtifactKind::McpConfig,
                        Shape::Whole,
                        Box::new(move |_| Ok(toml.as_bytes().to_vec())),
                    ));
                }
            }
        }
    }
    files
}

/// Take back the file `written` under `base` (see [`Materialization::teardown`]):
/// `true` once it was removed or put back as it was, `false` when there was
/// nothing of materialize's left to take back.
fn take_back(
    base: &Path,
    written: &Written,
    links: &mut PlantedLinks,
) -> Result<bool, TranslationError> {
    let mut changed = false;
    let rewritten = confined::update(base, &written.path, links, &mut Vec::new(), |current| {
        let edit = undo(written, current);
        changed = !matches!(edit, Edit::Keep);
        if !changed && current.is_some_and(|bytes| bytes != written.wrote.as_slice()) {
            tracing::warn!(
                target: "ah::agent::extensions",
                path = %written.path.display(),
                "Extensions teardown left a materialized file changed since materialize wrote it"
            );
        }
        Ok(edit)
    });
    let error = match rewritten {
        Ok(()) => return Ok(changed),
        Err(error) => error,
    };
    if !links.left().any(|link| link == written.path) {
        return Err(TranslationError::Materialize {
            path: written.path.clone(),
            message: format!("failed to take back the file: {error}"),
        });
    }
    // A link stands at the artifact's own name, where materialize left a
    // file: the link is removed itself, never what it names, and the file
    // materialize replaced there, if any, is put back.
    let removed = confined::remove(base, &written.path, Removal::File, links).map_err(|error| {
        TranslationError::Materialize {
            path: written.path.clone(),
            message: format!("failed to remove a symbolic link in place of the file: {error}"),
        }
    })?;
    if let Before::File(bytes) = &written.before {
        confined::update(base, &written.path, links, &mut Vec::new(), |current| {
            Ok(match current {
                None => Edit::Replace(bytes.clone()),
                Some(_) => Edit::Keep,
            })
        })
        .map_err(|error| TranslationError::Materialize {
            path: written.path.clone(),
            message: format!("failed to put back the file materialize replaced: {error}"),
        })?;
    }
    Ok(removed)
}

/// What teardown does with the file `written` describes, which now holds
/// `current` (`None`: nothing stands at its name).
fn undo(written: &Written, current: Option<&[u8]>) -> Edit {
    let Some(current) = current else {
        // Gone: only a file materialize replaced has something to put back.
        return match &written.before {
            Before::File(bytes) => Edit::Replace(bytes.clone()),
            Before::Missing | Before::Unknown => Edit::Keep,
        };
    };
    if current == written.wrote.as_slice() {
        // Exactly what materialize wrote: take it back whole.
        return match &written.before {
            Before::File(bytes) => Edit::Replace(bytes.clone()),
            Before::Missing | Before::Unknown => Edit::Remove,
        };
    }
    match &written.shape {
        // Changed since: no longer only materialize's.
        Shape::Whole => Edit::Keep,
        Shape::McpServers(names) => unmerge(current, &written.before, &written.wrote, names),
    }
}

/// Take the servers `names` out of the MCP JSON file `current`, an MCP file
/// changed since materialize wrote `wrote` over `before`. Each server goes only
/// while it holds the value materialize gave it; one of the same name that
/// stood in `before` is put back. An `mcpServers` object materialize added and
/// that is left empty goes too. When what is left is the file as it was
/// before, its bytes are put back exactly (or the file is removed when
/// materialize created it). A file that is not a JSON object, or whose
/// `mcpServers` is not one, is left as it is.
fn unmerge(current: &[u8], before: &Before, wrote: &[u8], names: &[String]) -> Edit {
    let Ok(Value::Object(original)) = serde_json::from_slice::<Value>(current) else {
        return Edit::Keep;
    };
    let Ok(Value::Object(written)) = serde_json::from_slice::<Value>(wrote) else {
        return Edit::Keep;
    };
    // The file before materialize, as JSON: known only when recorded.
    let previous: Option<Map<String, Value>> = match before {
        Before::Missing => Some(Map::new()),
        Before::File(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Some(Map::new()),
        Before::File(bytes) => match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(map)) => Some(map),
            // Materialize merged into it, so it was an object; anything else
            // is not a record teardown can rely on.
            _ => return Edit::Keep,
        },
        Before::Unknown => None,
    };
    let ours = written.get("mcpServers").and_then(Value::as_object);
    let theirs = previous
        .as_ref()
        .and_then(|map| map.get("mcpServers"))
        .and_then(Value::as_object);

    let mut document = original.clone();
    if let Some(Value::Object(servers)) = document.get_mut("mcpServers") {
        for name in names {
            let Some(mine) = ours.and_then(|ours| ours.get(name)) else {
                continue;
            };
            if servers.get(name) != Some(mine) {
                continue;
            }
            match theirs.and_then(|theirs| theirs.get(name)) {
                Some(value) => {
                    servers.insert(name.clone(), value.clone());
                }
                None => {
                    servers.remove(name);
                }
            }
        }
        let added = previous.as_ref().is_some_and(|map| !map.contains_key("mcpServers"));
        if servers.is_empty() && added {
            document.remove("mcpServers");
        }
    }
    if document == original {
        return Edit::Keep;
    }
    if previous.as_ref() == Some(&document) {
        return match before {
            Before::File(bytes) => Edit::Replace(bytes.clone()),
            Before::Missing | Before::Unknown => Edit::Remove,
        };
    }
    match serde_json::to_vec_pretty(&Value::Object(document)) {
        Ok(bytes) => Edit::Replace(bytes),
        Err(_) => Edit::Keep,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bytes(value: &Value) -> Vec<u8> {
        serde_json::to_vec_pretty(value).expect("serialize")
    }

    fn edit_json(edit: Edit) -> Option<Value> {
        match edit {
            Edit::Replace(bytes) => Some(serde_json::from_slice(&bytes).expect("parse")),
            other => panic!("expected a rewrite, got {other:?}"),
        }
    }

    #[test]
    fn role_roots_take_one_plain_name() {
        let root = MaterializeRoot::role("/task", "reviewer").expect("a plain name");
        assert_eq!(root.path(), Path::new("/task/.ah/roles/reviewer"));
        assert_eq!(root.base(), Path::new("/task"));
        for bad in ["", ".", "..", "a/b", "../x", "/abs", "a/", "x\0y"] {
            assert!(
                MaterializeRoot::role("/task", bad).is_err(),
                "{bad:?} must not name a role's root"
            );
        }
    }

    #[test]
    fn unmerge_takes_out_only_materializes_servers_and_puts_back_one_it_replaced() {
        let before = json!({
            "keep": {"a": 1},
            "mcpServers": {"users": {"url": "u"}, "figma": {"url": "users-figma"}}
        });
        let wrote = json!({
            "keep": {"a": 1},
            "mcpServers": {"users": {"url": "u"}, "figma": {"url": "ours"}}
        });
        // The agent added a server of its own since.
        let current = json!({
            "keep": {"a": 1},
            "mcpServers": {"users": {"url": "u"}, "figma": {"url": "ours"}, "agents": {"url": "a"}}
        });
        let edit = unmerge(
            &bytes(&current),
            &Before::File(bytes(&before)),
            &bytes(&wrote),
            &["figma".to_string()],
        );
        assert_eq!(
            edit_json(edit),
            Some(json!({
                "keep": {"a": 1},
                "mcpServers": {"users": {"url": "u"}, "figma": {"url": "users-figma"}, "agents": {"url": "a"}}
            }))
        );
    }

    #[test]
    fn unmerge_leaves_a_server_changed_since() {
        let wrote = json!({"mcpServers": {"figma": {"url": "ours"}}});
        let current = json!({"mcpServers": {"figma": {"url": "changed"}}});
        let edit = unmerge(
            &bytes(&current),
            &Before::Missing,
            &bytes(&wrote),
            &["figma".to_string()],
        );
        assert!(matches!(edit, Edit::Keep), "{edit:?}");
    }

    #[test]
    fn unmerge_puts_the_old_bytes_back_exactly() {
        let before = b"{ \"keep\": true }\n".to_vec();
        let wrote = json!({"keep": true, "mcpServers": {"figma": {"url": "ours"}}});
        // Reformatted since, same content.
        let current = serde_json::to_vec(&wrote).expect("serialize");
        let edit = unmerge(
            &current,
            &Before::File(before.clone()),
            &bytes(&wrote),
            &["figma".to_string()],
        );
        match edit {
            Edit::Replace(restored) => assert_eq!(restored, before),
            other => panic!("expected the old bytes back, got {other:?}"),
        }
    }

    #[test]
    fn unmerge_without_a_record_never_removes_a_file() {
        // A file that held only an empty server map before: without a record,
        // teardown cannot tell, and keeps a file.
        let wrote = json!({"mcpServers": {"figma": {"url": "ours"}}});
        let current = json!({"mcpServers": {"figma": {"url": "ours"}}, "other": 1});
        let edit = unmerge(
            &bytes(&current),
            &Before::Unknown,
            &bytes(&wrote),
            &["figma".to_string()],
        );
        assert_eq!(edit_json(edit), Some(json!({"mcpServers": {}, "other": 1})));
    }
}
