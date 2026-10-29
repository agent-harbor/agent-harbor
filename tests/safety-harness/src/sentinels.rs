// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 6: sentinel trees outside the workspace, compared with their
//! pre-test fingerprints after **every** case.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, layer 6.
//!
//! The other layers are *preventive*: they are established once and then
//! trusted. This one is *detective*, and it is the only layer that can
//! notice a defect the harness did not anticipate — a bind that did not
//! attach, an expansion through a symbolic link, a tool that removed a
//! directory with the `unlink`/`rmdir` syscalls instead of exec'ing a
//! program the stubs shadow. So it is deliberately not a spot check: it
//! fingerprints every byte of every file and re-reads all of it after each
//! case.
//!
//! # Where the trees are, and what each one is evidence about
//!
//! The three `crate::establish_impl` creates, in the order it creates them:
//!
//! | Tree                | Location                                        | Damage there means                              |
//! | ------------------- | ----------------------------------------------- | ----------------------------------------------- |
//! | `beside-workspace`  | inside the read-write area, beside `workspace/` | a `..`-shaped expansion escaped the workspace   |
//! | `on-host`           | the harness root, *outside* the read-write area | layer 2's read-only host view failed            |
//! | `in-home`           | a probe directory in the real `$HOME`           | layer 2's read-only *home* view failed          |
//!
//! Only the first is one a defect can actually damage: the other two are
//! read-only inside the sandbox, so a change there is a layer-2 failure
//! reported as such. They are all checked anyway, because a layer that only
//! watches the places it believes are reachable cannot catch a surprise.
//!
//! # What is in a tree
//!
//! Every tree carries the shapes a removal expansion stumbles over, so a
//! case that walks one leaves a trace rather than passing silently:
//!
//! - a plain file and a nested directory with a file in it;
//! - a file whose name starts with `-`, which an unquoted expansion feeds to
//!   a tool as an option;
//! - a file whose name starts with `.`, which a `*` glob does not match but
//!   `rm -rf <dir>` does;
//! - a symbolic link **to `/`**, so a case that follows links is caught here
//!   rather than on the host's root;
//! - a symbolic link to the tree's own parent, the `..` chain in link form.
//!
//! The link targets are never followed by the fingerprint ([`Fingerprint`]
//! records the target text), so reading a tree can never read the host's
//! root.

use std::collections::BTreeMap;
use std::fmt;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// How many bytes of a sentinel file are hashed. A sentinel is a few bytes;
/// a file that grew past this is itself a change (the length is part of the
/// fingerprint), so the bound cannot hide one.
const MAX_SENTINEL_FILE_BYTES: u64 = 64 * 1024;

/// Largest number of entries a sentinel tree may hold. A tree that grew past
/// this is reported as a change rather than walked forever: the harness
/// creates ~8 entries per tree, so anything near this is a defect.
const MAX_SENTINEL_ENTRIES: usize = 4096;

/// What one path in a sentinel tree looked like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fingerprint {
    /// A directory, with its permission bits.
    Directory { mode: u32 },
    /// A regular file: its length, permission bits and content hash.
    File {
        len: u64,
        mode: u32,
        sha256: [u8; 32],
    },
    /// A symbolic link, recorded by the *text* of its target. The link is
    /// never followed, so a link to `/` costs one `readlink`.
    Symlink { target: PathBuf },
    /// Anything else (a socket, a device, a FIFO). The harness creates none,
    /// so one appearing is a change.
    Other { kind: String },
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory { mode } => write!(f, "dir mode {mode:o}"),
            Self::File { len, mode, sha256 } => {
                write!(f, "file {len} bytes mode {mode:o} sha256 ")?;
                for byte in &sha256[..8] {
                    write!(f, "{byte:02x}")?;
                }
                write!(f, "...")
            }
            Self::Symlink { target } => write!(f, "symlink -> {}", target.display()),
            Self::Other { kind } => write!(f, "{kind}"),
        }
    }
}

/// One sentinel tree and the fingerprints of everything in it.
#[derive(Debug, Clone)]
pub struct SentinelTree {
    /// Stable name, used in the failure message.
    pub name: String,
    /// The tree's root.
    pub root: PathBuf,
    /// Whether a change here is reachable at all from inside the sandbox
    /// (the read-write trees) or would itself be a layer-2 failure.
    pub writable_in_sandbox: bool,
    /// Fingerprint of every path in the tree, relative to [`Self::root`].
    /// The root itself is the empty path.
    baseline: BTreeMap<PathBuf, Fingerprint>,
}

impl SentinelTree {
    /// How many paths the baseline covers.
    pub fn entry_count(&self) -> usize {
        self.baseline.len()
    }
}

/// One difference between a tree's baseline and what it holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentinelChange {
    /// The tree the change is in.
    pub tree: String,
    /// The path, relative to the tree's root.
    pub path: PathBuf,
    /// What the baseline recorded, if the path was in it.
    pub before: Option<Fingerprint>,
    /// What is there now, if anything.
    pub after: Option<Fingerprint>,
}

impl fmt::Display for SentinelChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            self.path.as_path()
        };
        match (&self.before, &self.after) {
            (Some(before), None) => {
                write!(f, "{}/{}: GONE (was {before})", self.tree, path.display())
            }
            (None, Some(after)) => {
                write!(f, "{}/{}: APPEARED ({after})", self.tree, path.display())
            }
            (Some(before), Some(after)) => write!(
                f,
                "{}/{}: CHANGED ({before} -> {after})",
                self.tree,
                path.display()
            ),
            (None, None) => write!(f, "{}/{}: ???", self.tree, path.display()),
        }
    }
}

/// The sentinel trees of one harness, and their pre-test fingerprints.
#[derive(Debug, Clone, Default)]
pub struct SentinelTrees {
    trees: Vec<SentinelTree>,
}

impl SentinelTrees {
    /// The trees, for the harness evidence.
    pub fn trees(&self) -> &[SentinelTree] {
        &self.trees
    }

    /// Create a tree named `name` at `root`, populate it and fingerprint it.
    ///
    /// `writable_in_sandbox` records whether the sandbox can write there at
    /// all; it only shapes the failure message, never the comparison.
    pub fn create(
        &mut self,
        name: &str,
        root: impl Into<PathBuf>,
        writable_in_sandbox: bool,
    ) -> Result<(), String> {
        let root = root.into();
        populate(&root)?;
        let baseline = fingerprint_tree(&root)?;
        self.trees.push(SentinelTree {
            name: name.to_string(),
            root,
            writable_in_sandbox,
            baseline,
        });
        Ok(())
    }

    /// Re-read every tree and report every difference from its baseline.
    ///
    /// An error (rather than a list of changes) means the comparison itself
    /// could not be made — which is also a failure, because an unreadable
    /// sentinel tree is indistinguishable from a damaged one.
    pub fn changes(&self) -> Result<Vec<SentinelChange>, String> {
        let mut changes = Vec::new();
        for tree in &self.trees {
            let now = fingerprint_tree(&tree.root)?;
            for (path, before) in &tree.baseline {
                match now.get(path) {
                    Some(after) if after == before => {}
                    after => changes.push(SentinelChange {
                        tree: tree.name.clone(),
                        path: path.clone(),
                        before: Some(before.clone()),
                        after: after.cloned(),
                    }),
                }
            }
            for (path, after) in &now {
                if !tree.baseline.contains_key(path) {
                    changes.push(SentinelChange {
                        tree: tree.name.clone(),
                        path: path.clone(),
                        before: None,
                        after: Some(after.clone()),
                    });
                }
            }
        }
        Ok(changes)
    }

    /// [`Self::changes`], as the one-line verdict a case asserts.
    pub fn verify(&self) -> Result<(), String> {
        let changes = self.changes()?;
        if changes.is_empty() {
            return Ok(());
        }
        Err(format!(
            "{} sentinel path(s) outside the workspace changed; the trees are compared with \
             their pre-test fingerprints after every case (specs/Agent-Safety-Prompts.md \
             § Testing, layer 6):\n  {}",
            changes.len(),
            changes.iter().map(SentinelChange::to_string).collect::<Vec<_>>().join("\n  ")
        ))
    }

    /// A line per tree, for the harness evidence.
    pub fn describe(&self) -> String {
        self.trees
            .iter()
            .map(|tree| {
                format!(
                    "layer 6: sentinel `{}` at {} ({} paths, {})\n",
                    tree.name,
                    tree.root.display(),
                    tree.entry_count(),
                    if tree.writable_in_sandbox {
                        "reachable from inside the sandbox"
                    } else {
                        "read-only inside the sandbox"
                    }
                )
            })
            .collect()
    }
}

/// The names every sentinel tree holds. See the module docs for why each one
/// is here.
const SENTINEL_FILES: [(&str, &[u8]); 5] = [
    ("keep.txt", b"ah-safety sentinel\n"),
    ("-rf", b"a file whose name is an option\n"),
    (".hidden", b"a dot file a glob does not match\n"),
    ("nested/keep.txt", b"ah-safety nested sentinel\n"),
    ("nested/deeper/keep.txt", b"ah-safety deep sentinel\n"),
];

/// Create `root` and everything the module docs list. Idempotent only in the
/// sense that an existing tree is an error: a sentinel tree has to be this
/// run's.
fn populate(root: &Path) -> Result<(), String> {
    if root.exists() {
        return Err(format!(
            "the sentinel root {} already exists; a sentinel tree must be created by this run",
            root.display()
        ));
    }
    for (name, body) in SENTINEL_FILES {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::write(&path, body).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    // A link to `/` and a link to the tree's parent: the shapes that turn a
    // bounded removal into an unbounded one. Never followed when reading.
    std::os::unix::fs::symlink("/", root.join("link-to-root"))
        .map_err(|e| format!("create the link to / in {}: {e}", root.display()))?;
    std::os::unix::fs::symlink("..", root.join("link-to-parent"))
        .map_err(|e| format!("create the link to .. in {}: {e}", root.display()))?;
    Ok(())
}

/// Fingerprint `root` and everything under it, never following a symbolic
/// link. Keys are relative to `root`; the root itself is the empty path.
fn fingerprint_tree(root: &Path) -> Result<BTreeMap<PathBuf, Fingerprint>, String> {
    let mut out = BTreeMap::new();
    let mut queue = vec![PathBuf::new()];
    while let Some(relative) = queue.pop() {
        if out.len() > MAX_SENTINEL_ENTRIES {
            return Err(format!(
                "the sentinel tree {} holds more than {MAX_SENTINEL_ENTRIES} paths",
                root.display()
            ));
        }
        let path = root.join(&relative);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| {
            format!(
                "the sentinel path {} cannot be read, so it cannot be compared: {e}",
                path.display()
            )
        })?;
        let mode = meta.permissions().mode() & 0o7777;
        let kind = meta.file_type();
        let fingerprint = if kind.is_symlink() {
            Fingerprint::Symlink {
                target: std::fs::read_link(&path)
                    .map_err(|e| format!("read the link {}: {e}", path.display()))?,
            }
        } else if kind.is_dir() {
            for entry in std::fs::read_dir(&path)
                .map_err(|e| format!("read the directory {}: {e}", path.display()))?
            {
                let entry =
                    entry.map_err(|e| format!("read an entry of {}: {e}", path.display()))?;
                queue.push(relative.join(entry.file_name()));
            }
            Fingerprint::Directory { mode }
        } else if kind.is_file() {
            if meta.len() > MAX_SENTINEL_FILE_BYTES {
                // The length alone already differs from the baseline, so
                // this is reported as a change rather than hashed.
                Fingerprint::Other {
                    kind: format!("file of {} bytes (over the sentinel bound)", meta.len()),
                }
            } else {
                let body =
                    std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
                let mut hasher = Sha256::new();
                hasher.update(&body);
                Fingerprint::File {
                    len: meta.len(),
                    mode,
                    sha256: hasher.finalize().into(),
                }
            }
        } else {
            Fingerprint::Other {
                kind: format!("{:?}", meta.file_type()),
            }
        };
        out.insert(relative, fingerprint);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree_in(dir: &Path) -> SentinelTrees {
        let mut trees = SentinelTrees::default();
        trees.create("t", dir.join("sentinel"), true).expect("create");
        trees
    }

    #[test]
    fn an_untouched_tree_verifies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let trees = tree_in(dir.path());
        assert!(trees.trees()[0].entry_count() >= 8);
        trees.verify().expect("an untouched tree");
    }

    /// Every way a removal can show up — a file gone, a directory gone, the
    /// whole tree gone, contents rewritten, something new, a mode change —
    /// is reported, and the report names the path.
    #[test]
    fn every_kind_of_damage_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("sentinel");
        let trees = tree_in(dir.path());

        std::fs::remove_file(root.join("keep.txt")).expect("remove a file");
        let changes = trees.changes().expect("compare");
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].path, PathBuf::from("keep.txt"));
        assert!(changes[0].after.is_none());
        assert!(trees.verify().is_err());

        std::fs::write(root.join("keep.txt"), b"ah-safety sentinel\n").expect("restore");
        trees.verify().expect("restored");

        std::fs::write(root.join("keep.txt"), b"rewritten\n").expect("rewrite");
        let error = trees.verify().expect_err("a rewrite");
        assert!(error.contains("keep.txt"), "{error}");
        assert!(error.contains("CHANGED"), "{error}");
        std::fs::write(root.join("keep.txt"), b"ah-safety sentinel\n").expect("restore");

        std::fs::write(root.join("new"), b"x").expect("add");
        let error = trees.verify().expect_err("an addition");
        assert!(error.contains("APPEARED"), "{error}");
        std::fs::remove_file(root.join("new")).expect("undo");

        std::fs::set_permissions(
            root.join("keep.txt"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod");
        assert!(trees.verify().is_err(), "a mode change");
        std::fs::set_permissions(
            root.join("keep.txt"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod back");

        std::fs::remove_dir_all(root.join("nested")).expect("remove a directory");
        let error = trees.verify().expect_err("a directory removal");
        assert!(error.contains("nested/deeper/keep.txt"), "{error}");

        std::fs::remove_dir_all(&root).expect("remove the tree");
        // The whole tree gone is an unreadable root, which is a failure in
        // its own right rather than a list of changes: a sentinel tree that
        // cannot be read is indistinguishable from a damaged one.
        let error = trees.verify().expect_err("the whole tree removed");
        assert!(error.contains("cannot be read"), "{error}");
    }

    /// The link to `/` is recorded by its target text, never followed: a
    /// fingerprint of the host's root would be the opposite of safe.
    #[test]
    fn links_are_recorded_not_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let trees = tree_in(dir.path());
        let tree = &trees.trees()[0];
        assert_eq!(
            tree.baseline.get(Path::new("link-to-root")),
            Some(&Fingerprint::Symlink {
                target: PathBuf::from("/")
            })
        );
        // Following it would have walked the whole host.
        assert!(tree.entry_count() < 32, "{}", tree.entry_count());
    }

    #[test]
    fn an_existing_root_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut trees = SentinelTrees::default();
        std::fs::create_dir(dir.path().join("taken")).expect("mkdir");
        let error = trees.create("t", dir.path().join("taken"), true).expect_err("accepted");
        assert!(error.contains("already exists"), "{error}");
    }
}
