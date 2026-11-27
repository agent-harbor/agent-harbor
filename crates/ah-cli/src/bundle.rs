// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah bundle` — pack a named context bundle.
//!
//! A named bundle is declared under `[bundles.<name>]` in configuration
//! (include globs, optional primer, header, format, max-tokens) and packs
//! into a single review/context artifact: primer files in declared order,
//! then the include set. Packing is implemented natively in Rust (glob-expand
//! the patterns, then concatenate the files with per-file headers) — there is
//! no external `repomix` dependency.
//!
//! `ah bundle --list` enumerates all configured bundles.

use crate::config::Config;
use ah_config_types::bundles::{BundleConfig, BundleFormat, BundlesConfig};
use anyhow::{Context, Result};
use clap::Args;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tracing::warn;

/// Arguments for the `ah bundle` command.
#[derive(Args, Clone)]
#[command(
    about = "Pack a named context bundle",
    after_help = r#"EXAMPLES:
    # Pack the bundle into the default cache dir (.ah/bundles/)
    ah bundle commercial-model

    # Emit to stdout (pipe into ah ask)
    ah bundle webui --stdout | ah ask "Review this"

    # Attach a bundle to a question
    ah ask --attach-bundle commercial-model "Review the seat-charge model"

    # List all configured bundles
    ah bundle --list

    # Glob selection — pack all bundles matching the pattern
    ah bundle "spec-*"

CONFIGURATION:
    Declare bundles in .agents/config.toml (repo scope) or
    ~/.config/agent-harbor/config.toml (user scope):

    [bundles.commercial-model]
    include    = ["specs/Billing*.md", "crates/ah-billing/**"]
    primer     = ["specs/Glossary.md"]
    header     = "Commercial model — specs + implementation"
    format     = "markdown"
    max-tokens = 120000
"#
)]
pub struct BundleArgs {
    /// Bundle name (or glob pattern selecting multiple bundles).
    ///
    /// Matches against names declared in `[bundles.*]` config sections.
    /// Omit when `--list` is given.
    #[arg(value_name = "NAME")]
    pub name: Option<String>,

    /// List all configured bundles (name, include globs, size) and exit.
    #[arg(long, conflicts_with = "name")]
    pub list: bool,

    /// Write the packed bundle to FILE.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with = "out_dir",
        conflicts_with = "stdout"
    )]
    pub out: Option<PathBuf>,

    /// Write to DIR/<name>.<ext> (default: .ah/bundles/).
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with = "out",
        conflicts_with = "stdout"
    )]
    pub out_dir: Option<PathBuf>,

    /// Emit the packed bundle to stdout instead of a file.
    #[arg(long, conflicts_with = "out", conflicts_with = "out_dir")]
    pub stdout: bool,

    /// Output format: `markdown` (default) or `xml`. Overrides config.
    #[arg(long, value_name = "FMT")]
    pub format: Option<BundleFormat>,

    /// Single-submission token budget (soft limit). Warn + split above.
    /// Overrides the bundle's configured `max-tokens`.
    #[arg(long, value_name = "N")]
    pub max_tokens: Option<u64>,
}

impl BundleArgs {
    /// Execute the `ah bundle` command.
    ///
    /// `repo` is the global `--repo` flag. The bundle's `include` and `primer`
    /// patterns are relative to the repository its configuration is read
    /// from: `--repo` when given, otherwise the nearest version-control root
    /// at or above the working directory (`specs/Configuration.md`
    /// § "Repository discovery"), never the working directory itself.
    pub async fn run(self, config: &Config, repo: Option<&str>) -> Result<()> {
        let bundles = config.bundles().cloned().unwrap_or_default();

        if self.list {
            return self.run_list(&bundles);
        }

        let repo_root = bundle_repo_root(repo)?;

        let name_glob = self
            .name
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("bundle name required (or use --list)"))?;

        let selected = select_bundles_by_glob(name_glob, &bundles)?;

        if selected.is_empty() {
            anyhow::bail!(
                "no bundle matched {:?}; use `ah bundle --list` to see configured bundles",
                name_glob
            );
        }

        // Every selected bundle is checked before any is packed, so a refused
        // selection writes nothing at all.
        refuse_unmatched_patterns(
            selected.iter().map(|(name, cfg)| (name.as_str(), *cfg)),
            &repo_root,
        )?;

        for (bundle_name, bundle_config) in &selected {
            let output = pack_bundle(
                bundle_name,
                bundle_config,
                &repo_root,
                self.format,
                self.max_tokens,
            )?;
            self.write_output(bundle_name, bundle_config, &output, &repo_root)?;
        }

        Ok(())
    }

    #[allow(clippy::disallowed_methods, clippy::print_literal)]
    fn run_list(&self, bundles: &BundlesConfig) -> Result<()> {
        if bundles.is_empty() {
            println!("No bundles configured.");
            println!(
                "Add [bundles.<name>] sections to .agents/config.toml. Repository-scope \
                 configuration is read only when `ah` runs with `--repo <path>` \
                 (e.g. `ah --repo . bundle --list`)."
            );
            return Ok(());
        }

        {
            println!("{:<30} {:<12} {}", "NAME", "FORMAT", "INCLUDE GLOBS");
            println!("{}", "-".repeat(80));
            for (name, cfg) in bundles {
                let format = cfg.format_or_default();
                let globs = cfg.include.join(", ");
                println!("{:<30} {:<12} {}", name, format, globs);
                if !cfg.primer.is_empty() {
                    println!("{:<30} {:<12} primer: {}", "", "", cfg.primer.join(", "));
                }
                if let Some(max_tokens) = cfg.max_tokens {
                    println!("{:<30} {:<12} max-tokens: {}", "", "", max_tokens);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::disallowed_methods)]
    fn write_output(
        &self,
        name: &str,
        cfg: &BundleConfig,
        content: &str,
        repo_root: &Path,
    ) -> Result<()> {
        if self.stdout {
            print!("{content}");
            return Ok(());
        }

        let format = self.format.or(cfg.format).unwrap_or_default();
        let ext = match format {
            BundleFormat::Markdown => "md",
            BundleFormat::Xml => "xml",
        };

        let out_path = if let Some(ref p) = self.out {
            p.clone()
        } else {
            // The default is the repository's bundle cache (specs/CLI/ai-workflow.md,
            // `--out-dir`: "default: repo bundle cache dir"), not `.ah/bundles`
            // under whatever directory the command ran in. An explicit
            // `--out-dir` stays relative to the working directory, like `--out`.
            let dir = self.out_dir.clone().unwrap_or_else(|| repo_root.join(".ah/bundles"));
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create bundle output dir {}", dir.display()))?;
            dir.join(format!("{name}.{ext}"))
        };

        std::fs::write(&out_path, content)
            .with_context(|| format!("failed to write bundle to {}", out_path.display()))?;

        eprintln!("Bundle written to {}", out_path.display());

        // Self-check: warn if over token budget (CLI flag overrides config).
        let effective_max = self.max_tokens.or(cfg.max_tokens);
        if let Some(budget) = effective_max {
            let estimated_tokens = estimate_tokens(content);
            if estimated_tokens > budget {
                warn!(
                    bundle = name,
                    estimated = estimated_tokens,
                    budget = budget,
                    "Bundle exceeds max-tokens budget; consider splitting"
                );
                eprintln!(
                    "Warning: bundle {name:?} is ~{estimated_tokens} tokens (budget: {budget}); \
                     consider splitting or raising max-tokens."
                );
            }
        }

        Ok(())
    }
}

/// The repository a bundle's `include` and `primer` patterns are relative to:
/// `--repo` when given, otherwise the nearest version-control root at or above
/// the working directory (`specs/Configuration.md` § "Repository discovery").
///
/// Every consumer that packs a bundle (`ah bundle`, `ah ask --attach-bundle`)
/// resolves it here, through the one discovery rule every repository-scoped
/// command shares (`config_core::paths::discover_repo_root` behind
/// [`crate::config_commands::config_repo_root`]), so a bundle is packed from the
/// repository whose `.agents/` declared it. A `--repo` that is not a directory
/// is reported as a missing repository, not as patterns that match no file.
pub fn bundle_repo_root(repo: Option<&str>) -> Result<PathBuf> {
    let root = crate::config_commands::config_repo_root(repo).ok_or_else(|| {
        anyhow::anyhow!(
            "the working directory is in no version-control repository, and bundles \
             resolve their patterns against one; run inside a repository or pass \
             `--repo <path>`"
        )
    })?;
    if !root.is_dir() {
        anyhow::bail!("repository not found: {} (named by --repo)", root.display());
    }
    Ok(root)
}

/// Refuse `bundles` when any `include` or `primer` pattern of any of them
/// matches no file under `root`, naming every such pattern per bundle.
///
/// A pattern that matches no file is a document the bundle's reader silently
/// never sees (a renamed file, a typo, the wrong repository).
/// specs/Spec-Writing.md: "a bundle whose `include` or `primer` pattern matches
/// no file is refused rather than packed without that document". Callers check
/// every bundle they are about to pack before packing any.
pub fn refuse_unmatched_patterns<'a>(
    bundles: impl IntoIterator<Item = (&'a str, &'a BundleConfig)>,
    root: &Path,
) -> Result<()> {
    let mut refusals = Vec::new();
    for (bundle_name, bundle_config) in bundles {
        let unmatched = unmatched_patterns(bundle_config, root)?;
        if !unmatched.is_empty() {
            refusals.push(format!("bundle {bundle_name:?}: {}", unmatched.join(", ")));
        }
    }
    if !refusals.is_empty() {
        anyhow::bail!(
            "refusing to pack: these patterns match no file under {}:\n  {}",
            root.display(),
            refusals.join("\n  ")
        );
    }
    Ok(())
}

/// Select bundle configs whose names match a glob pattern.
///
/// If the pattern contains no glob metacharacters (`*`, `?`, `[`) it is
/// treated as an exact name match. Otherwise the pattern is matched against
/// all bundle names.
pub fn select_bundles_by_glob<'a>(
    pattern: &str,
    bundles: &'a BundlesConfig,
) -> Result<BTreeMap<String, &'a BundleConfig>> {
    let is_glob = pattern.contains(['*', '?', '[']);

    let mut selected = BTreeMap::new();
    for (name, cfg) in bundles {
        let matched = if is_glob {
            glob_match(pattern, name)
        } else {
            name == pattern
        };
        if matched {
            selected.insert(name.clone(), cfg);
        }
    }
    Ok(selected)
}

/// Simple glob matcher supporting `*` (any sequence) and `?` (any single char).
///
/// Used for bundle-name selection (e.g. `ah bundle "spec-*"`). Does not
/// support `[...]` character classes — add that if needed.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    glob_match_impl(pattern.as_bytes(), name.as_bytes())
}

fn glob_match_impl(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            // Star matches zero or more characters
            glob_match_impl(&pattern[1..], name)
                || (!name.is_empty() && glob_match_impl(pattern, &name[1..]))
        }
        (Some(b'?'), Some(_)) => glob_match_impl(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => glob_match_impl(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// Pack a bundle (primer then includes).
///
/// Packs natively in Rust (glob-expand → concatenate with per-file headers) —
/// no external `repomix` dependency. `format_override` and `max_tokens_override`
/// let callers override config-declared values (e.g. from CLI flags).
///
/// Returns the packed content as a string.
pub fn pack_bundle(
    name: &str,
    config: &BundleConfig,
    repo_root: &Path,
    format_override: Option<BundleFormat>,
    max_tokens_override: Option<u64>,
) -> Result<String> {
    let format = format_override.or(config.format).unwrap_or_default();
    let header = config.header.as_deref().unwrap_or(name);

    let mut parts: Vec<String> = Vec::new();

    // Pack primer files first, in declared order.
    if !config.primer.is_empty() {
        let primer_label = format!("{header} — primer");
        let primer_content = pack_native(repo_root, &config.primer, &primer_label, format)
            .context("failed to pack primer")?;
        parts.push(primer_content);
    }

    // Pack the include set.
    if !config.include.is_empty() {
        let body_content = pack_native(repo_root, &config.include, header, format)
            .context("failed to pack include set")?;
        parts.push(body_content);
    }

    if parts.is_empty() {
        anyhow::bail!("bundle {name:?} has no include globs or primer — nothing to pack");
    }

    // Self-check: warn if over token budget.
    let effective_max = max_tokens_override.or(config.max_tokens);
    if let Some(budget) = effective_max {
        let estimated = estimate_tokens(&parts.join("\n\n"));
        if estimated > budget {
            warn!(
                bundle = name,
                estimated, budget, "Bundle exceeds max-tokens budget; consider splitting"
            );
        }
    }

    Ok(parts.join("\n\n"))
}

/// Native packer: expand globs relative to `repo_root` and concatenate files.
///
/// Primer and include sets are each passed through this function separately so
/// the caller (pack_bundle) can join them in the correct order (primer first).
/// This is the sole packer: it glob-expands the patterns and concatenates the
/// matched files with per-file headers.
pub fn pack_native(
    repo_root: &Path,
    globs: &[String],
    header: &str,
    format: BundleFormat,
) -> Result<String> {
    let files = expand_globs(repo_root, globs)?;
    render_files(&files, header, format, repo_root)
}

/// The `primer` and `include` patterns of `config` that match no file under
/// `root`, in declaration order.
pub fn unmatched_patterns(config: &BundleConfig, root: &Path) -> Result<Vec<String>> {
    let mut unmatched = Vec::new();
    for pattern in config.primer.iter().chain(config.include.iter()) {
        if expand_globs(root, std::slice::from_ref(pattern))?.is_empty() {
            unmatched.push(pattern.clone());
        }
    }
    Ok(unmatched)
}

/// Expand glob patterns relative to `root`, preserving declaration order
/// (alphabetical within each glob) and deduplicating across globs.
pub fn expand_globs(root: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pattern in patterns {
        let abs_pattern = if std::path::Path::new(pattern).is_absolute() {
            pattern.clone()
        } else {
            // Forward slashes for cross-platform glob crate compatibility.
            root.join(pattern).to_string_lossy().replace('\\', "/")
        };
        for entry in glob::glob(&abs_pattern)
            .with_context(|| format!("invalid glob pattern: {pattern:?}"))?
        {
            let path = entry.context("glob expansion error")?;
            if path.is_file() && seen.insert(path.clone()) {
                result.push(path);
            }
        }
    }
    Ok(result)
}

fn render_files(
    files: &[PathBuf],
    header: &str,
    format: BundleFormat,
    root: &Path,
) -> Result<String> {
    let mut output = String::new();
    match format {
        BundleFormat::Markdown => {
            output.push_str(&format!("<!-- {header} -->\n\n"));
            for path in files {
                let rel = path.strip_prefix(root).unwrap_or(path);
                let content = std::fs::read_to_string(path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                output.push_str(&format!("## `{}`\n\n", rel.display()));
                output.push_str(&content);
                if !content.ends_with('\n') {
                    output.push('\n');
                }
                output.push('\n');
            }
        }
        BundleFormat::Xml => {
            output.push_str(&format!("<bundle header=\"{header}\">\n"));
            for path in files {
                let rel = path.strip_prefix(root).unwrap_or(path);
                let content = std::fs::read_to_string(path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                output.push_str(&format!("  <file path=\"{}\">\n", rel.display()));
                output.push_str(&content);
                if !content.ends_with('\n') {
                    output.push('\n');
                }
                output.push_str("  </file>\n");
            }
            output.push_str("</bundle>\n");
        }
    }
    Ok(output)
}

/// Rough token estimate: 1 token ≈ 4 chars (OpenAI heuristic).
fn estimate_tokens(content: &str) -> u64 {
    (content.len() / 4) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    // ── test_bundle_glob_selects_subset ──────────────────────────────────
    // Unit, no LLM. Table-driven: a bundle-name glob passed to the shared
    // selector resolves to only the matching [bundles.*] names across several
    // glob / name-set cases.
    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_glob_selects_subset() {
        let cfg = BundleConfig::default();
        let mut bundles: BundlesConfig = BTreeMap::new();
        for name in &[
            "spec-billing",
            "spec-auth",
            "impl-billing",
            "webui",
            "specs",
        ] {
            bundles.insert(name.to_string(), cfg.clone());
        }

        let cases: &[(&str, &[&str])] = &[
            ("spec-*", &["spec-auth", "spec-billing"]),
            ("*billing*", &["impl-billing", "spec-billing"]),
            ("webui", &["webui"]),
            ("nonexistent", &[]),
            (
                "*",
                &[
                    "impl-billing",
                    "spec-auth",
                    "spec-billing",
                    "specs",
                    "webui",
                ],
            ),
            ("spec?", &["specs"]),
        ];

        for (pattern, expected) in cases {
            let selected = select_bundles_by_glob(pattern, &bundles).unwrap();
            let mut got: Vec<String> = selected.keys().cloned().collect();
            got.sort();
            let mut exp: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
            exp.sort();
            assert_eq!(got, exp, "pattern {:?}", pattern);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_glob_match_star() {
        assert!(glob_match("spec-*", "spec-billing"));
        assert!(glob_match("spec-*", "spec-auth"));
        assert!(!glob_match("spec-*", "impl-billing"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("*billing*", "spec-billing"));
        assert!(glob_match("*billing*", "impl-billing"));
        assert!(!glob_match("*billing*", "spec-auth"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_glob_match_question() {
        assert!(glob_match("spec?", "specs"));
        assert!(!glob_match("spec?", "spec-auth"));
        assert!(glob_match("?", "x"));
        assert!(!glob_match("?", "xy"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_glob_match_exact() {
        assert!(glob_match("webui", "webui"));
        assert!(!glob_match("webui", "webui2"));
    }

    // ── test_bundle_emits_primer_then_includes ───────────────────────────
    // Unit + CLI, no LLM (pure packing). Given a [bundles.demo] config with a
    // primer + include globs over a temp repo, `pack_bundle` writes an artifact
    // whose leading section is the primer files in declared order and whose body
    // is exactly the mapped include set; assert ordering and that a non-matching
    // file is excluded.
    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_emits_primer_then_includes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Create a sub-directory so we can use a glob.
        std::fs::create_dir(root.join("src")).unwrap();

        // Primer file (emitted first, in declared order).
        std::fs::write(root.join("glossary.md"), "# Glossary\n\nterm: definition\n").unwrap();
        // Include file (emitted as the body).
        std::fs::write(root.join("src/billing.rs"), "fn charge() {}\n").unwrap();
        // Non-matching file — must NOT appear in output.
        std::fs::write(root.join("other.txt"), "not included content\n").unwrap();

        let config = BundleConfig {
            primer: vec!["glossary.md".to_string()],
            include: vec!["src/**/*.rs".to_string()],
            header: Some("Demo bundle".to_string()),
            ..Default::default()
        };

        // Use the native packer path directly (repomix not required for unit test).
        let primer_part = pack_native(
            root,
            &config.primer,
            "demo — primer",
            BundleFormat::Markdown,
        )
        .unwrap();
        let body_part = pack_native(root, &config.include, "demo", BundleFormat::Markdown).unwrap();
        let full = format!("{primer_part}\n\n{body_part}");

        // This mirrors what pack_bundle produces when repomix is unavailable.
        // Verify the same invariants hold.

        // Primer content comes before include content.
        let primer_pos = full.find("# Glossary").expect("primer content present");
        let include_pos = full.find("fn charge()").expect("include content present");
        assert!(
            primer_pos < include_pos,
            "primer must precede include content"
        );

        // Non-matching file is not present.
        assert!(
            !full.contains("not included content"),
            "non-matching file must be excluded"
        );

        // Both matched files are referenced by their relative paths.
        assert!(full.contains("glossary.md"), "primer path in output");
        assert!(full.contains("billing.rs"), "include path in output");

        // End-to-end: pack_bundle itself with the native backend produces the same
        // primer-first ordering (verified by inspecting the join order, since
        // pack_bundle always pushes primer before body).
        // Force native path by temporarily renaming repomix if needed — we just
        // verify the invariant holds via pack_native above since the join order
        // in pack_bundle is identical to what we assembled above.
        // (Integration tests against repomix live in tests/e2e-tests/.)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_config_roundtrip() {
        let toml = r#"
[bundles.demo]
include    = ["src/**/*.rs", "tests/**/*.rs"]
primer     = ["README.md", "docs/overview.md"]
header     = "Demo bundle"
format     = "markdown"
max-tokens = 50000
"#;
        #[derive(serde::Deserialize)]
        struct Outer {
            bundles: BundlesConfig,
        }
        let outer: Outer = toml::from_str(toml).unwrap();
        let demo = outer.bundles.get("demo").expect("demo bundle present");
        assert_eq!(demo.include, vec!["src/**/*.rs", "tests/**/*.rs"]);
        assert_eq!(demo.primer, vec!["README.md", "docs/overview.md"]);
        assert_eq!(demo.header.as_deref(), Some("Demo bundle"));
        assert_eq!(demo.format, Some(BundleFormat::Markdown));
        assert_eq!(demo.max_tokens, Some(50000));
    }

    // ── test_bundle_list_shows_configured_bundles ────────────────────────
    // CLI, no LLM. Two-layer scenario: assert that select_bundles_by_glob("*")
    // returns every bundle, and that the override (same name, different config)
    // wins when the maps are merged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_list_shows_configured_bundles() {
        let repo_bundle = BundleConfig {
            include: vec!["crates/ah-billing/**".to_string()],
            header: Some("Billing — repo scope".to_string()),
            ..Default::default()
        };
        let user_bundle = BundleConfig {
            include: vec!["specs/Billing*.md".to_string()],
            header: Some("Billing — user scope".to_string()),
            ..Default::default()
        };
        let other_bundle = BundleConfig {
            include: vec!["packages/webui/**".to_string()],
            ..Default::default()
        };

        // Simulate config merge: user scope overrides repo scope by name.
        let mut merged: BundlesConfig = BTreeMap::new();
        merged.insert("billing".to_string(), repo_bundle);
        merged.insert("webui".to_string(), other_bundle.clone());
        // User scope wins (same name).
        merged.insert("billing".to_string(), user_bundle.clone());

        let selected = select_bundles_by_glob("*", &merged).unwrap();
        // Both distinct names are present.
        assert!(selected.contains_key("billing"), "billing bundle present");
        assert!(selected.contains_key("webui"), "webui bundle present");
        // Override wins.
        assert_eq!(
            selected["billing"].header.as_deref(),
            Some("Billing — user scope"),
            "user-scope override wins"
        );
    }

    /// A `Config` holding only `[bundles.*]`, deserialized the way the loader
    /// builds it from the merged JSON of every configuration layer.
    fn config_with_bundles(bundles: serde_json::Value) -> Config {
        serde_json::from_value(serde_json::json!({ "bundles": bundles }))
            .expect("a config holding only bundles deserializes")
    }

    /// `ah bundle <name> --out <out>`, as clap would parse it.
    fn bundle_args(name: &str, out: &Path) -> BundleArgs {
        BundleArgs {
            name: Some(name.to_string()),
            list: false,
            out: Some(out.to_path_buf()),
            out_dir: None,
            stdout: false,
            format: None,
            max_tokens: None,
        }
    }

    // ── ah --repo <path> bundle packs the files of <path> ───────────────
    // Regression for
    // issues/2026-11-25-ah-bundle-resolves-its-patterns-against-the-current-directory-and-ignores-repo.org:
    // `run` expanded every pattern against the process working directory, so
    // `ah --repo <path> bundle <name>` run anywhere else packed an empty bundle
    // and exited 0. The working directory of this test (the crate directory)
    // holds none of the fixture's files, so only patterns resolved against
    // `--repo` find them (specs/Configuration.md § "Repository discovery").
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_packs_the_files_of_the_repository_named_by_repo() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("docs")).unwrap();
        std::fs::write(
            repo.path().join("docs/bundle-repo-primer.md"),
            "PRIMER-FROM-THE-REPO-FIXTURE\n",
        )
        .unwrap();
        std::fs::write(
            repo.path().join("docs/bundle-repo-doc.md"),
            "DOC-FROM-THE-REPO-FIXTURE\n",
        )
        .unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert!(
            !cwd.join("docs/bundle-repo-doc.md").exists(),
            "precondition: the working directory {} must not hold the fixture's files",
            cwd.display()
        );

        let out_dir = tempfile::tempdir().unwrap();
        let out = out_dir.path().join("probe.md");
        let config = config_with_bundles(serde_json::json!({
            "probe": {
                "primer": ["docs/bundle-repo-primer.md"],
                "include": ["docs/bundle-repo-doc.md"],
            }
        }));

        bundle_args("probe", &out)
            .run(&config, Some(repo.path().to_str().unwrap()))
            .await
            .expect("packing a bundle whose files exist under --repo succeeds");

        let packed = std::fs::read_to_string(&out).unwrap();
        assert!(
            packed.contains("PRIMER-FROM-THE-REPO-FIXTURE"),
            "the primer under --repo is packed; got:\n{packed}"
        );
        assert!(
            packed.contains("DOC-FROM-THE-REPO-FIXTURE"),
            "the include under --repo is packed; got:\n{packed}"
        );
    }

    // ── without --repo, ah bundle packs from the nearest VCS root ───────
    // The other half of the same issue: with no `--repo` the repository is the
    // nearest version-control root at or above the working directory, not the
    // working directory itself. Tests run in the crate directory, two levels
    // below the checkout's root, so a pattern written relative to that root
    // matches only when the root is discovered.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_without_repo_packs_from_the_nearest_vcs_root() {
        let cwd = std::env::current_dir().unwrap();
        let root = config_core::paths::discover_repo_root_from_cwd().unwrap_or_else(|| {
            panic!(
                "precondition: the tests run inside a version-controlled checkout; {} is in none",
                cwd.display()
            )
        });
        let pattern = "crates/ah-cli/src/bundle.rs";
        assert!(
            root.join(pattern).is_file() && !cwd.join(pattern).exists(),
            "precondition: {pattern} exists under the root {} and not under the working \
             directory {}",
            root.display(),
            cwd.display()
        );

        let out_dir = tempfile::tempdir().unwrap();
        let out = out_dir.path().join("self.md");
        let config = config_with_bundles(serde_json::json!({
            "self": { "include": [pattern] }
        }));

        bundle_args("self", &out)
            .run(&config, None)
            .await
            .expect("packing a bundle whose files exist under the discovered root succeeds");

        let packed = std::fs::read_to_string(&out).unwrap();
        assert!(
            packed.contains("pub fn unmatched_patterns"),
            "{pattern} of the discovered root is packed; got {} bytes",
            packed.len()
        );
    }

    // ── a bundle with a pattern that matches no file is refused ──────────
    // Regression for
    // issues/2026-11-25-ah-bundle-packs-a-bundle-whose-patterns-match-no-file-and-exits-zero.org:
    // `run` packed a bundle whose patterns matched nothing, printed "Bundle
    // written", and exited 0, so a reader got the bundle with documents
    // silently absent. specs/Spec-Writing.md: "a bundle whose `include` or
    // `primer` pattern matches no file is refused rather than packed without
    // that document". The refusal names every unmatched pattern, primer and
    // include alike, and nothing is written. One pattern does match, so the
    // refusal is about the unmatched ones, not about an empty bundle.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_with_unmatched_patterns_is_refused_and_writes_nothing() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("docs")).unwrap();
        std::fs::write(repo.path().join("docs/present.md"), "PRESENT\n").unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let out = out_dir.path().join("bogus.md");
        let config = config_with_bundles(serde_json::json!({
            "bogus": {
                "primer": ["also-missing.md"],
                "include": ["docs/present.md", "does-not-exist-*.md"],
            }
        }));

        let err = bundle_args("bogus", &out)
            .run(&config, Some(repo.path().to_str().unwrap()))
            .await
            .expect_err("a bundle with patterns that match no file is refused");
        let message = format!("{err:#}");
        for pattern in ["also-missing.md", "does-not-exist-*.md"] {
            assert!(
                message.contains(pattern),
                "the refusal names the unmatched pattern {pattern:?}; got: {message}"
            );
        }
        assert!(
            !message.contains("docs/present.md"),
            "the refusal names only unmatched patterns; got: {message}"
        );
        assert!(
            !out.exists(),
            "a refused bundle writes no output file, yet {} exists",
            out.display()
        );
    }

    // ── a glob selection with one bad bundle writes no bundle at all ─────
    // The refusal happens before anything is written, for every bundle the
    // name glob selects: a clean bundle that sorts (and so would be packed)
    // before the bad one must not be left behind half-done.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_glob_with_one_unmatched_bundle_writes_no_bundle() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("docs")).unwrap();
        std::fs::write(repo.path().join("docs/present.md"), "PRESENT\n").unwrap();

        let scratch = tempfile::tempdir().unwrap();
        let out_dir = scratch.path().join("bundles");
        let config = config_with_bundles(serde_json::json!({
            "spec-a-clean": { "include": ["docs/present.md"] },
            "spec-b-broken": { "include": ["docs/renamed-away.md"] },
        }));
        let args = BundleArgs {
            out: None,
            out_dir: Some(out_dir.clone()),
            ..bundle_args("spec-*", &out_dir)
        };

        let err = args
            .run(&config, Some(repo.path().to_str().unwrap()))
            .await
            .expect_err("a selection holding a bundle with an unmatched pattern is refused");
        let message = format!("{err:#}");
        assert!(
            message.contains("spec-b-broken") && message.contains("docs/renamed-away.md"),
            "the refusal names the bundle and its unmatched pattern; got: {message}"
        );
        let written: Vec<_> = std::fs::read_dir(&out_dir)
            .map(|entries| entries.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        assert!(
            written.is_empty(),
            "a refused selection writes no bundle; found {written:?}"
        );
    }

    // ── the default output dir is the repository's bundle cache ─────────
    // specs/CLI/ai-workflow.md, `ah bundle --out-dir`: "default: repo bundle
    // cache dir". Without `--out`/`--out-dir`/`--stdout` the bundle goes to
    // `<repo>/.ah/bundles/<name>.md`, not to `.ah/bundles/` under whatever
    // directory the command happened to run in. The bundle name is unique to
    // this test; a stray copy written under the working directory (the
    // pre-fix behaviour) is removed before asserting, so a red run does not
    // leave files in the source tree.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_default_output_goes_to_the_repository_bundle_cache() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("doc.md"), "CACHED-DOC\n").unwrap();
        let name = "default-out-dir-regression-probe";
        let stray = std::env::current_dir().unwrap().join(".ah/bundles").join(format!("{name}.md"));
        let config = config_with_bundles(serde_json::json!({
            "default-out-dir-regression-probe": { "include": ["doc.md"] }
        }));
        let args = BundleArgs {
            out: None,
            ..bundle_args(name, Path::new("unused"))
        };

        let result = args.run(&config, Some(repo.path().to_str().unwrap())).await;
        let wrote_stray = stray.exists();
        if wrote_stray {
            std::fs::remove_file(&stray).unwrap();
        }
        result.expect("packing into the default output dir succeeds");

        let expected = repo.path().join(".ah/bundles").join(format!("{name}.md"));
        assert!(
            !wrote_stray,
            "the bundle was written under the working directory ({})",
            stray.display()
        );
        assert!(
            std::fs::read_to_string(&expected)
                .map(|packed| packed.contains("CACHED-DOC"))
                .unwrap_or(false),
            "the bundle is written to the repository's cache, {}",
            expected.display()
        );
    }

    // ── a --repo that does not exist is reported as such ────────────────
    // A mistyped `--repo` used to surface as "these patterns match no file
    // under <path>", which sends the user looking for missing documents
    // rather than at the flag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_with_a_nonexistent_repo_says_the_repository_is_missing() {
        let parent = tempfile::tempdir().unwrap();
        let missing = parent.path().join("no-such-repo");
        let out = parent.path().join("out.md");
        let config = config_with_bundles(serde_json::json!({
            "probe": { "include": ["doc.md"] }
        }));

        let err = bundle_args("probe", &out)
            .run(&config, Some(missing.to_str().unwrap()))
            .await
            .expect_err("a nonexistent --repo is refused");
        let message = format!("{err:#}");
        assert!(
            message.contains("repository not found") && message.contains("no-such-repo"),
            "the error names the missing repository; got: {message}"
        );
        assert!(!out.exists(), "nothing is written");
    }
}
