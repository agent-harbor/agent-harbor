// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Document scanner for discovering project files to index.

use crate::{DocType, DocumentMeta};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tracing::debug;

/// Configuration for the document scanner.
#[derive(Debug, Clone)]
pub struct ScannerConfig {
    /// Root directory to scan from (typically the repo root).
    pub root: PathBuf,
    /// Additional paths to scan (relative to root).
    pub extra_paths: Vec<PathBuf>,
    /// Paths to ignore.
    pub ignore_patterns: Vec<String>,
    /// Directory containing Dash/Zeal docsets (e.g., $DASHT_DOCSETS_DIR).
    pub docsets_dir: Option<PathBuf>,
    /// The roots of the workspace's other repositories: a file whose real
    /// path is inside one of them is that repository's document, and is not
    /// listed here (SI-AREQ4).
    pub other_repositories: Vec<PathBuf>,
}

impl ScannerConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            extra_paths: vec![],
            ignore_patterns: vec![
                "node_modules".to_string(),
                "target".to_string(),
                ".git".to_string(),
                ".yarn".to_string(),
            ],
            docsets_dir: None,
            other_repositories: vec![],
        }
    }
}

/// A discovered document ready for indexing.
#[derive(Debug)]
pub struct ScannedDocument {
    pub meta: DocumentMeta,
    pub content: String,
}

/// Scan project directories for indexable documents.
///
/// Each document is listed once, under its real path (SI-AREQ4): a file reached
/// through a symbolic link to a directory of the repository, such as
/// `specs/Public` pointing back at `specs/`, is the file it links to, and a
/// directory is read once however many links reach it, so a link that points
/// at one of its own ancestors does not recurse. A file outside the root
/// reached through a link keeps the path it was found at. Directories are read
/// in name order, so the result does not depend on the filesystem.
pub fn scan_documents(config: &ScannerConfig) -> Vec<ScannedDocument> {
    scan(config).docs
}

/// The walk of [`scan_documents`], with its counters.
fn scan(config: &ScannerConfig) -> Scan<'_> {
    let mut scan = Scan {
        root: &config.root,
        canonical_root: config.root.canonicalize().ok(),
        ignore_patterns: &config.ignore_patterns,
        other_roots: config
            .other_repositories
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .collect(),
        visited_dirs: HashSet::new(),
        seen_files: HashSet::new(),
        dirs_read: 0,
        docs: Vec::new(),
    };

    // specs/, then the memory directory, then the configured extra paths.
    let dirs = [PathBuf::from("specs"), PathBuf::from(".ah/memory")]
        .into_iter()
        .chain(config.extra_paths.iter().cloned());
    for dir in dirs {
        let full_path = config.root.join(dir);
        if full_path.is_dir() {
            scan.directory(&full_path);
        }
    }

    debug!(
        count = scan.docs.len(),
        dirs_read = scan.dirs_read,
        "Scanned documents"
    );
    scan
}

/// The state of one [`scan_documents`] walk.
struct Scan<'a> {
    root: &'a Path,
    /// `None` when the root cannot be resolved; paths then stay as found.
    canonical_root: Option<PathBuf>,
    ignore_patterns: &'a [String],
    /// The real roots of the workspace's other repositories.
    other_roots: Vec<PathBuf>,
    /// Canonical paths of the directories already read.
    visited_dirs: HashSet<PathBuf>,
    /// Canonical paths of the files already listed.
    seen_files: HashSet<PathBuf>,
    /// Directories listed: each real directory once, however many links reach
    /// it.
    dirs_read: usize,
    docs: Vec<ScannedDocument>,
}

impl Scan<'_> {
    fn directory(&mut self, dir: &Path) {
        // A directory that cannot be resolved (a dangling link) is skipped,
        // like one that cannot be read.
        let Ok(canonical) = dir.canonicalize() else {
            return;
        };
        if self.belongs_elsewhere(&canonical) || !self.visited_dirs.insert(canonical) {
            return; // another repository's, or reached again through a link
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        self.dirs_read += 1;
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();

        for path in paths {
            let file_name = path.file_name().unwrap_or_default().to_string_lossy();

            // Skip ignored patterns
            if self.ignore_patterns.iter().any(|p| file_name.contains(p.as_str())) {
                continue;
            }

            if path.is_dir() {
                self.directory(&path);
            } else if let Some(doc) = self.file(&path) {
                self.docs.push(doc);
            }
        }
    }

    fn file(&mut self, path: &Path) -> Option<ScannedDocument> {
        let canonical = path.canonicalize().ok()?;
        if self.belongs_elsewhere(&canonical) {
            return None; // listed by the repository it is in
        }
        // The real path when the file is inside the repository, else the path
        // it was found at.
        let listed = match &self.canonical_root {
            Some(root) if canonical.starts_with(root) => {
                self.root.join(canonical.strip_prefix(root).ok()?)
            }
            _ => path.to_path_buf(),
        };
        let doc = try_scan_file(&listed, self.root)?;
        // Marked seen only once it is a document, so that a file skipped for
        // its name under one path is not hidden under another.
        self.seen_files.insert(canonical).then_some(doc)
    }

    /// Whether the real path `canonical` is in another repository of the
    /// workspace: the repository whose root is the longest prefix of it is
    /// not this one. So a repository checked out inside another is its own,
    /// and this repository's files are its own when it is inside another.
    fn belongs_elsewhere(&self, canonical: &Path) -> bool {
        let depth = |root: &Path| root.components().count();
        let own = self
            .canonical_root
            .as_deref()
            .filter(|root| canonical.starts_with(root))
            .map(depth);
        self.other_roots
            .iter()
            .filter(|root| canonical.starts_with(root))
            .map(|root| depth(root))
            .max()
            .is_some_and(|other| own.is_none_or(|own| other > own))
    }
}

fn try_scan_file(path: &Path, root: &Path) -> Option<ScannedDocument> {
    let extension = path.extension()?.to_str()?;
    let rel_path = path.strip_prefix(root).ok()?;
    let rel_str = rel_path.to_string_lossy().to_string();

    let doc_type = classify_doc_type(&rel_str, extension)?;

    let content = std::fs::read_to_string(path).ok()?;
    if content.trim().is_empty() {
        return None;
    }

    let title = extract_title(&content, &rel_str);
    let last_modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();

    Some(ScannedDocument {
        meta: DocumentMeta {
            id: rel_str.clone(),
            source_path: rel_str,
            doc_type,
            title,
            last_modified,
            tags: vec![],
        },
        content,
    })
}

fn classify_doc_type(rel_path: &str, extension: &str) -> Option<DocType> {
    // Normalize to forward slashes so pattern matching works on all platforms.
    let rel_path = &rel_path.replace('\\', "/");

    // Memory files
    if rel_path.starts_with(".ah/memory") {
        return Some(DocType::Memory);
    }

    match extension {
        "md" => {
            if rel_path.contains("specs/") {
                Some(DocType::Spec)
            } else {
                Some(DocType::CodeDoc)
            }
        }
        "org" => {
            if rel_path.ends_with(".milestones.org") || rel_path.ends_with(".plan.org") {
                Some(DocType::Milestone)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn extract_title(content: &str, fallback: &str) -> String {
    // Try markdown title (# Title)
    for line in content.lines().take(10) {
        let trimmed = line.trim();
        if let Some(title) = trimmed.strip_prefix("# ") {
            return title.trim().to_string();
        }
        // Try YAML frontmatter title
        if let Some(title) = trimmed.strip_prefix("title:") {
            return title.trim().trim_matches('"').to_string();
        }
        // Try org-mode title
        if let Some(title) = trimmed.strip_prefix("#+TITLE:") {
            return title.trim().to_string();
        }
    }
    // Fallback to filename
    Path::new(fallback)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_scan_documents_finds_md_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Create specs/ with a markdown file
        fs::create_dir_all(root.join("specs")).unwrap();
        fs::write(
            root.join("specs/design.md"),
            "# Design Document\n\nSome design content.",
        )
        .unwrap();

        // Create .ah/memory/ with a memory file
        fs::create_dir_all(root.join(".ah/memory")).unwrap();
        fs::write(
            root.join(".ah/memory/notes.md"),
            "# Notes\n\nSome memory notes.",
        )
        .unwrap();

        let config = ScannerConfig::new(root);
        let docs = scan_documents(&config);

        assert_eq!(docs.len(), 2);

        let spec_doc = docs.iter().find(|d| d.meta.doc_type == DocType::Spec);
        assert!(spec_doc.is_some());
        assert_eq!(spec_doc.unwrap().meta.title, "Design Document");

        let memory_doc = docs.iter().find(|d| d.meta.doc_type == DocType::Memory);
        assert!(memory_doc.is_some());
        assert_eq!(memory_doc.unwrap().meta.title, "Notes");
    }

    #[test]
    fn test_classify_doc_type() {
        assert_eq!(
            classify_doc_type("specs/design.md", "md"),
            Some(DocType::Spec)
        );
        assert_eq!(classify_doc_type("README.md", "md"), Some(DocType::CodeDoc));
        assert_eq!(
            classify_doc_type(".ah/memory/notes.md", "md"),
            Some(DocType::Memory)
        );
        assert_eq!(
            classify_doc_type("specs/CLI.milestones.org", "org"),
            Some(DocType::Milestone)
        );
        assert_eq!(
            classify_doc_type("specs/plan.plan.org", "org"),
            Some(DocType::Milestone)
        );
        assert_eq!(classify_doc_type("specs/random.org", "org"), None);
        assert_eq!(classify_doc_type("src/main.rs", "rs"), None);
    }

    #[test]
    fn test_extract_title_markdown() {
        assert_eq!(
            extract_title("# My Title\n\nContent here.", "fallback.md"),
            "My Title"
        );
    }

    #[test]
    fn test_extract_title_yaml_frontmatter() {
        assert_eq!(
            extract_title("title: \"My Doc\"\n---\nContent.", "fallback.md"),
            "My Doc"
        );
    }

    #[test]
    fn test_extract_title_org_mode() {
        assert_eq!(
            extract_title("#+TITLE: Org Title\n\nContent.", "fallback.org"),
            "Org Title"
        );
    }

    #[test]
    fn test_extract_title_fallback() {
        assert_eq!(
            extract_title("No title line here.\nJust content.", "my-document.md"),
            "my-document"
        );
    }

    #[test]
    fn test_scan_ignores_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("specs")).unwrap();
        fs::write(root.join("specs/empty.md"), "   \n  \n").unwrap();
        fs::write(root.join("specs/notempty.md"), "# Real\n\nContent.").unwrap();

        let config = ScannerConfig::new(root);
        let docs = scan_documents(&config);

        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].meta.title, "Real");
    }

    #[test]
    fn test_scan_ignores_target_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("specs")).unwrap();
        fs::create_dir_all(root.join("specs/target")).unwrap();
        fs::write(root.join("specs/good.md"), "# Good\n\nContent.").unwrap();
        fs::write(
            root.join("specs/target/bad.md"),
            "# Bad\n\nShould be ignored.",
        )
        .unwrap();

        let config = ScannerConfig::new(root);
        let docs = scan_documents(&config);

        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].meta.title, "Good");
    }

    /// SIE2: the `specs/Public` link of this repository points back at
    /// `specs/`. Followed naively it lists every document once per level of
    /// recursion until the OS refuses the path.
    #[cfg(unix)]
    #[test]
    fn a_mirror_link_lists_each_document_once_under_its_real_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("specs/sub")).unwrap();
        fs::write(root.join("specs/a.md"), "# A\n").unwrap();
        fs::write(root.join("specs/sub/b.md"), "# B\n").unwrap();
        // A link back at an ancestor (a loop) and a second link to a sibling.
        std::os::unix::fs::symlink(".", root.join("specs/Public")).unwrap();
        std::os::unix::fs::symlink("sub", root.join("specs/also-sub")).unwrap();
        // A second name for a file.
        std::os::unix::fs::symlink("a.md", root.join("specs/Alias.md")).unwrap();

        let config = ScannerConfig::new(root);
        let walk = scan(&config);
        let mut paths: Vec<String> = walk.docs.into_iter().map(|d| d.meta.source_path).collect();
        paths.sort();
        assert_eq!(paths, ["specs/a.md", "specs/sub/b.md"]);
        // specs/ and specs/sub/, each read once: without the check of visited
        // directories the loop is walked until the OS refuses the path, and
        // only the deduplication of files hides it.
        assert_eq!(walk.dirs_read, 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_outside_the_root_keeps_the_path_it_was_found_at() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("ext.md"), "# Ext\n").unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("specs")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("ext.md"),
            dir.path().join("specs/ext.md"),
        )
        .unwrap();
        // A dangling link is skipped, not an error.
        std::os::unix::fs::symlink("missing", dir.path().join("specs/gone")).unwrap();

        let docs = scan_documents(&ScannerConfig::new(dir.path()));
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].meta.source_path, "specs/ext.md");
    }
}
