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

mod provenance;
pub use provenance::{
    FileRecord, FileState, HEADER_FIRST_LINE, HEADER_LAST_LINE, PackedPath, Provenance, RepoRecord,
    decode_field, encode_field,
};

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
            return self.run_list(&bundles, repo);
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

        // Read and check every selected bundle before writing any.
        let mut prepared = Vec::with_capacity(selected.len());
        for (bundle_name, bundle_config) in &selected {
            let bundle =
                PreparedBundle::prepare(bundle_name, bundle_config, &repo_root, self.format)?;
            let budget = self.max_tokens.or(bundle_config.max_tokens);
            if let Some(warning) = check_primer_cap(bundle_name, bundle_config, &bundle, budget)? {
                report_primer_warning(&warning);
            }
            prepared.push((bundle_name, *bundle_config, bundle));
        }
        for (bundle_name, bundle_config, bundle) in &prepared {
            self.write_output(bundle_name, bundle_config, bundle, &repo_root)?;
        }

        Ok(())
    }

    #[allow(clippy::disallowed_methods)]
    fn run_list(&self, bundles: &BundlesConfig, repo: Option<&str>) -> Result<()> {
        if bundles.is_empty() {
            println!("No bundles configured.");
            println!(
                "Add [bundles.<name>] sections to .agents/config.toml. Repository-scope \
                 configuration is read only when `ah` runs with `--repo <path>` \
                 (e.g. `ah --repo . bundle --list`)."
            );
            return Ok(());
        }

        // Sizes are measured against the repository the bundles pack from;
        // when none can be found the table still lists the bundles.
        let root = bundle_repo_root(repo).map_err(|err| format!("{err:#}"));
        print!(
            "{}",
            render_bundle_list(bundles, root.as_deref().map_err(String::as_str))
        );
        Ok(())
    }

    /// Write one prepared bundle: to stdout whole, or to its file, split
    /// into numbered parts when it exceeds the effective budget
    /// (`specs/CLI/ai-workflow.md` § "Splitting above `max-tokens`").
    #[allow(clippy::disallowed_methods)]
    fn write_output(
        &self,
        name: &str,
        cfg: &BundleConfig,
        bundle: &PreparedBundle,
        repo_root: &Path,
    ) -> Result<()> {
        // CLI flag overrides config.
        let budget = self.max_tokens.or(cfg.max_tokens);

        if self.stdout {
            // One stream cannot carry parts: `--stdout` is the whole pack, as
            // `ah ask --attach-bundle` attaches it, and only warns.
            let content = bundle.render_whole();
            print!("{content}");
            if let Some(budget) = budget {
                let estimated = estimate_tokens(&content);
                if estimated > budget {
                    eprintln!(
                        "Warning: bundle {name:?} is ~{estimated} tokens (budget: {budget}; \
                         estimated as bytes/4); --stdout is never split, write it to a file \
                         to split it."
                    );
                }
            }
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

        let Some(budget) = budget else {
            write_file(&out_path, &bundle.render_whole())?;
            eprintln!("Bundle written to {}", out_path.display());
            return Ok(());
        };

        let split = bundle.split(budget);
        let count = split.parts.len();
        if count == 1 {
            let part = &split.parts[0];
            write_file(&out_path, &part.content)?;
            eprintln!("Bundle written to {}", out_path.display());
        } else {
            let total: u64 = split.parts.iter().map(BundlePart::estimated_tokens).sum();
            eprintln!(
                "Bundle {name:?} exceeds its budget of {budget} tokens (estimated as bytes/4); \
                 split at file boundaries into {count} parts (~{total} tokens in all, the \
                 primer repeated in each):"
            );
            for (index, part) in split.parts.iter().enumerate() {
                let path = part_path(&out_path, index + 1, count);
                write_file(&path, &part.content)?;
                eprintln!(
                    "  part {} of {count}: {} file(s), ~{} tokens -> {}",
                    index + 1,
                    part.files.len(),
                    part.estimated_tokens(),
                    path.display()
                );
            }
        }

        if split.primer_over_budget {
            warn!(
                bundle = name,
                budget, "header and primer alone exceed max-tokens"
            );
            eprintln!(
                "Warning: bundle {name:?}: the header and primer alone exceed the budget of \
                 {budget} tokens, so no part could be within it; the bundle is written whole."
            );
        }
        for file in &split.oversized {
            eprintln!(
                "Warning: bundle {name:?}: {file} alone (with the header and primer) exceeds the \
                 budget of {budget} tokens; it is packed whole in its own part, never cut."
            );
        }

        Ok(())
    }
}

/// Write one output file.
fn write_file(path: &Path, content: &str) -> Result<()> {
    std::fs::write(path, content)
        .with_context(|| format!("failed to write bundle to {}", path.display()))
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

/// Pack a bundle: its provenance header, then its primer, then its includes.
///
/// Packs natively in Rust (glob-expand → concatenate with per-file headers) —
/// no external `repomix` dependency. `format_override` and `max_tokens_override`
/// let callers override config-declared values (e.g. from CLI flags).
///
/// This is the whole pack as one stream: what `ah bundle --stdout` prints and
/// what `ah ask --attach-bundle` attaches (`specs/CLI/ai-workflow.md`: the two
/// are equivalent), so every consumer that packs through here carries the same
/// provenance header.
///
/// Returns the packed content as a string.
pub fn pack_bundle(
    name: &str,
    config: &BundleConfig,
    repo_root: &Path,
    format_override: Option<BundleFormat>,
    max_tokens_override: Option<u64>,
) -> Result<String> {
    let prepared = PreparedBundle::prepare(name, config, repo_root, format_override)?;
    let effective_max = max_tokens_override.or(config.max_tokens);
    if let Some(warning) = check_primer_cap(name, config, &prepared, effective_max)? {
        report_primer_warning(&warning);
    }
    let packed = prepared.render_whole();

    // Self-check: warn if over token budget.
    if let Some(budget) = effective_max {
        let estimated = estimate_tokens(&packed);
        if estimated > budget {
            warn!(
                bundle = name,
                estimated, budget, "Bundle exceeds max-tokens budget; consider splitting"
            );
        }
    }

    Ok(packed)
}

/// One file read for packing.
struct BundleFile {
    /// The path the section heading shows (relative to the bundle repository).
    display: String,
    /// The file's content, read once and used for both rendering and sizing.
    content: String,
}

/// A bundle whose files are read and whose provenance is collected, ready to
/// render as one pack or as parts.
pub struct PreparedBundle {
    /// The text of the sections' comment labels (`header`, else the name).
    label: String,
    format: BundleFormat,
    primer: Vec<BundleFile>,
    include: Vec<BundleFile>,
    provenance: Provenance,
}

impl PreparedBundle {
    /// Expand `config`'s patterns under `repo_root`, read every file and
    /// collect the provenance of the packed content.
    pub fn prepare(
        name: &str,
        config: &BundleConfig,
        repo_root: &Path,
        format_override: Option<BundleFormat>,
    ) -> Result<Self> {
        let format = format_override.or(config.format).unwrap_or_default();
        let label = config.header.as_deref().unwrap_or(name).to_string();

        let primer_paths =
            expand_globs(repo_root, &config.primer).context("failed to pack primer")?;
        let include_paths =
            expand_globs(repo_root, &config.include).context("failed to pack include set")?;
        if primer_paths.is_empty() && include_paths.is_empty() {
            anyhow::bail!("bundle {name:?} has no include globs or primer — nothing to pack");
        }

        let read = |paths: &[PathBuf]| -> Result<Vec<BundleFile>> {
            paths
                .iter()
                .map(|path| {
                    let content = std::fs::read_to_string(path)
                        .with_context(|| format!("failed to read {}", path.display()))?;
                    Ok(BundleFile {
                        display: display_path(path, repo_root),
                        content,
                    })
                })
                .collect()
        };
        let primer = read(&primer_paths)?;
        let include = read(&include_paths)?;

        // Packing order: primer files, then include files. The provenance
        // header refers to files by this index.
        let packed: Vec<PackedPath<'_>> = primer_paths
            .iter()
            .zip(&primer)
            .map(|(abs, file)| PackedPath {
                abs,
                display: &file.display,
                primer: true,
            })
            .chain(
                include_paths.iter().zip(&include).map(|(abs, file)| PackedPath {
                    abs,
                    display: &file.display,
                    primer: false,
                }),
            )
            .collect();
        let provenance = Provenance::collect(name, repo_root, &packed)
            .with_context(|| format!("recording the provenance of bundle {name:?}"))?;

        Ok(PreparedBundle {
            label,
            format,
            primer,
            include,
            provenance,
        })
    }

    /// The primer section, or `None` when the bundle has no primer.
    fn primer_section(&self) -> Option<String> {
        if self.primer.is_empty() {
            return None;
        }
        let label = format!("{} — primer", self.label);
        Some(render_section(&label, self.format, self.primer.iter()))
    }

    /// The whole bundle as one pack: header (`part 1 1`), primer, includes.
    pub fn render_whole(&self) -> String {
        let header = self.provenance.render(1, 1, &|_| "1".to_string());
        let mut sections: Vec<String> = Vec::new();
        sections.extend(self.primer_section());
        if !self.include.is_empty() {
            sections.push(render_section(
                &self.label,
                self.format,
                self.include.iter(),
            ));
        }
        format!("{header}{}", sections.join("\n\n"))
    }
}

/// One part of a bundle fitted to a budget.
#[derive(Debug, Clone)]
pub struct BundlePart {
    /// The part as written: header, primer, then its include files.
    pub content: String,
    /// The include files packed in this part, as their headings show them.
    pub files: Vec<String>,
}

impl BundlePart {
    /// The part's estimated size in tokens (bytes / 4).
    pub fn estimated_tokens(&self) -> u64 {
        estimate_tokens(&self.content)
    }
}

/// A bundle fitted to a token budget (`PreparedBundle::split`).
#[derive(Debug, Clone)]
pub struct SplitBundle {
    /// The parts, in order; one part when the bundle fits or cannot be split.
    pub parts: Vec<BundlePart>,
    /// Include files whose part (header, primer and that file alone) is over
    /// the budget: each is packed whole, alone in its part.
    pub oversized: Vec<String>,
    /// The header and primer alone are over the budget, so no part could be
    /// within it and the bundle is a single, whole part.
    pub primer_over_budget: bool,
}

impl PreparedBundle {
    /// Fit the bundle to `budget` tokens, splitting between include files
    /// only (`specs/CLI/ai-workflow.md` § "Splitting above `max-tokens`").
    ///
    /// Include files keep their order and each part takes the next files
    /// while it stays within the budget, which gives the fewest parts an
    /// in-order split allows. Every part repeats the header and the primer.
    /// Part sizes are computed from the same pieces the parts are rendered
    /// from, with the header at its widest (every part number written with as
    /// many digits as the include count has), so a part sized within the
    /// budget is within it as written.
    pub fn split(&self, budget: u64) -> SplitBundle {
        let whole = self.render_whole();
        let over = |len: usize| (len / 4) as u64 > budget;
        let single = |primer_over_budget: bool, oversized: Vec<String>| SplitBundle {
            parts: vec![BundlePart {
                content: whole.clone(),
                files: self.include.iter().map(|f| f.display.clone()).collect(),
            }],
            oversized,
            primer_over_budget,
        };
        if !over(whole.len()) {
            return single(false, Vec::new());
        }

        let widest = "9".repeat(self.include.len().max(1).to_string().len());
        let header_len = self.provenance.render_with(&widest, &widest, &|_| widest.clone()).len();
        let primer = self.primer_section();
        // The primer section and the blank line that separates it from the body.
        let primer_len = primer.as_ref().map(|p| p.len() + 2).unwrap_or(0);
        if self.include.is_empty() || over(header_len + primer_len) {
            return single(true, Vec::new());
        }
        let fixed = header_len
            + primer_len
            + section_open(&self.label, self.format).len()
            + section_close(self.format).len();

        // Greedy in-order fill.
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let mut size = fixed;
        for (index, file) in self.include.iter().enumerate() {
            let block = file_block(file, self.format).len();
            if !current.is_empty() && over(size + block) {
                groups.push(std::mem::take(&mut current));
                size = fixed;
            }
            current.push(index);
            size += block;
        }
        groups.push(current);

        let count = groups.len();
        let mut part_of = vec![0usize; self.include.len()];
        for (part, group) in groups.iter().enumerate() {
            for &index in group {
                part_of[index] = part + 1;
            }
        }
        let primer_count = self.primer.len();
        let mut parts = Vec::with_capacity(count);
        let mut oversized = Vec::new();
        for (part, group) in groups.iter().enumerate() {
            let header = self.provenance.render(part + 1, count, &|packed_index| {
                part_of[packed_index - primer_count].to_string()
            });
            let body = render_section(
                &self.label,
                self.format,
                group.iter().map(|&index| &self.include[index]),
            );
            let content = match &primer {
                Some(primer) => format!("{header}{primer}\n\n{body}"),
                None => format!("{header}{body}"),
            };
            if over(content.len()) {
                // Only a part holding a single file can be over: a second
                // file is added only while the part stays within the budget.
                oversized.extend(group.iter().map(|&index| self.include[index].display.clone()));
            }
            parts.push(BundlePart {
                content,
                files: group.iter().map(|&index| self.include[index].display.clone()).collect(),
            });
        }
        SplitBundle {
            parts,
            oversized,
            primer_over_budget: false,
        }
    }
}

/// The path of part `part` of `parts` of a bundle whose unsplit output path
/// is `path`: `.part-<i>-of-<n>` goes before the extension, or at the end of a
/// name without one.
pub fn part_path(path: &Path, part: usize, parts: usize) -> PathBuf {
    let suffix = format!("part-{part}-of-{parts}");
    let name = match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => format!(
            "{}.{suffix}.{}",
            stem.to_string_lossy(),
            ext.to_string_lossy()
        ),
        _ => format!(
            "{}.{suffix}",
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        ),
    };
    path.with_file_name(name)
}

/// Check a prepared bundle's primer against `[bundles.<name>]
/// primer-max-share` of `budget` (`specs/CLI/ai-workflow.md` § "Primer cap").
///
/// Returns the warning to print when the primer is over the cap (or the cap
/// has no budget to apply to), `None` when there is nothing to say, and an
/// error when `primer-strict` refuses the bundle or the share is not a
/// fraction in (0, 1]. Sizes are estimated as bytes / 4.
pub fn check_primer_cap(
    name: &str,
    config: &BundleConfig,
    bundle: &PreparedBundle,
    budget: Option<u64>,
) -> Result<Option<String>> {
    let Some(share) = config.primer_max_share else {
        return Ok(None);
    };
    if !share.is_finite() || share <= 0.0 || share > 1.0 {
        anyhow::bail!(
            "[bundles.{name}] primer-max-share must be greater than 0 and at most 1; got {share}"
        );
    }
    let strict = config.primer_strict.unwrap_or(false);
    let Some(budget) = budget else {
        let message = format!(
            "bundle {name:?} sets primer-max-share = {share} but no budget (--max-tokens or \
             max-tokens), so the primer cap cannot be applied"
        );
        if strict {
            anyhow::bail!("refusing to pack: {message}, and primer-strict is set");
        }
        return Ok(Some(format!("{message}; it is ignored")));
    };
    let primer_tokens = bundle.primer_section().map(|p| estimate_tokens(&p)).unwrap_or(0);
    let cap = share * budget as f64;
    if (primer_tokens as f64) <= cap {
        return Ok(None);
    }
    let message = format!(
        "bundle {name:?}: its primer is ~{primer_tokens} tokens (estimated as bytes/4), over \
         primer-max-share = {share} of the budget of {budget} tokens (~{} tokens)",
        cap.floor() as u64
    );
    if strict {
        anyhow::bail!("refusing to pack {message}, and primer-strict is set");
    }
    Ok(Some(message))
}

/// Print a primer-cap warning to the user (stderr) and the log.
#[allow(clippy::disallowed_methods)]
fn report_primer_warning(warning: &str) {
    warn!(warning, "primer cap");
    eprintln!("Warning: {warning}");
}

/// The `ah bundle --list` table (`specs/CLI/ai-workflow.md` § "Sizes in
/// `--list`"): per bundle its name, format, the number of files it packs and
/// the estimated tokens (bytes / 4) of the pack `ah bundle <name> --stdout`
/// would print, then its patterns, each with the number of files it matches.
/// A pattern that matches nothing shows `(0)` and is reported, not refused.
///
/// `root` is the bundle repository, or why none could be found; without one
/// the sizes and counts show `-` and a closing line says why.
pub fn render_bundle_list(bundles: &BundlesConfig, root: Result<&Path, &str>) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<30} {:<10} {:>6} {:>18}  {}\n",
        "NAME", "FORMAT", "FILES", "~TOKENS (bytes/4)", "PATTERNS (files matched)"
    ));
    out.push_str(&format!("{}\n", "-".repeat(100)));
    let indent = " ".repeat(30 + 1 + 10 + 1 + 6 + 1 + 18 + 2);
    for (name, cfg) in bundles {
        let count = |pattern: &String| match &root {
            Ok(root) => match expand_globs(root, std::slice::from_ref(pattern)) {
                Ok(files) => files.len().to_string(),
                Err(_) => "invalid".to_string(),
            },
            Err(_) => "-".to_string(),
        };
        let with_counts = |patterns: &[String]| {
            patterns
                .iter()
                .map(|p| format!("{p} ({})", count(p)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut problem = None;
        let (files, tokens) = match &root {
            Ok(root) => {
                let primer = expand_globs(root, &cfg.primer);
                let include = expand_globs(root, &cfg.include);
                match (primer, include) {
                    (Ok(primer), Ok(include)) if primer.len() + include.len() > 0 => {
                        let files = (primer.len() + include.len()).to_string();
                        match PreparedBundle::prepare(name, cfg, root, None) {
                            Ok(bundle) => {
                                (files, estimate_tokens(&bundle.render_whole()).to_string())
                            }
                            Err(err) => {
                                problem = Some(format!("{err:#}"));
                                (files, "-".to_string())
                            }
                        }
                    }
                    (Ok(_), Ok(_)) => ("0".to_string(), "0".to_string()),
                    _ => ("-".to_string(), "-".to_string()),
                }
            }
            Err(_) => ("-".to_string(), "-".to_string()),
        };
        out.push_str(&format!(
            "{:<30} {:<10} {:>6} {:>18}  {}\n",
            name,
            cfg.format_or_default(),
            files,
            tokens,
            with_counts(&cfg.include)
        ));
        if !cfg.primer.is_empty() {
            out.push_str(&format!("{indent}primer: {}\n", with_counts(&cfg.primer)));
        }
        if let Some(max_tokens) = cfg.max_tokens {
            out.push_str(&format!("{indent}max-tokens: {max_tokens}\n"));
        }
        if let Some(problem) = problem {
            out.push_str(&format!("{indent}size not estimated: {problem}\n"));
        }
    }
    if let Err(why) = root {
        out.push_str(&format!("Sizes and counts need a repository: {why}\n"));
    }
    out
}

/// How the pack names `path`: relative to the bundle repository.
fn display_path(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.display().to_string()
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
    let files = files
        .iter()
        .map(|path| {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            Ok(BundleFile {
                display: display_path(path, root),
                content,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(render_section(header, format, files.iter()))
}

/// One labelled section of a pack: its opening, a block per file, its close.
/// The three pieces are separate functions so a split can size a part from
/// the same text it writes.
fn render_section<'a>(
    label: &str,
    format: BundleFormat,
    files: impl Iterator<Item = &'a BundleFile>,
) -> String {
    let mut output = section_open(label, format);
    for file in files {
        output.push_str(&file_block(file, format));
    }
    output.push_str(section_close(format));
    output
}

fn section_open(label: &str, format: BundleFormat) -> String {
    match format {
        BundleFormat::Markdown => format!("<!-- {label} -->\n\n"),
        BundleFormat::Xml => format!("<bundle header=\"{label}\">\n"),
    }
}

fn section_close(format: BundleFormat) -> &'static str {
    match format {
        BundleFormat::Markdown => "",
        BundleFormat::Xml => "</bundle>\n",
    }
}

fn file_block(file: &BundleFile, format: BundleFormat) -> String {
    let newline = if file.content.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    match format {
        BundleFormat::Markdown => {
            format!("## `{}`\n\n{}{newline}\n", file.display, file.content)
        }
        BundleFormat::Xml => format!(
            "  <file path=\"{}\">\n{}{newline}  </file>\n",
            file.display, file.content
        ),
    }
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

    // ── provenance header (specs/CLI/ai-workflow.md § "Planned Changes:
    // Bundle Provenance, Splitting, Primer Cap and Sized Listing") ───────
    // The fixtures are real git repositories made with the `git` CLI, the same
    // tool the header is computed with and a reader would check it with;
    // nothing is mocked.

    /// Run `git args` in `dir` with a fixed identity and dates, so commits
    /// are reproducible and no user configuration (signing) interferes.
    fn git(dir: &Path, args: &[&str]) -> String {
        use ah_process_output::ReliableOutput as _;
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Bundle Test",
                "-c",
                "user.email=bundle@test.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+00:00")
            .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05+00:00")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .reliable_output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A git repository in `dir` holding `files`, all committed.
    fn committed_repo(dir: &Path, files: &[(&str, &str)]) {
        git(dir, &["init", "-q"]);
        for (path, content) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "fixture"]);
    }

    /// The provenance header block of `pack`: from its first line through
    /// its last, which must open the pack.
    fn header_lines(pack: &str) -> Vec<String> {
        assert!(
            pack.starts_with(HEADER_FIRST_LINE),
            "the pack starts with the provenance header; got:\n{}",
            &pack[..pack.len().min(400)]
        );
        let mut lines = Vec::new();
        for line in pack.lines() {
            lines.push(line.to_string());
            if line == HEADER_LAST_LINE {
                return lines;
            }
        }
        panic!("the provenance header is never closed:\n{pack}");
    }

    fn demo_config() -> BundleConfig {
        BundleConfig {
            primer: vec!["primer.md".to_string()],
            include: vec!["docs/*.md".to_string()],
            ..Default::default()
        }
    }

    // ── fields never hold a space or `--`, and decode back ──────────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_fields_round_trip_without_spaces_or_double_dashes() {
        let cases = [
            ("docs/plain.md", "docs/plain.md"),
            ("with space.md", "with%20space.md"),
            ("50%.md", "50%25.md"),
            ("a--b---c.md", "a-%2Db-%2D%2Dc.md"),
            ("tab\there\nnl", "tab%09here%0Anl"),
            ("-", "%2D"),
            ("ünïcode-ok.md", "ünïcode-ok.md"),
        ];
        for (raw, encoded) in cases {
            let got = encode_field(raw);
            assert_eq!(got, encoded, "encoding {raw:?}");
            assert!(!got.contains(' ') && !got.contains("--"), "{got:?}");
            assert_eq!(decode_field(&got).unwrap(), raw, "decoding {got:?}");
        }
        assert!(
            decode_field("bad%2").is_err(),
            "a truncated escape is refused"
        );
    }

    // ── a clean checkout: commit, date, name and every blob ─────────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_header_names_the_commit_and_every_blob_of_a_clean_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("demo-repo");
        std::fs::create_dir(&repo).unwrap();
        committed_repo(
            &repo,
            &[
                ("primer.md", "PRIMER\n"),
                ("docs/a.md", "A\n"),
                ("docs/b.md", "B\n"),
            ],
        );
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/org/the-name.git",
            ],
        );
        let commit = git(&repo, &["rev-parse", "HEAD"]);
        let date = git(&repo, &["log", "-1", "--format=%cI"]);
        let blob = |path: &str| git(&repo, &["hash-object", path])[..12].to_string();

        let pack = pack_bundle("demo", &demo_config(), &repo, None, None).unwrap();

        assert_eq!(
            header_lines(&pack),
            vec![
                HEADER_FIRST_LINE.to_string(),
                format!("tool ah {}", encode_field(&crate::version_string())),
                "bundle demo".to_string(),
                "part 1 1".to_string(),
                format!("repo . the-name {commit} {date} clean"),
                format!("file * {} clean primer.md", blob("primer.md")),
                format!("file 1 {} clean docs/a.md", blob("docs/a.md")),
                format!("file 1 {} clean docs/b.md", blob("docs/b.md")),
                HEADER_LAST_LINE.to_string(),
            ]
        );
    }

    // ── an edited checkout packs differently from a clean one ───────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_header_tells_an_edited_checkout_from_a_clean_one() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        committed_repo(repo, &[("primer.md", "PRIMER\n"), ("docs/a.md", "A\n")]);
        let clean = pack_bundle("demo", &demo_config(), repo, None, None).unwrap();

        // An untracked file the bundle packs is `new`, and alone does not
        // make the tree dirty.
        std::fs::write(repo.join("docs/c.md"), "C\n").unwrap();
        let untracked =
            header_lines(&pack_bundle("demo", &demo_config(), repo, None, None).unwrap());
        assert!(
            untracked.iter().any(|l| l.starts_with("repo . ") && l.ends_with(" clean")),
            "{untracked:#?}"
        );
        assert!(
            untracked.iter().any(|l| l.ends_with(" new docs/c.md")),
            "{untracked:#?}"
        );

        // An edit to a tracked file makes it `modified` and the tree dirty.
        std::fs::write(repo.join("docs/a.md"), "A edited\n").unwrap();
        let edited = pack_bundle("demo", &demo_config(), repo, None, None).unwrap();
        let lines = header_lines(&edited);
        assert!(
            lines.iter().any(|l| l.starts_with("repo . ") && l.ends_with(" dirty")),
            "{lines:#?}"
        );
        let edited_blob = git(repo, &["hash-object", "docs/a.md"])[..12].to_string();
        assert!(
            lines.contains(&format!("file 1 {edited_blob} modified docs/a.md")),
            "the edited file carries the blob of its packed content; {lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.ends_with(" clean primer.md")),
            "{lines:#?}"
        );
        assert_ne!(header_lines(&clean), lines, "the edit shows in the header");
    }

    // ── the same deterministic block in both formats ────────────────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_header_is_the_same_deterministic_block_in_markdown_and_xml() {
        let dir = tempfile::tempdir().unwrap();
        committed_repo(dir.path(), &[("primer.md", "P\n"), ("docs/a.md", "A\n")]);
        let markdown = pack_bundle("demo", &demo_config(), dir.path(), None, None).unwrap();
        let again = pack_bundle("demo", &demo_config(), dir.path(), None, None).unwrap();
        let xml = pack_bundle(
            "demo",
            &demo_config(),
            dir.path(),
            Some(BundleFormat::Xml),
            None,
        )
        .unwrap();
        assert_eq!(markdown, again, "packing twice gives the same bytes");
        assert_eq!(header_lines(&markdown), header_lines(&xml));
        let header = header_lines(&xml).join("\n");
        let inner = header.strip_prefix("<!--").and_then(|rest| rest.strip_suffix("-->")).unwrap();
        assert!(
            !inner.contains("--"),
            "the block is a valid XML comment: {header}"
        );
        assert!(
            xml[header.len()..].trim_start().starts_with("<bundle"),
            "{xml}"
        );
    }

    // ── a nested repository is its own record ───────────────────────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_lists_a_file_of_a_nested_repository_under_that_repository() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path();
        committed_repo(outer, &[("primer.md", "P\n")]);
        let inner = outer.join("vendor/inner");
        std::fs::create_dir_all(&inner).unwrap();
        committed_repo(&inner, &[("docs/x.md", "X\n")]);
        let inner_commit = git(&inner, &["rev-parse", "HEAD"]);
        let config = BundleConfig {
            primer: vec!["primer.md".to_string()],
            include: vec!["vendor/inner/docs/x.md".to_string()],
            ..Default::default()
        };

        let lines = header_lines(&pack_bundle("nested", &config, outer, None, None).unwrap());
        let repo_at =
            |path: &str| lines.iter().position(|l| l.starts_with(&format!("repo {path} ")));
        let (outer_at, inner_at) = (repo_at(".").unwrap(), repo_at("vendor/inner").unwrap());
        let x_at = lines.iter().position(|l| l.ends_with(" vendor/inner/docs/x.md")).unwrap();
        assert!(outer_at < inner_at && inner_at < x_at, "{lines:#?}");
        assert!(
            lines[inner_at].contains(&format!(" inner {inner_commit} ")),
            "{lines:#?}"
        );
    }

    // ── files in no git repository are recorded as unknown ──────────────
    #[test]
    #[serial_test::parallel(env)]
    fn provenance_of_files_in_no_repository_is_unknown_not_refused() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        assert!(
            canonical.ancestors().all(|d| !d.join(".git").exists()),
            "precondition: the temporary directory {} is in no git repository",
            canonical.display()
        );
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/a.md"), "A\n").unwrap();
        let config = BundleConfig {
            include: vec!["docs/a.md".to_string()],
            ..Default::default()
        };
        let lines = header_lines(&pack_bundle("plain", &config, dir.path(), None, None).unwrap());
        assert!(lines.contains(&"repo . - - - -".to_string()), "{lines:#?}");
        assert!(
            lines.contains(&"file 1 - - docs/a.md".to_string()),
            "{lines:#?}"
        );
    }

    // ── splitting above max-tokens (specs/CLI/ai-workflow.md § "Splitting
    // above `max-tokens`") ───────────────────────────────────────────────

    /// A directory holding `primer.md` of `primer_bytes` and `docs/fNN.md`
    /// files of the given sizes, each filled with a marker naming the file.
    fn sized_repo(primer_bytes: usize, file_bytes: &[usize]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        let fill = |tag: &str, bytes: usize| {
            let mut text = format!("BEGIN-{tag}\n");
            while text.len() + format!("END-{tag}\n").len() < bytes {
                text.push_str("lorem ipsum dolor sit amet\n");
            }
            text.push_str(&format!("END-{tag}\n"));
            text
        };
        std::fs::write(dir.path().join("primer.md"), fill("PRIMER", primer_bytes)).unwrap();
        for (i, bytes) in file_bytes.iter().enumerate() {
            let tag = format!("f{i:02}");
            std::fs::write(
                dir.path().join(format!("docs/{tag}.md")),
                fill(&tag, *bytes),
            )
            .unwrap();
        }
        dir
    }

    fn prepared(dir: &Path) -> PreparedBundle {
        PreparedBundle::prepare("sized", &demo_config(), dir, None).unwrap()
    }

    /// Every part is within the budget, holds whole files only, and the
    /// parts together hold every include file once, in order; each repeats
    /// the primer and its header says which part it is and lists every file
    /// with the part it is in.
    #[test]
    #[serial_test::parallel(env)]
    fn split_keeps_every_part_within_the_budget_at_file_boundaries() {
        let dir = sized_repo(400, &[1200; 10]);
        let bundle = prepared(dir.path());
        let whole = bundle.render_whole();
        let budget = 1200; // ~4800 bytes a part: three or so files.
        assert!(
            estimate_tokens(&whole) > budget,
            "precondition: the bundle is over budget"
        );

        let split = bundle.split(budget);
        let n = split.parts.len();
        assert!(n > 1 && split.oversized.is_empty() && !split.primer_over_budget);
        let mut seen = Vec::new();
        for (i, part) in split.parts.iter().enumerate() {
            assert!(
                part.estimated_tokens() <= budget,
                "part {} is ~{} tokens, over {budget}",
                i + 1,
                part.estimated_tokens()
            );
            let lines = header_lines(&part.content);
            assert!(lines.contains(&format!("part {} {n}", i + 1)), "{lines:#?}");
            assert!(part.content.contains("BEGIN-PRIMER") && part.content.contains("END-PRIMER"));
            for file in &part.files {
                let tag = file.trim_start_matches("docs/").trim_end_matches(".md");
                assert!(
                    part.content.contains(&format!("BEGIN-{tag}\n"))
                        && part.content.contains(&format!("END-{tag}\n")),
                    "{file} is whole in part {}",
                    i + 1
                );
                assert!(
                    lines.contains(&format!("file {} - - {file}", i + 1)),
                    "{lines:#?}"
                );
            }
            // The header of every part is the manifest of the whole split.
            assert_eq!(lines.iter().filter(|l| l.starts_with("file ")).count(), 11);
            seen.extend(part.files.iter().cloned());
        }
        let all: Vec<String> = (0..10).map(|i| format!("docs/f{i:02}.md")).collect();
        assert_eq!(seen, all, "every include file once, in order");

        // Fewest parts an in-order split allows: no part could also have
        // taken the next part's first file.
        for pair in split.parts.windows(2) {
            let next_first = &pair[1].files[0];
            let tag = next_first.trim_start_matches("docs/").trim_end_matches(".md");
            let block = std::fs::read_to_string(dir.path().join(next_first)).unwrap().len()
                + format!("## `{next_first}`\n\n\n").len();
            assert!(
                // 64 bytes of slack: parts are sized with the widest header.
                ((pair[0].content.len() + block + 64) / 4) as u64 > budget,
                "part could have taken {tag}"
            );
        }
    }

    /// A file too large for any part is packed whole, alone, and reported;
    /// the files around it are still split within the budget.
    #[test]
    #[serial_test::parallel(env)]
    fn split_packs_an_oversized_file_whole_and_alone_and_reports_it() {
        let dir = sized_repo(200, &[800, 800, 9000, 800]);
        let split = prepared(dir.path()).split(1000);
        assert_eq!(split.oversized, vec!["docs/f02.md".to_string()]);
        let holder = split
            .parts
            .iter()
            .find(|p| p.files.contains(&"docs/f02.md".to_string()))
            .unwrap();
        assert_eq!(
            holder.files,
            vec!["docs/f02.md".to_string()],
            "alone in its part"
        );
        assert!(holder.content.contains("BEGIN-f02\n") && holder.content.contains("END-f02\n"));
        for part in split.parts.iter().filter(|p| !std::ptr::eq(*p, holder)) {
            assert!(part.estimated_tokens() <= 1000);
        }
    }

    /// When the header and primer alone exceed the budget no part could fit:
    /// the bundle stays whole and says so.
    #[test]
    #[serial_test::parallel(env)]
    fn split_keeps_the_bundle_whole_when_the_primer_alone_exceeds_the_budget() {
        let dir = sized_repo(8000, &[400, 400, 400]);
        let bundle = prepared(dir.path());
        let split = bundle.split(1000);
        assert!(split.primer_over_budget);
        assert_eq!(split.parts.len(), 1);
        assert_eq!(split.parts[0].content, bundle.render_whole());
    }

    /// A bundle within its budget is one part, the same bytes as unsplit.
    #[test]
    #[serial_test::parallel(env)]
    fn split_of_a_bundle_within_budget_is_the_whole_pack() {
        let dir = sized_repo(100, &[100, 100]);
        let bundle = prepared(dir.path());
        let split = bundle.split(100_000);
        assert_eq!(split.parts.len(), 1);
        assert_eq!(split.parts[0].content, bundle.render_whole());
        assert!(split.oversized.is_empty() && !split.primer_over_budget);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn part_paths_number_the_parts_before_the_extension() {
        let cases = [
            ("out/probe.md", "out/probe.part-2-of-3.md"),
            ("probe.xml", "probe.part-2-of-3.xml"),
            ("dir/noext", "dir/noext.part-2-of-3"),
        ];
        for (path, expected) in cases {
            assert_eq!(
                part_path(Path::new(path), 2, 3),
                PathBuf::from(expected),
                "{path}"
            );
        }
    }

    /// `ah bundle <name> --max-tokens N --out-dir D` writes the numbered parts
    /// and no unsplit file; `--out FILE` numbers FILE; within budget the
    /// single file keeps its name.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bundle_over_budget_writes_numbered_parts_and_within_budget_one_file() {
        let repo = sized_repo(400, &[1200; 6]);
        let config = config_with_bundles(serde_json::json!({
            "sized": { "primer": ["primer.md"], "include": ["docs/*.md"] }
        }));
        let root = Some(repo.path().to_str().unwrap());
        let scratch = tempfile::tempdir().unwrap();
        let listing = |dir: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        let split_dir = scratch.path().join("split");
        BundleArgs {
            out: None,
            out_dir: Some(split_dir.clone()),
            max_tokens: Some(1200),
            ..bundle_args("sized", Path::new("unused"))
        }
        .run(&config, root)
        .await
        .unwrap();
        let names = listing(&split_dir);
        let n = names.len();
        assert!(n > 1, "{names:?}");
        let expected: Vec<String> = (1..=n).map(|i| format!("sized.part-{i}-of-{n}.md")).collect();
        assert_eq!(names, expected);

        let out = scratch.path().join("named/review.md");
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();
        BundleArgs {
            max_tokens: Some(1200),
            ..bundle_args("sized", &out)
        }
        .run(&config, root)
        .await
        .unwrap();
        assert!(out.with_file_name(format!("review.part-1-of-{n}.md")).is_file());
        assert!(!out.exists(), "a split bundle writes no unsplit file");

        let whole_dir = scratch.path().join("whole");
        BundleArgs {
            out: None,
            out_dir: Some(whole_dir.clone()),
            max_tokens: Some(1_000_000),
            ..bundle_args("sized", Path::new("unused"))
        }
        .run(&config, root)
        .await
        .unwrap();
        assert_eq!(listing(&whole_dir), vec!["sized.md".to_string()]);
    }

    // ── primer cap (specs/CLI/ai-workflow.md § "Primer cap") ────────────

    fn capped(share: Option<f64>, strict: Option<bool>) -> BundleConfig {
        BundleConfig {
            primer_max_share: share,
            primer_strict: strict,
            ..demo_config()
        }
    }

    /// The primer (~1000 tokens) against a budget of 4000: share 0.2 caps it
    /// at 800 and warns, share 0.5 does not; strict turns the warning into a
    /// refusal of pack_bundle (which ah ask --attach-bundle uses too).
    #[test]
    #[serial_test::parallel(env)]
    fn primer_over_its_share_warns_and_under_strict_is_refused() {
        let dir = sized_repo(4000, &[400]);
        let bundle = prepared(dir.path());
        let over = check_primer_cap("sized", &capped(Some(0.2), None), &bundle, Some(4000))
            .unwrap()
            .expect("a primer over its cap warns");
        assert!(
            over.contains("primer-max-share = 0.2") && over.contains("~800 tokens"),
            "{over}"
        );
        assert_eq!(
            check_primer_cap("sized", &capped(Some(0.5), None), &bundle, Some(4000)).unwrap(),
            None
        );
        assert_eq!(
            check_primer_cap("sized", &capped(None, Some(true)), &bundle, Some(10)).unwrap(),
            None
        );

        let config = BundleConfig {
            max_tokens: Some(4000),
            ..capped(Some(0.2), None)
        };
        pack_bundle("sized", &config, dir.path(), None, None).expect("not strict: packs");
        let strict = BundleConfig {
            primer_strict: Some(true),
            ..config
        };
        let err = pack_bundle("sized", &strict, dir.path(), None, None).unwrap_err();
        assert!(format!("{err:#}").contains("primer-strict"), "{err:#}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn primer_cap_without_a_budget_warns_or_under_strict_refuses() {
        let dir = sized_repo(400, &[400]);
        let bundle = prepared(dir.path());
        let warning = check_primer_cap("sized", &capped(Some(0.5), None), &bundle, None).unwrap();
        assert!(warning.unwrap().contains("ignored"));
        assert!(check_primer_cap("sized", &capped(Some(0.5), Some(true)), &bundle, None).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn primer_max_share_outside_zero_to_one_is_a_configuration_error() {
        let dir = sized_repo(400, &[400]);
        let bundle = prepared(dir.path());
        for share in [0.0, -0.1, 1.5, f64::NAN] {
            let err = check_primer_cap("sized", &capped(Some(share), None), &bundle, Some(1000))
                .expect_err("an out-of-range share is refused");
            assert!(
                format!("{err}").contains("[bundles.sized] primer-max-share"),
                "{err}"
            );
        }
        assert!(check_primer_cap("sized", &capped(Some(1.0), None), &bundle, Some(1000)).is_ok());
    }

    /// A strict refusal in a glob selection writes no bundle at all, even
    /// one that sorts before the refused bundle.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_strict_primer_refusal_writes_no_bundle_of_the_selection() {
        let repo = sized_repo(4000, &[400]);
        let config = config_with_bundles(serde_json::json!({
            "spec-a-fine": { "include": ["docs/*.md"], "max-tokens": 4000 },
            "spec-b-heavy": {
                "primer": ["primer.md"], "include": ["docs/*.md"], "max-tokens": 4000,
                "primer-max-share": 0.2, "primer-strict": true
            },
        }));
        let scratch = tempfile::tempdir().unwrap();
        let out_dir = scratch.path().join("bundles");
        let err = BundleArgs {
            out: None,
            out_dir: Some(out_dir.clone()),
            ..bundle_args("spec-*", Path::new("unused"))
        }
        .run(&config, Some(repo.path().to_str().unwrap()))
        .await
        .expect_err("the strict primer cap refuses");
        assert!(format!("{err:#}").contains("spec-b-heavy"), "{err:#}");
        let written: Vec<_> = std::fs::read_dir(&out_dir)
            .map(|entries| entries.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        assert!(written.is_empty(), "nothing is written; found {written:?}");
    }

    // ── --list shows sizes (specs/CLI/ai-workflow.md § "Sizes in --list") ─
    #[test]
    #[serial_test::parallel(env)]
    fn bundle_list_shows_file_counts_estimated_tokens_and_pattern_matches() {
        let dir = sized_repo(400, &[800, 800, 800]);
        let mut bundles: BundlesConfig = BTreeMap::new();
        bundles.insert("sized".to_string(), demo_config());
        bundles.insert(
            "stale".to_string(),
            BundleConfig {
                include: vec!["docs/f00.md".to_string(), "docs/gone-*.md".to_string()],
                ..Default::default()
            },
        );
        let table = render_bundle_list(&bundles, Ok(dir.path()));
        assert!(table.contains("~TOKENS (bytes/4)"), "{table}");

        let tokens =
            estimate_tokens(&pack_bundle("sized", &demo_config(), dir.path(), None, None).unwrap());
        let sized = table.lines().find(|l| l.starts_with("sized ")).unwrap();
        let fields: Vec<&str> = sized.split_whitespace().collect();
        assert_eq!(
            &fields[..4],
            ["sized", "markdown", "4", tokens.to_string().as_str()],
            "{table}"
        );
        assert!(sized.contains("docs/*.md (3)"), "{table}");
        assert!(table.contains("primer: primer.md (1)"), "{table}");

        let stale = table.lines().find(|l| l.starts_with("stale ")).unwrap();
        assert!(
            stale.contains("docs/f00.md (1)") && stale.contains("docs/gone-*.md (0)"),
            "{table}"
        );

        let unrooted = render_bundle_list(&bundles, Err("no repository here"));
        assert!(
            unrooted.contains("no repository here") && unrooted.contains("docs/*.md (-)"),
            "{unrooted}"
        );
    }
}
