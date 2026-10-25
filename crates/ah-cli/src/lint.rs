// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah lint` — Unified linting for AH-specific file formats.
//!
//! The milestone-file linter runs in-process here. It validates milestone
//! files according to the specification in `specs/Milestones-Files.md`
//! (also applied to legacy `.status.org` and `.plan.org` files). It checks:
//!
//! - Property syntax (must use :PROPERTIES: blocks, not #+PROPERTY:)
//! - Document structure (inline plans and milestone wiki roots/detail pages)
//! - Milestone structure (required subsections: Deliverables, Verification)
//! - Property values (valid dates, status values, etc.)
//! - Test verification (file paths exist, test names exist in files)
//! - Path validation (Key Source Files paths exist)

mod parser;
mod rules;
pub mod status_gate;

use clap::Args;
use colored::Colorize;
use parser::StatusFile;
use rules::{LintError, LintResult, LintWarning};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct LintArgs {
    /// Files to lint (if empty, discovers all AH files in the project)
    pub files: Vec<PathBuf>,

    /// Auto-fix issues where possible
    #[arg(long)]
    pub fix: bool,

    /// Additionally verify that every non-pending verification pointer
    /// resolves to a real test (milestone files). Opt-in: the pre-commit hook
    /// runs plain `ah lint` and checks structure/vocabulary only.
    #[arg(long)]
    pub check_tests: bool,

    /// Additionally verify that every Key Source Files path exists
    /// (milestone files). Opt-in for the same reason as `--check-tests`.
    #[arg(long)]
    pub check_paths: bool,

    /// Run the evidence-derived milestone status gate: fail the build when a
    /// milestone whose `:status:` is `completed` has any linked verification
    /// test that is not `passing`. This is the CI status-gate deliverable
    /// (Durable-Execution-State-and-HA M8); status must be evidence-derived,
    /// not a hand-set label. Combinable with the ordinary structure lint.
    #[arg(long)]
    pub status_gate: bool,

    /// Output format
    #[arg(long, value_enum, default_value = "text")]
    pub format: LintOutputFormat,
}

#[derive(Clone, clap::ValueEnum)]
pub enum LintOutputFormat {
    Text,
    Json,
}

pub async fn run(args: &LintArgs, repo_root: &Path) -> anyhow::Result<()> {
    let _ = args.fix; // auto-fix is not implemented; flag accepted for compatibility

    let files = if args.files.is_empty() {
        discover_lintable_files(repo_root)
    } else {
        // Explicit arguments may be files or directories. Directories are
        // expanded by discovering all AH lint files beneath them.
        let mut expanded = Vec::new();
        for path in &args.files {
            if path.is_dir() {
                discover_recursive(path, &mut expanded);
            } else {
                expanded.push(path.clone());
            }
        }
        expanded.sort();
        expanded
    };

    // Only keep AH-specific structured files; warn about anything else.
    let files = collect_files(&files);

    if files.is_empty() {
        match &args.format {
            LintOutputFormat::Text => {
                eprintln!("{}", "No AH lint files found".yellow());
            }
            LintOutputFormat::Json => {}
        }
        return Ok(());
    }

    // Test-existence and path checking are both opt-in, per
    // `specs/Milestones-Files.md` §"Test Name Validation" /
    // §"Path Validation": plain `ah lint` (what the pre-commit hook runs)
    // validates structure and vocabulary only. `check_paths` used to be
    // hard-wired to `false`, which made `check_file_paths` unreachable from
    // the CLI; `--check-paths` is the flag the spec names for it.
    let check_tests = args.check_tests;
    let check_paths = args.check_paths;

    let mut total_errors = 0;
    let mut total_warnings = 0;

    // The structural lint (sections/properties/vocabulary/test-existence) is
    // the default. `--status-gate` is a FOCUSED check that runs ONLY the
    // evidence-derived status gate, so a CI gate job reports exactly the
    // completed-but-failing violations without being conflated with unrelated
    // structural debt. The two checks are still composable: run `ah lint`
    // (structure) and `ah lint --status-gate` (status) as separate steps.
    if !args.status_gate {
        for file_path in &files {
            let result = lint_file(file_path, check_tests, check_paths)?;

            if let LintOutputFormat::Text = &args.format {
                print_result(file_path, &result);
            }

            total_errors += result.errors.len();
            total_warnings += result.warnings.len();
        }
    }

    // Evidence-derived status gate (M8 deliverable): a milestone may only
    // claim `:status: completed` when every linked verification test is
    // passing. Each violation counts as a hard error.
    if args.status_gate {
        for file_path in &files {
            // The gate only judges milestone files; `.plan.org` / `.status.org`
            // are still parsed by the same tree, so the section walk is a no-op
            // for files without a `* Milestones` section.
            let violations = status_gate::check_path(file_path)?;
            for v in &violations {
                if let LintOutputFormat::Text = &args.format {
                    println!("\n{}:", file_path.display().to_string().bold());
                    println!(
                        "  {} {}:{}: milestone '{}' is :status: completed but verification test '{}' is '{}' (not passing); status must be evidence-derived",
                        "[STATUS-GATE]".red().bold(),
                        "Line".dimmed(),
                        v.test_line,
                        v.milestone_title,
                        v.test_name,
                        v.test_status,
                    );
                }
            }
            total_errors += violations.len();
        }
    }

    if let LintOutputFormat::Text = &args.format {
        println!();
        if total_errors == 0 && total_warnings == 0 {
            println!(
                "{} {} file(s) checked, no issues found",
                "✓".green(),
                files.len()
            );
        } else {
            println!(
                "{} error(s), {} warning(s) in {} file(s)",
                total_errors.to_string().red(),
                total_warnings.to_string().yellow(),
                files.len()
            );
        }
    }

    if total_errors > 0 {
        anyhow::bail!("Linting failed: {} error(s) found", total_errors);
    }

    Ok(())
}

/// The directory name that makes a file an issue.
///
/// `ah-lib/specs/Issue-Files.md` § "File Naming and Location": "The directory
/// is `issues/` at the repository root, and it is what makes a file an issue."
/// The substrate agrees — `ah_notification_routing::ISSUES_DIR` is the same
/// constant on the confirmation side.
const ISSUES_DIR: &str = "issues";

/// Directory names discovery never walks into.
///
/// Pruning is discovery's business and deliberately NOT [`ah_lint_kind`]'s. A
/// predicate that rejected any path with one of these names among its
/// ancestors would reject every file in a checkout that happens to live under
/// a directory called `target` or `vendor` — and because `collect_files` drops
/// what the predicate rejects, that is the silent-no-op this module's dispatch
/// is written to avoid, reintroduced through the back door. So a file inside a
/// vendored `issues/` is invisible to the walk and still lintable when a caller
/// names it, which is the one difference
/// `test_discovery_and_the_single_file_predicate_agree_about_issues` asserts
/// rather than ignores.
///
/// `.direnv` is on the list because of this milestone, and the measurement is
/// worth keeping: `.direnv/flake-inputs/*` are symlinks into `/nix/store`, and
/// one of this repository's own flake inputs is a source snapshot of this
/// repository carrying a **pre-migration** `issues/` corpus of 48 Markdown
/// records. Adding `issues/` to the dispatch therefore handed bare `ah lint`
/// 47 errors and 93 warnings about files in a read-only build cache that
/// nobody can fix — the vendored-`issues/` case this list exists for, arriving
/// under a directory name that was not on it. It also takes 303 pre-existing
/// errors from the flake inputs' own `.milestones.org` files out of the gate's
/// output, which were never this repository's to answer for either.
const UNWALKED_DIRS: [&str; 6] = [
    "node_modules",
    "target",
    ".git",
    ".yarn",
    ".direnv",
    "vendor",
];

/// Which rule set a path routes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LintKind {
    /// A milestone-family file: `.milestones.org`, `.plan.org`, or legacy
    /// `.status.org`, wherever it lives.
    Milestone,
    /// A bare `<date>-<slug>.org` under a directory named `issues/`.
    Issue,
    /// A `.md` under a directory named `issues/`: accepted during the migration
    /// and reported as deprecated-format.
    MarkdownIssue,
}

/// What rule set this path routes through, or `None` if the linter does not
/// handle it.
///
/// THIS IS THE ONLY PLACE THE QUESTION IS ANSWERED, and that is the whole point
/// of the function. The dispatch used to be three independent copies of the
/// answer — this predicate, `collect_files`'s diagnostic, and
/// `discover_recursive`'s suffix list — and the milestone rename (commit
/// 7f9093e9) changed one of them and not the others, which made the linter
/// silently validate nothing: the pre-commit hook handed it `.milestones.org`
/// files and the predicate dropped every one of them. Adding issue files is the
/// same shape of change, so the three sites now call this instead of each
/// carrying their own list.
///
/// The discrimination is NOT a suffix. `.org` alone also matches every
/// milestones, plan and status file in the tree, so an issue is identified by
/// its *directory* plus a bare name
/// (`ah-lib/specs/Issue-Files.md` § "Linting"). A `.milestones.org` that
/// happens to sit inside `issues/` is still a milestones file.
pub(crate) fn ah_lint_kind(path: &Path) -> Option<LintKind> {
    let name = path.file_name()?.to_string_lossy().to_string();

    let extension = path.extension().map(|e| e.to_string_lossy().to_string());
    if extension.as_deref() == Some("org")
        && (name.contains(".status.") || name.contains(".milestones.") || name.contains(".plan."))
    {
        return Some(LintKind::Milestone);
    }

    let in_issues_dir = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir.to_string_lossy() == ISSUES_DIR);
    if !in_issues_dir {
        return None;
    }
    match extension.as_deref() {
        Some("org") => Some(LintKind::Issue),
        Some("md") => Some(LintKind::MarkdownIssue),
        _ => None,
    }
}

/// Whether the path is an AH-specific structured file the linter handles:
/// `.status.org` (legacy), `.milestones.org`, `.plan.org`, or an issue file
/// under `issues/`. Delegates to [`ah_lint_kind`] so this site cannot drift
/// from discovery's.
fn is_ah_lint_file(path: &Path) -> bool {
    ah_lint_kind(path).is_some()
}

/// Filter the candidate paths down to the AH-specific structured files,
/// warning about any file the linter does not handle.
fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        if is_ah_lint_file(path) {
            files.push(path.clone());
        } else {
            eprintln!(
                "{}: {} is not a .milestones.org / .plan.org / .status.org file, nor an issue \
                 file under {ISSUES_DIR}/",
                "Warning".yellow(),
                path.display()
            );
        }
    }
    files
}

/// Lint a single AH file in-process, through the rule set its kind names.
fn lint_file(path: &Path, check_tests: bool, check_paths: bool) -> anyhow::Result<LintResult> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;

    match ah_lint_kind(path) {
        Some(LintKind::MarkdownIssue) => {
            Ok(rules::lint_markdown_issue(&content, path, check_paths))
        }
        Some(LintKind::Issue) => {
            let status_file = StatusFile::parse(&content, path)?;
            Ok(rules::lint_issue(&status_file, path, check_paths))
        }
        // A path the caller named explicitly that is not an issue runs the
        // milestone rules, which is what every caller before issues existed
        // got.
        _ => {
            let status_file = StatusFile::parse(&content, path)?;
            Ok(rules::lint(&status_file, path, check_tests, check_paths))
        }
    }
}

/// The pre-commit `milestone-lint` hook's verdict on one file, as error
/// messages. An empty vector means the hook would accept the file.
///
/// This reproduces exactly what the hook runs — plain `ah lint <file>`, i.e.
/// `--check-tests` and `--check-paths` OFF — because the hook's gate is that
/// command's exit code, and `run` above exits non-zero on errors only
/// (warnings are informational). Callers that need the stricter modes should
/// invoke `run` with the corresponding `LintArgs`.
///
/// Exposed so the repository can assert properties of its own lint
/// configuration in-process rather than by shelling out to a built `ah`
/// binary; see `crates/ah-cli/tests/milestone_lint_exclude_list.rs`, which
/// holds `.pre-commit-config.yaml`'s `milestone-lint` exclude list to the set
/// of files that genuinely fail. Returns only the messages, not the internal
/// diagnostic types, so the rule structs stay private.
pub fn plain_lint_errors(path: &Path) -> anyhow::Result<Vec<String>> {
    let result = lint_file(path, false, false)?;
    Ok(result
        .errors
        .into_iter()
        .map(|error| match error.line {
            Some(line) => format!("line {}: {}", line, error.message),
            None => error.message,
        })
        .collect())
}

/// Every dangling Key Source Files citation in one milestone file, as error
/// messages. An empty vector means every cited path exists.
///
/// This is `ah lint --check-paths`'s findings *and nothing else*: the
/// structural rules are deliberately excluded so a gate on dangling citations
/// cannot be reddened by unrelated structural debt, and — the direction that
/// actually bites — cannot be quietly greened by a caller filtering message
/// text. Conflating the modes is the mistake
/// `crates/ah-cli/tests/milestone_lint_exclude_list.rs` documents at length for
/// `--check-tests`; the same applies here.
///
/// Exposed so the repository can audit its own milestone files in-process,
/// without a built `ah` binary; see
/// `crates/ah-cli/tests/milestone_key_source_paths.rs`.
pub fn key_source_path_errors(path: &Path) -> anyhow::Result<Vec<String>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let status_file = StatusFile::parse(&content, path)?;

    Ok(rules::key_source_paths_only(&status_file, path)
        .errors
        .into_iter()
        .map(|error| match error.line {
            Some(line) => format!("line {}: {}", line, error.message),
            None => error.message,
        })
        .collect())
}

/// Every Key Source Files path cited by one milestone file, in document order.
///
/// The companion to [`key_source_path_errors`]: a gate that only ever asserts
/// "no errors" passes just as happily when nothing was parsed at all, which is
/// exactly how a broken extractor hides. Callers use this to assert the audit
/// actually read the entries it claims to have checked.
pub fn key_source_paths(path: &Path) -> anyhow::Result<Vec<String>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let status_file = StatusFile::parse(&content, path)?;

    let mut paths = Vec::new();
    let Some(milestones) = status_file
        .find_section("Milestones")
        .or_else(|| status_file.find_section("Milestone Content"))
    else {
        return Ok(paths);
    };
    for milestone in &milestones.subsections {
        for section in milestone.subsections.iter().filter(|s| s.title == "Key Source Files") {
            paths.extend(section.file_paths.iter().map(|entry| entry.path.clone()));
        }
    }
    Ok(paths)
}

/// Print lint results for a file.
fn print_result(path: &Path, result: &LintResult) {
    if result.errors.is_empty() && result.warnings.is_empty() {
        println!("{} {}", "✓".green(), path.display());
        return;
    }

    println!("\n{}:", path.display().to_string().bold());

    for error in &result.errors {
        print_error(error);
    }

    for warning in &result.warnings {
        print_warning(warning);
    }
}

fn print_error(error: &LintError) {
    let line_info = error.line.map(|l| format!(":{}", l)).unwrap_or_default();
    println!(
        "  {} {}{}: {}",
        "[ERROR]".red().bold(),
        "Line".dimmed(),
        line_info.dimmed(),
        error.message
    );
}

fn print_warning(warning: &LintWarning) {
    let line_info = warning.line.map(|l| format!(":{}", l)).unwrap_or_default();
    println!(
        "  {} {}{}: {}",
        "[WARN]".yellow().bold(),
        "Line".dimmed(),
        line_info.dimmed(),
        warning.message
    );
}

fn discover_lintable_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    discover_recursive(root, &mut files);
    files.sort();
    files
}

fn discover_recursive(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();

        // Skip common non-spec directories
        if path.is_dir() {
            if !UNWALKED_DIRS.contains(&name.as_ref()) {
                discover_recursive(&path, files);
            }
            continue;
        }

        // Collect whatever the single-file predicate would accept. Asking the
        // same function rather than repeating its answer is what keeps the two
        // sites from disagreeing; see `ah_lint_kind`.
        if ah_lint_kind(&path).is_some() {
            files.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every file in a tree, in sorted order, with nothing pruned.
    ///
    /// Deliberately NOT `discover_recursive`: a test that compares discovery to
    /// itself proves nothing. This walks everything, including the directories
    /// discovery prunes, so the comparison below can say which files the two
    /// sites genuinely disagree about.
    fn every_file(dir: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                every_file(&path, files);
            } else {
                files.push(path);
            }
        }
        files.sort();
    }

    /// A tree with an issue corpus, a milestones directory, a milestones file
    /// hiding *inside* `issues/`, a bare `.org` that is neither, and a decoy
    /// `issues/` vendored under `node_modules`.
    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a temporary directory");
        let write = |relative: &str| {
            let path = root.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::write(&path, "#+TITLE: x\n").expect("write");
        };
        write("issues/2026-10-07-a-defect.org");
        write("issues/2026-10-06-another-defect.org");
        write("issues/2026-10-05-an-unconverted-defect.md");
        write("issues/README.md");
        write("issues/Legacy.milestones.org");
        write("milestones/Thing.milestones.org");
        write("milestones/Thing.plan.org");
        write("milestones/Thing.status.org");
        write("docs/2026-10-07-not-an-issue.org");
        write("docs/notes.txt");
        write("node_modules/vendored/issues/2026-10-07-a-decoy.org");
        write(".direnv/flake-inputs/abc123-source/issues/2026-10-07-a-cached-decoy.org");
        root
    }

    /// The dispatch predicate discriminates by **directory**, not by suffix.
    ///
    /// The whole reason issues needed a directory predicate rather than a
    /// suffix is that `.org` alone also matches every milestones, plan and
    /// status file in the tree (`ah-lib/specs/Issue-Files.md` § "Linting").
    /// Widening the predicate to the `.org` suffix would push all 162 of them
    /// through a rule set that requires `* Observed` and a `:recorded:` date,
    /// and a `.milestones.org` that happens to sit inside `issues/` is still a
    /// milestones file.
    ///
    /// @tag issues
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_bare_org_under_issues_is_lintable_and_a_milestones_org_is_not() {
        let root = tree();
        let kind = |relative: &str| ah_lint_kind(&root.path().join(relative));

        // A bare `<date>-<slug>.org` under `issues/` is an issue.
        assert_eq!(
            kind("issues/2026-10-07-a-defect.org"),
            Some(LintKind::Issue),
            "a bare .org under issues/ is what makes a file an issue",
        );
        // The same name one directory over is nothing the linter handles. This
        // is the assertion the `.org`-suffix widening fails.
        assert_eq!(
            kind("docs/2026-10-07-not-an-issue.org"),
            None,
            "a bare .org outside issues/ is not an issue; the discriminator is the directory",
        );
        // And a milestones file is still a milestones file wherever it sits —
        // including inside `issues/`.
        assert_eq!(
            kind("milestones/Thing.milestones.org"),
            Some(LintKind::Milestone)
        );
        assert_eq!(kind("milestones/Thing.plan.org"), Some(LintKind::Milestone));
        assert_eq!(
            kind("milestones/Thing.status.org"),
            Some(LintKind::Milestone)
        );
        assert_eq!(
            kind("issues/Legacy.milestones.org"),
            Some(LintKind::Milestone),
            "a .milestones.org inside issues/ routes through the milestone rules",
        );
        // Markdown under `issues/` is the migration window; Markdown that is
        // not an issue name is not an issue.
        assert_eq!(
            kind("issues/2026-10-05-an-unconverted-defect.md"),
            Some(LintKind::MarkdownIssue),
        );
        assert_eq!(kind("docs/notes.txt"), None);
    }

    /// Discovery and the single-file predicate answer the same question.
    ///
    /// THIS IS THE PROPERTY, not that each site works. `is_ah_lint_file`'s own
    /// doc comment records why: the milestone rename changed one of the three
    /// dispatch sites and not the others, the pre-commit hook started handing
    /// the linter `.milestones.org` files, `collect_files` dropped every one of
    /// them, and the linter silently validated nothing while exiting zero. Each
    /// site read correctly on its own; the bug was that they disagreed.
    ///
    /// The decoy `issues/` under `node_modules` is the one path where the two
    /// sites legitimately differ, and the difference is asserted rather than
    /// ignored: discovery prunes the directory, so the file is never offered,
    /// while a caller who names it explicitly still gets it linted. Pushing the
    /// prune into the predicate instead would make a checkout under a directory
    /// called `target` lint nothing at all, which is the same silent no-op in a
    /// new disguise — see [`UNWALKED_DIRS`].
    ///
    /// @tag issues
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_discovery_and_the_single_file_predicate_agree_about_issues() {
        let root = tree();
        // Two decoys, and the second is the one the real tree actually has: a
        // flake input under `.direnv` is a symlink into `/nix/store` holding a
        // snapshot of this repository, pre-migration `issues/` corpus and all.
        // A fixture with only the `node_modules` shape models a case this
        // checkout does not have while missing the one it does.
        let mut decoys = vec![
            root.path().join("node_modules/vendored/issues/2026-10-07-a-decoy.org"),
            root.path()
                .join(".direnv/flake-inputs/abc123-source/issues/2026-10-07-a-cached-decoy.org"),
        ];
        decoys.sort();

        let mut all = Vec::new();
        every_file(root.path(), &mut all);
        // Vacuity guard: the comparison below is only worth making over a tree
        // that actually holds all three shapes.
        assert!(
            all.len() >= 11,
            "the fixture tree is not the tree this test describes: {all:?}"
        );
        for decoy in &decoys {
            assert!(
                all.contains(decoy),
                "the decoy {} must exist for its pruning to mean anything",
                decoy.display(),
            );
        }

        let discovered: BTreeSet<PathBuf> =
            discover_lintable_files(root.path()).into_iter().collect();
        let accepted: BTreeSet<PathBuf> =
            all.iter().filter(|path| is_ah_lint_file(path)).cloned().collect();

        // The premise, asserted before the conclusion: both sites found
        // something. A pair of empty sets is equal, and that equality is
        // exactly the silent-no-op this test exists to catch.
        assert!(!discovered.is_empty(), "discovery found nothing");
        assert!(!accepted.is_empty(), "the predicate accepted nothing");
        assert!(
            discovered.iter().any(|path| ah_lint_kind(path) == Some(LintKind::Issue)),
            "discovery found no issue file, so this test would pass with the issue arm deleted",
        );
        assert!(
            discovered.iter().any(|path| ah_lint_kind(path) == Some(LintKind::Milestone)),
            "discovery found no milestones file",
        );

        // Every file discovery offers, `collect_files` keeps. This is the
        // direction that bit: a file discovered and then dropped is a file
        // nothing validates.
        assert_eq!(
            discovered.difference(&accepted).collect::<Vec<_>>(),
            Vec::<&PathBuf>::new(),
            "discovery offered files the predicate rejects, so collect_files would drop them \
             and the linter would validate nothing",
        );

        // And the only things the predicate accepts that discovery does not
        // offer are the pruned decoys. Asserted as the exact difference rather
        // than as a set equality, which would hide any OTHER disagreement — the
        // disagreement being the bug class this cell exists for.
        assert_eq!(
            accepted.difference(&discovered).cloned().collect::<Vec<_>>(),
            decoys,
            "the two sites disagree about something other than the pruned decoys",
        );
    }
}
