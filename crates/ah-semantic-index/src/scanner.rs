// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Document scanner for discovering project files to index.

use crate::{DocType, DocumentMeta};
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
pub fn scan_documents(config: &ScannerConfig) -> Vec<ScannedDocument> {
    let mut docs = Vec::new();

    // Scan specs/ directory
    let specs_dir = config.root.join("specs");
    if specs_dir.is_dir() {
        scan_directory(&specs_dir, &config.root, &config.ignore_patterns, &mut docs);
    }

    // Scan .ah/memory/ directory
    let memory_dir = config.root.join(".ah/memory");
    if memory_dir.is_dir() {
        scan_directory(
            &memory_dir,
            &config.root,
            &config.ignore_patterns,
            &mut docs,
        );
    }

    // Scan extra paths
    for path in &config.extra_paths {
        let full_path = config.root.join(path);
        if full_path.is_dir() {
            scan_directory(&full_path, &config.root, &config.ignore_patterns, &mut docs);
        }
    }

    debug!(count = docs.len(), "Scanned documents");
    docs
}

fn scan_directory(
    dir: &Path,
    root: &Path,
    ignore_patterns: &[String],
    docs: &mut Vec<ScannedDocument>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();

        // Skip ignored patterns
        if ignore_patterns.iter().any(|p| file_name.contains(p.as_str())) {
            continue;
        }

        if path.is_dir() {
            scan_directory(&path, root, ignore_patterns, docs);
        } else if let Some(doc) = try_scan_file(&path, root) {
            docs.push(doc);
        }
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
}
