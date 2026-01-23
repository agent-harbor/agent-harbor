// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Source-based test discovery using syn.
//!
//! This module provides test discovery by parsing Rust source files directly
//! with the `syn` crate. This approach has several advantages over rustdoc JSON:
//!
//! - No dev-dependency linking issues (works with `#[cfg(test)]` modules)
//! - Faster (no rustdoc compilation needed)
//! - Works offline without nightly Rust
//!
//! # Usage
//!
//! ```no_run
//! use cargo_test_catalog::rust_discovery::{discover_tests_from_source, SourceDiscoveryConfig};
//! use std::path::Path;
//!
//! let config = SourceDiscoveryConfig::default();
//! let tests = discover_tests_from_source(Path::new("src"), &config)?;
//!
//! for test in &tests {
//!     println!("Found test: {} in {}", test.name, test.path);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::{MetadataCommand, Package, Target};
use syn::{Attribute, Item, ItemFn};

use crate::directives::parse_directives;
use crate::test_discovery::{DocComment, SourceLocation, TestAttrs, TestFunction, TestMacroConfig};

/// Configuration for source-based test discovery.
#[derive(Debug, Clone)]
pub struct SourceDiscoveryConfig {
    /// Glob patterns for finding Rust source files.
    pub patterns: Vec<String>,

    /// Glob patterns for excluding files from discovery.
    /// Files matching any of these patterns will be skipped.
    pub exclude_patterns: Vec<String>,

    /// Test macro configuration.
    pub macro_config: TestMacroConfig,

    /// Whether to include `#[cfg(test)]` modules.
    pub include_cfg_test: bool,
}

impl Default for SourceDiscoveryConfig {
    fn default() -> Self {
        Self {
            // Support common Cargo workspace structures:
            // - Root-level crate: src/**/*.rs, tests/**/*.rs
            // - Workspace with crates/: crates/*/src/**/*.rs, crates/*/tests/**/*.rs
            // - Workspace with packages/: packages/*/src/**/*.rs, packages/*/tests/**/*.rs
            // - Test directories: tests/*/src/**/*.rs, tests/*/tests/**/*.rs
            patterns: vec![
                // Root-level crate
                "src/**/*.rs".to_string(),
                "tests/**/*.rs".to_string(),
                // Workspace patterns
                "crates/*/src/**/*.rs".to_string(),
                "crates/*/tests/**/*.rs".to_string(),
                "packages/*/src/**/*.rs".to_string(),
                "packages/*/tests/**/*.rs".to_string(),
                // Test crate directories (common in larger workspaces)
                "tests/*/src/**/*.rs".to_string(),
                "tests/*/tests/**/*.rs".to_string(),
            ],
            // Exclude test fixtures and golden files used for testing the linter itself
            exclude_patterns: vec![
                "**/fixtures/**/*.rs".to_string(),
                "**/golden-test-crate/**/*.rs".to_string(),
            ],
            macro_config: TestMacroConfig::default(),
            include_cfg_test: true,
        }
    }
}

/// A test function discovered from source code.
#[derive(Debug, Clone)]
pub struct SourceTestInfo {
    /// Function name.
    pub name: String,

    /// Full module path (e.g., "crate::module::tests::test_foo").
    pub path: String,

    /// Source file containing the test.
    pub file: PathBuf,

    /// Line number where the test is defined (1-indexed).
    pub line: u32,

    /// Test attributes.
    pub attrs: TestAttrs,

    /// Parsed documentation.
    pub docs: DocComment,
}

/// Minimal metadata describing a Cargo target for lookup purposes.
#[derive(Clone, Debug)]
struct TargetDescriptor {
    name: String,
    kind: String,
}

/// Package-level target metadata for resolving source files to Cargo targets.
#[derive(Clone, Debug)]
struct PackageTargets {
    name: String,
    manifest_dir: PathBuf,
    lib_target: Option<TargetDescriptor>,
    bin_targets: Vec<TargetDescriptor>,
}

/// Lookup index for workspace packages and their targets.
#[derive(Clone, Debug)]
struct PackageTargetIndex {
    packages: Vec<PackageTargets>,
}

/// Resolved Cargo identifiers for a source file.
#[derive(Clone, Debug)]
struct ResolvedTarget {
    package: String,
    target_kind: String,
    target_name: String,
}

impl SourceTestInfo {
    /// Convert to TestFunction for compatibility with existing catalog infrastructure.
    ///
    /// Note: The `id` field uses a hash of the path since we don't have rustdoc IDs.
    pub fn to_test_function(&self) -> TestFunction {
        // Use a hash of the path as a pseudo-ID for source-discovered tests
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.path.hash(&mut hasher);
        let id_hash = (hasher.finish() & 0xFFFFFFFF) as u32;

        TestFunction {
            id: rustdoc_types::Id(id_hash),
            name: self.name.clone(),
            path: self.path.clone(),
            source: Some(SourceLocation {
                file: self.file.clone(),
                line: self.line,
            }),
            attrs: self.attrs.clone(),
            docs: self.docs.clone(),
        }
    }
}

impl TargetDescriptor {
    /// Convert a cargo-metadata target into a simplified descriptor.
    fn from_target(target: &Target) -> Option<Self> {
        let kind = target.kind.first()?.to_string();
        Some(Self {
            name: target.name.clone(),
            kind,
        })
    }
}

impl PackageTargets {
    /// Build package target metadata from Cargo metadata.
    fn from_package(package: &Package) -> Result<Self> {
        let manifest_dir = package
            .manifest_path
            .as_std_path()
            .parent()
            .context("Package manifest missing parent directory")?
            .to_path_buf();
        let manifest_dir = normalized_path(&manifest_dir);

        let mut lib_target = None;
        let mut bin_targets = Vec::new();

        for target in &package.targets {
            if let Some(descriptor) = TargetDescriptor::from_target(target) {
                if is_library_kind(&descriptor.kind) {
                    if lib_target.is_none() {
                        lib_target = Some(descriptor);
                    }
                } else if descriptor.kind == "bin" {
                    bin_targets.push(descriptor);
                }
            }
        }

        Ok(Self {
            name: package.name.clone(),
            manifest_dir,
            lib_target,
            bin_targets,
        })
    }

    fn resolve_target_for_file(&self, file_path: &Path) -> Option<ResolvedTarget> {
        // Only resolve files that live under this package directory.
        if !file_path.starts_with(&self.manifest_dir) {
            return None;
        }

        let relative = file_path.strip_prefix(&self.manifest_dir).ok()?;

        if let Some(test_name) = integration_test_name(relative) {
            return Some(ResolvedTarget::new(&self.name, "test", &test_name));
        }

        if let Some(bin_name) = prefixed_target_name(relative, &["src", "bin"]) {
            return Some(ResolvedTarget::new(&self.name, "bin", &bin_name));
        }

        if let Some(example_name) = prefixed_target_name(relative, &["examples"]) {
            return Some(ResolvedTarget::new(&self.name, "example", &example_name));
        }

        if let Some(bench_name) = prefixed_target_name(relative, &["benches"]) {
            return Some(ResolvedTarget::new(&self.name, "bench", &bench_name));
        }

        if let Some(lib_target) = self.lib_target.as_ref() {
            return Some(ResolvedTarget::new(
                &self.name,
                &lib_target.kind,
                &lib_target.name,
            ));
        }

        self.bin_targets
            .first()
            .map(|target| ResolvedTarget::new(&self.name, &target.kind, &target.name))
    }
}

impl PackageTargetIndex {
    /// Load workspace package metadata via cargo metadata.
    fn load(workspace_path: &Path) -> Result<Self> {
        use std::collections::HashSet;

        let metadata = MetadataCommand::new().current_dir(workspace_path).no_deps().exec()?;
        let workspace_ids: HashSet<_> = metadata.workspace_members.into_iter().collect();
        let mut packages = metadata
            .packages
            .iter()
            .filter(|package| workspace_ids.contains(&package.id))
            .map(PackageTargets::from_package)
            .collect::<Result<Vec<_>>>()?;

        packages.sort_by(|a, b| {
            b.manifest_dir.components().count().cmp(&a.manifest_dir.components().count())
        });

        Ok(Self { packages })
    }

    fn resolve_for_file(&self, file_path: &Path) -> Option<ResolvedTarget> {
        self.packages
            .iter()
            .find_map(|package| package.resolve_target_for_file(file_path))
    }
}

impl ResolvedTarget {
    /// Construct a resolved target from explicit identifiers.
    fn new(package: &str, target_kind: &str, target_name: &str) -> Self {
        Self {
            package: package.to_string(),
            target_kind: target_kind.to_string(),
            target_name: target_name.to_string(),
        }
    }

    /// Fallback target when Cargo metadata is unavailable.
    fn unknown() -> Self {
        Self {
            package: "unknown".to_string(),
            target_kind: "lib".to_string(),
            target_name: "unknown".to_string(),
        }
    }
}

/// Canonicalize a path while preserving the original on failure.
fn normalized_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Determine if a Cargo target kind should be treated as a library.
fn is_library_kind(kind: &str) -> bool {
    matches!(
        kind,
        "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"
    )
}

/// Resolve integration test target names from `tests/` paths.
fn integration_test_name(relative: &Path) -> Option<String> {
    let mut components = relative.components();
    let first = components.next()?;
    if component_str(&first)? != "tests" {
        return None;
    }

    let next = components.next()?;
    target_name_from_component(next)
}

/// Resolve target names from a path prefix (e.g., `src/bin` or `examples`).
fn prefixed_target_name(relative: &Path, prefix: &[&str]) -> Option<String> {
    let mut components = relative.components();
    for expected in prefix {
        let component = components.next()?;
        if component_str(&component)? != *expected {
            return None;
        }
    }

    let next = components.next()?;
    target_name_from_component(next)
}

/// Convert a path component into a Cargo target name.
fn target_name_from_component(component: std::path::Component<'_>) -> Option<String> {
    let raw = component_str(&component)?;
    if raw.ends_with(".rs") {
        let stem = Path::new(&raw).file_stem()?.to_str()?;
        return Some(stem.to_string());
    }
    Some(raw)
}

/// Convert a path component to a UTF-8 string.
fn component_str(component: &std::path::Component<'_>) -> Option<String> {
    component.as_os_str().to_str().map(|value| value.to_string())
}

/// Discover tests from Rust source files in a directory.
///
/// This function walks through source files matching the configured patterns,
/// parses them with `syn`, and extracts test functions with their documentation.
/// Files matching any of the exclusion patterns are skipped.
///
/// Note: Multiple glob patterns may match the same file. This function
/// deduplicates files by their canonical path to avoid processing the same
/// file multiple times.
pub fn discover_tests_from_source(
    root: &Path,
    config: &SourceDiscoveryConfig,
) -> Result<Vec<SourceTestInfo>> {
    use std::collections::HashSet;

    let mut tests = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    // Compile exclusion patterns
    let exclude_matchers: Vec<glob::Pattern> = config
        .exclude_patterns
        .iter()
        .filter_map(|p| glob::Pattern::new(p).ok())
        .collect();

    for pattern in &config.patterns {
        let full_pattern = root.join(pattern);
        let pattern_str = full_pattern.to_str().context("Invalid pattern path encoding")?;

        for entry in glob::glob(pattern_str).context("Invalid glob pattern")? {
            let path = entry.context("Error reading glob entry")?;
            if path.is_file() {
                // Canonicalize path to handle symlinks and deduplicate
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                if seen_files.contains(&canonical) {
                    continue;
                }
                seen_files.insert(canonical);

                // Check if file matches any exclusion pattern
                let relative_path = path.strip_prefix(root).unwrap_or(&path);
                let relative_str = relative_path.to_string_lossy();
                if exclude_matchers
                    .iter()
                    .any(|m| m.matches(&relative_str) || m.matches_path(relative_path))
                {
                    continue;
                }

                match discover_tests_in_file(&path, root, config) {
                    Ok(file_tests) => tests.extend(file_tests),
                    Err(e) => {
                        // Log but don't fail on individual file errors
                        eprintln!("Warning: Failed to parse {}: {}", path.display(), e);
                    }
                }
            }
        }
    }

    // Sort by path for deterministic output
    tests.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(tests)
}

/// Discover tests in a single Rust source file.
fn discover_tests_in_file(
    file_path: &Path,
    root: &Path,
    config: &SourceDiscoveryConfig,
) -> Result<Vec<SourceTestInfo>> {
    let content = fs::read_to_string(file_path)
        .with_context(|| format!("Failed to read {}", file_path.display()))?;

    let syntax = syn::parse_file(&content)
        .with_context(|| format!("Failed to parse {}", file_path.display()))?;

    // Determine the base module path from the file path
    let base_module = file_path_to_module(file_path, root)?;

    let mut tests = Vec::new();
    collect_tests_from_items(
        &syntax.items,
        &base_module,
        file_path,
        config,
        &mut tests,
        &content,
    );

    Ok(tests)
}

/// Convert a file path to a module path.
///
/// Examples:
/// - `src/lib.rs` -> `crate`
/// - `src/foo.rs` -> `crate::foo`
/// - `src/foo/mod.rs` -> `crate::foo`
/// - `src/foo/bar.rs` -> `crate::foo::bar`
/// - `tests/integration.rs` -> `integration`
/// - `crates/foo/src/lib.rs` -> `foo::crate`
/// - `crates/foo/tests/bar.rs` -> `foo::bar`
fn file_path_to_module(file_path: &Path, root: &Path) -> Result<String> {
    let relative = file_path.strip_prefix(root).unwrap_or(file_path);

    let mut components: Vec<String> = relative
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(|s| s.to_string()))
        .collect();

    // Handle the file name - remove or convert to module name
    if let Some(last) = components.last() {
        if last == "mod.rs" || last == "lib.rs" || last == "main.rs" {
            components.pop();
        } else if let Some(stem) = Path::new(last).file_stem() {
            if let Some(stem_str) = stem.to_str() {
                let len = components.len();
                components[len - 1] = stem_str.to_string();
            }
        }
    }

    // Handle workspace patterns: crates/<pkg>/src/ or crates/<pkg>/tests/
    // Also handle packages/<pkg>/ and tests/<pkg>/
    let workspace_dirs = ["crates", "packages"];
    if let Some(first) = components.first() {
        if workspace_dirs.contains(&first.as_str()) && components.len() >= 3 {
            let pkg_name = components[1].clone();
            // Remove workspace dir and package name
            components.drain(0..2);

            // Now handle src/ or tests/ within the package
            if components.first().map(|s| s.as_str()) == Some("src") {
                components.remove(0);
                if components.is_empty() {
                    return Ok(format!("{}::crate", pkg_name));
                }
                return Ok(format!("{}::crate::{}", pkg_name, components.join("::")));
            }

            if components.first().map(|s| s.as_str()) == Some("tests") {
                components.remove(0);
                if components.is_empty() {
                    return Ok(pkg_name);
                }
                return Ok(format!("{}::{}", pkg_name, components.join("::")));
            }

            // Other directories within the package
            return Ok(format!("{}::{}", pkg_name, components.join("::")));
        }
    }

    // Handle tests/<pkg>/ pattern (test crates in tests/ directory)
    if components.first().map(|s| s.as_str()) == Some("tests") && components.len() >= 2 {
        let pkg_name = components[1].clone();
        components.drain(0..2);

        if components.first().map(|s| s.as_str()) == Some("src") {
            components.remove(0);
            if components.is_empty() {
                return Ok(format!("{}::crate", pkg_name));
            }
            return Ok(format!("{}::crate::{}", pkg_name, components.join("::")));
        }

        if components.first().map(|s| s.as_str()) == Some("tests") {
            components.remove(0);
            if components.is_empty() {
                return Ok(pkg_name);
            }
            return Ok(format!("{}::{}", pkg_name, components.join("::")));
        }

        if components.is_empty() {
            return Ok(pkg_name);
        }
        return Ok(format!("{}::{}", pkg_name, components.join("::")));
    }

    // Handle src/ prefix (root-level crate)
    if components.first().map(|s| s.as_str()) == Some("src") {
        components.remove(0);
        if components.is_empty() {
            return Ok("crate".to_string());
        }
        return Ok(format!("crate::{}", components.join("::")));
    }

    // Handle tests/ prefix - integration tests are their own crate
    if components.first().map(|s| s.as_str()) == Some("tests") {
        components.remove(0);
    }

    if components.is_empty() {
        Ok("crate".to_string())
    } else {
        Ok(components.join("::"))
    }
}

/// Recursively collect tests from items.
fn collect_tests_from_items(
    items: &[Item],
    module_path: &str,
    file_path: &Path,
    config: &SourceDiscoveryConfig,
    tests: &mut Vec<SourceTestInfo>,
    source: &str,
) {
    for item in items {
        match item {
            Item::Fn(func) => {
                if let Some(test_info) =
                    extract_test_from_function(func, module_path, file_path, config, source)
                {
                    tests.push(test_info);
                }
            }
            Item::Mod(module) => {
                // Check if this is a #[cfg(test)] module
                let is_cfg_test = has_cfg_test_attr(&module.attrs);

                // Skip cfg(test) modules if not configured to include them
                if is_cfg_test && !config.include_cfg_test {
                    continue;
                }

                // Only process inline modules (with content)
                if let Some((_, items)) = &module.content {
                    let mod_name = module.ident.to_string();
                    let new_path = if module_path.is_empty() {
                        mod_name
                    } else {
                        format!("{}::{}", module_path, mod_name)
                    };
                    collect_tests_from_items(items, &new_path, file_path, config, tests, source);
                }
            }
            _ => {}
        }
    }
}

/// Extract test information from a function if it's a test.
fn extract_test_from_function(
    func: &ItemFn,
    module_path: &str,
    file_path: &Path,
    config: &SourceDiscoveryConfig,
    source: &str,
) -> Option<SourceTestInfo> {
    let attrs = extract_test_attrs(&func.attrs, &config.macro_config)?;

    let name = func.sig.ident.to_string();
    let path = if module_path.is_empty() {
        name.clone()
    } else {
        format!("{}::{}", module_path, name)
    };

    // Find line number by searching for "fn {name}" in source
    // This is approximate but good enough for source location
    let line = find_function_line(source, &name);

    // Extract doc comments
    let docs = extract_doc_comment(&func.attrs, source);

    Some(SourceTestInfo {
        name,
        path,
        file: file_path.to_path_buf(),
        line,
        attrs,
        docs,
    })
}

/// Find the line number where a function is defined.
///
/// Searches for `fn {name}` pattern and returns the 1-indexed line number.
fn find_function_line(source: &str, fn_name: &str) -> u32 {
    let pattern = format!("fn {}", fn_name);
    for (i, line) in source.lines().enumerate() {
        if line.contains(&pattern) {
            return (i + 1) as u32;
        }
    }
    1 // Default to line 1 if not found
}

/// Extract test attributes from a function's attributes.
///
/// Returns `Some(TestAttrs)` if this is a test function, `None` otherwise.
fn extract_test_attrs(attrs: &[Attribute], macro_config: &TestMacroConfig) -> Option<TestAttrs> {
    let mut is_test = false;
    let mut is_ignored = false;
    let mut should_panic = false;
    let mut test_macro = String::new();

    for attr in attrs {
        let path = attr_path_to_string(&attr.meta);

        // Check for test macros
        if let Some(matched_macro) = macro_config.find_matching_macro(&path) {
            is_test = true;
            test_macro = matched_macro.to_string();
        }

        // Check for modifiers
        if path == "ignore" {
            is_ignored = true;
        }
        if path == "should_panic" {
            should_panic = true;
        }
    }

    if is_test {
        Some(TestAttrs {
            is_test,
            is_ignored,
            should_panic,
            test_macro,
        })
    } else {
        None
    }
}

/// Convert an attribute meta path to a string.
fn attr_path_to_string(meta: &syn::Meta) -> String {
    match meta {
        syn::Meta::Path(path) => path_to_string(path),
        syn::Meta::List(list) => path_to_string(&list.path),
        syn::Meta::NameValue(nv) => path_to_string(&nv.path),
    }
}

/// Convert a syn::Path to a string.
fn path_to_string(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|seg| seg.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Check if an attribute list contains `#[cfg(test)]`.
fn has_cfg_test_attr(attrs: &[Attribute]) -> bool {
    for attr in attrs {
        if let syn::Meta::List(list) = &attr.meta {
            if path_to_string(&list.path) == "cfg" {
                let tokens = list.tokens.to_string();
                if tokens.contains("test") {
                    return true;
                }
            }
        }
    }
    false
}

/// Discover tests from source and convert to catalog entries.
///
/// This is a convenience function that combines `discover_tests_from_source`
/// with conversion to `CatalogEntry` format, suitable for use with the
/// `list`, `export`, and other commands.
///
/// # Arguments
///
/// * `workspace_path` - Path to the workspace root.
///
/// # Returns
///
/// A vector of `CatalogEntry` structs representing all discovered tests.
///
/// # Note
///
/// Source-based discovery uses Cargo metadata to populate package and target
/// information when available. If metadata lookup fails, entries fall back
/// to "unknown" package and target values.
///
/// Tests with the same name in the same file (differentiated only by `#[cfg]`
/// attributes) are deduplicated, keeping only the first occurrence. This is
/// necessary because only one cfg'd variant will compile in practice.
pub fn discover_catalog_entries_from_source(
    workspace_path: &Path,
) -> Result<Vec<crate::catalog::CatalogEntry>> {
    use std::collections::HashSet;

    let config = SourceDiscoveryConfig::default();
    let tests = discover_tests_from_source(workspace_path, &config)?;
    let target_index = match PackageTargetIndex::load(workspace_path) {
        Ok(index) => Some(index),
        Err(err) => {
            eprintln!("Warning: failed to load Cargo metadata: {err}");
            None
        }
    };

    // Deduplicate tests by path (file + module path + name)
    // This handles cases where the same test name appears multiple times in a file
    // with different #[cfg] attributes (only one will compile in practice)
    let mut seen_paths: HashSet<String> = HashSet::new();

    let entries: Vec<crate::catalog::CatalogEntry> = tests
        .into_iter()
        .filter(|test| {
            // Use file path + test path as unique key
            let key = format!("{}:{}", test.file.display(), test.path);
            seen_paths.insert(key)
        })
        .map(|test| {
            let test_fn = test.to_test_function();
            let resolved = target_index
                .as_ref()
                .and_then(|index| index.resolve_for_file(&normalized_path(&test.file)))
                .unwrap_or_else(ResolvedTarget::unknown);
            let mut entry = crate::catalog::CatalogEntry::from_test_function(
                test_fn,
                &resolved.package,
                &resolved.target_kind,
                &resolved.target_name,
            );
            // Compute and populate the id_hash for deterministic sharding
            entry.id_hash = Some(entry.compute_id_hash());
            entry
        })
        .collect();

    Ok(entries)
}

/// Extract doc comment from function attributes.
fn extract_doc_comment(attrs: &[Attribute], _source: &str) -> DocComment {
    let mut doc_lines = Vec::new();

    for attr in attrs {
        if let syn::Meta::NameValue(nv) = &attr.meta {
            if path_to_string(&nv.path) == "doc" {
                // Extract the string literal from the doc attribute
                if let syn::Expr::Lit(lit) = &nv.value {
                    if let syn::Lit::Str(s) = &lit.lit {
                        doc_lines.push(s.value());
                    }
                }
            }
        }
    }

    if doc_lines.is_empty() {
        return DocComment::default();
    }

    // Join doc lines and process with existing directive parser
    let raw_docs = doc_lines.join("\n");
    let parse_result = parse_directives(&raw_docs);

    // Extract summary (first non-empty, non-directive line)
    let summary = parse_result.cleaned_docs.as_ref().and_then(|docs| {
        docs.lines().map(|l| l.trim()).find(|l| !l.is_empty()).map(|s| s.to_string())
    });

    DocComment {
        summary,
        details_markdown: parse_result.cleaned_docs,
        raw: Some(raw_docs),
        directives: parse_result.directives,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::File;

    /// Verifies lib.rs maps to "crate" module path.
    #[test]
    fn test_file_path_to_module_lib() {
        let root = Path::new("/project");
        assert_eq!(
            file_path_to_module(Path::new("/project/src/lib.rs"), root).unwrap(),
            "crate"
        );
    }

    /// Verifies nested file paths produce correct module paths.
    #[test]
    fn test_file_path_to_module_nested() {
        let root = Path::new("/project");
        assert_eq!(
            file_path_to_module(Path::new("/project/src/foo/bar.rs"), root).unwrap(),
            "crate::foo::bar"
        );
    }

    /// Verifies mod.rs files map to parent module path.
    #[test]
    fn test_file_path_to_module_mod_rs() {
        let root = Path::new("/project");
        assert_eq!(
            file_path_to_module(Path::new("/project/src/foo/mod.rs"), root).unwrap(),
            "crate::foo"
        );
    }

    /// Verifies integration test files use filename as module.
    #[test]
    fn test_file_path_to_module_tests() {
        let root = Path::new("/project");
        assert_eq!(
            file_path_to_module(Path::new("/project/tests/integration.rs"), root).unwrap(),
            "integration"
        );
    }

    /// Verifies basic #[test] attribute extraction.
    #[test]
    fn test_extract_test_attrs_basic() {
        let code = r#"
            #[test]
            fn my_test() {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let func = match &file.items[0] {
            Item::Fn(f) => f,
            _ => panic!("Expected function"),
        };

        let config = TestMacroConfig::default();
        let attrs = extract_test_attrs(&func.attrs, &config).unwrap();
        assert!(attrs.is_test);
        assert!(!attrs.is_ignored);
        assert!(!attrs.should_panic);
        assert_eq!(attrs.test_macro, "test");
    }

    /// Verifies #[ignore] attribute is detected on tests.
    #[test]
    fn test_extract_test_attrs_ignored() {
        let code = r#"
            #[test]
            #[ignore]
            fn my_test() {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let func = match &file.items[0] {
            Item::Fn(f) => f,
            _ => panic!("Expected function"),
        };

        let config = TestMacroConfig::default();
        let attrs = extract_test_attrs(&func.attrs, &config).unwrap();
        assert!(attrs.is_test);
        assert!(attrs.is_ignored);
    }

    /// Verifies #[tokio::test] macro is recognized as test attribute.
    #[test]
    fn test_extract_test_attrs_tokio() {
        let code = r#"
            #[tokio::test]
            async fn my_test() {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let func = match &file.items[0] {
            Item::Fn(f) => f,
            _ => panic!("Expected function"),
        };

        let config = TestMacroConfig::default();
        let attrs = extract_test_attrs(&func.attrs, &config).unwrap();
        assert!(attrs.is_test);
        assert_eq!(attrs.test_macro, "tokio::test");
    }

    /// Verifies doc comment parsing extracts summary, tags, and owner.
    #[test]
    fn test_extract_doc_comment() {
        let code = r#"
            /// This is a test summary.
            /// @tag smoke
            /// @owner team-a
            ///
            /// More details here.
            #[test]
            fn my_test() {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let func = match &file.items[0] {
            Item::Fn(f) => f,
            _ => panic!("Expected function"),
        };

        let docs = extract_doc_comment(&func.attrs, code);
        assert_eq!(docs.summary, Some("This is a test summary.".to_string()));
        assert_eq!(docs.directives.tags, vec!["smoke"]);
        assert_eq!(docs.directives.owner, Some("team-a".to_string()));
    }

    /// Verifies #[cfg(test)] attribute detection on modules.
    #[test]
    fn test_has_cfg_test_attr() {
        let code = r#"
            #[cfg(test)]
            mod tests {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let module = match &file.items[0] {
            Item::Mod(m) => m,
            _ => panic!("Expected module"),
        };

        assert!(has_cfg_test_attr(&module.attrs));
    }

    /// Verifies regular functions are not identified as tests.
    #[test]
    fn test_not_a_test_function() {
        let code = r#"
            fn regular_function() {}
        "#;
        let file: File = syn::parse_str(code).unwrap();
        let func = match &file.items[0] {
            Item::Fn(f) => f,
            _ => panic!("Expected function"),
        };

        let config = TestMacroConfig::default();
        assert!(extract_test_attrs(&func.attrs, &config).is_none());
    }

    /// Verifies tests inside #[cfg(test)] modules are discovered.
    #[test]
    fn test_discover_tests_in_cfg_test_module() {
        // Test that we can find tests inside #[cfg(test)] modules
        let code = r#"
pub fn production_code() {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that production code works.
    /// @tag unit
    #[test]
    fn test_production() {
        assert!(true);
    }

    #[test]
    #[ignore]
    fn test_ignored() {}
}
"#;
        // Parse directly
        let file: File = syn::parse_str(code).unwrap();

        // Collect tests manually
        let config = SourceDiscoveryConfig::default();
        let mut tests = Vec::new();
        collect_tests_from_items(
            &file.items,
            "crate",
            Path::new("test.rs"),
            &config,
            &mut tests,
            code,
        );

        assert_eq!(tests.len(), 2, "Should find 2 tests in cfg(test) module");

        // Check first test
        let test1 = tests.iter().find(|t| t.name == "test_production").unwrap();
        assert_eq!(test1.path, "crate::tests::test_production");
        assert!(test1.attrs.is_test);
        assert!(!test1.attrs.is_ignored);
        assert_eq!(
            test1.docs.summary,
            Some("Test that production code works.".to_string())
        );
        assert_eq!(test1.docs.directives.tags, vec!["unit"]);

        // Check second test
        let test2 = tests.iter().find(|t| t.name == "test_ignored").unwrap();
        assert!(test2.attrs.is_ignored);
    }

    /// Verifies tests in deeply nested modules have correct paths.
    #[test]
    fn test_nested_modules() {
        let code = r#"
mod outer {
    mod inner {
        #[test]
        fn deeply_nested_test() {}
    }
}
"#;
        let file: File = syn::parse_str(code).unwrap();
        let config = SourceDiscoveryConfig::default();
        let mut tests = Vec::new();
        collect_tests_from_items(
            &file.items,
            "crate",
            Path::new("test.rs"),
            &config,
            &mut tests,
            code,
        );

        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].path, "crate::outer::inner::deeply_nested_test");
    }

    /// Verifies integration tests map to the correct test target name.
    #[test]
    fn test_resolve_integration_test_target() {
        let package = PackageTargets {
            name: "sample".to_string(),
            manifest_dir: PathBuf::from("/repo/crates/sample"),
            lib_target: Some(TargetDescriptor {
                name: "sample".to_string(),
                kind: "lib".to_string(),
            }),
            bin_targets: vec![],
        };

        let file_path = Path::new("/repo/crates/sample/tests/foo/bar.rs");
        let resolved = package.resolve_target_for_file(file_path).unwrap();

        assert_eq!(resolved.package, "sample");
        assert_eq!(resolved.target_kind, "test");
        assert_eq!(resolved.target_name, "foo");
    }

    /// Verifies bin targets are derived from src/bin directory paths.
    #[test]
    fn test_resolve_bin_target_from_path() {
        let package = PackageTargets {
            name: "sample".to_string(),
            manifest_dir: PathBuf::from("/repo/crates/sample"),
            lib_target: Some(TargetDescriptor {
                name: "sample".to_string(),
                kind: "lib".to_string(),
            }),
            bin_targets: vec![TargetDescriptor {
                name: "tool".to_string(),
                kind: "bin".to_string(),
            }],
        };

        let file_path = Path::new("/repo/crates/sample/src/bin/tool/main.rs");
        let resolved = package.resolve_target_for_file(file_path).unwrap();

        assert_eq!(resolved.package, "sample");
        assert_eq!(resolved.target_kind, "bin");
        assert_eq!(resolved.target_name, "tool");
    }

    /// Verifies bin-only crates fall back to the first bin target.
    #[test]
    fn test_resolve_bin_only_package() {
        let package = PackageTargets {
            name: "binonly".to_string(),
            manifest_dir: PathBuf::from("/repo/crates/binonly"),
            lib_target: None,
            bin_targets: vec![TargetDescriptor {
                name: "binonly".to_string(),
                kind: "bin".to_string(),
            }],
        };

        let file_path = Path::new("/repo/crates/binonly/src/main.rs");
        let resolved = package.resolve_target_for_file(file_path).unwrap();

        assert_eq!(resolved.package, "binonly");
        assert_eq!(resolved.target_kind, "bin");
        assert_eq!(resolved.target_name, "binonly");
    }
}
