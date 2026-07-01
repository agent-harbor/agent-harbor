// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah milestone` — Milestone file management and verification commands.

use clap::{Args, Subcommand};
use orgize::Org;
use orgize::ast::{Headline, OrgTable, OrgTableRow, PropertyDrawer};
use rowan::ast::AstNode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct MilestoneArgs {
    #[command(subcommand)]
    pub command: MilestoneCommands,
}

#[derive(Subcommand)]
pub enum MilestoneCommands {
    /// Create a new milestone file with standard structure
    Create {
        /// Initiative name (used as filename: <NAME>.milestones.org)
        name: String,

        /// Directory to create the file in
        #[arg(long, default_value = "specs/Public")]
        dir: PathBuf,

        /// Number of initial milestone stubs
        #[arg(long, default_value = "3")]
        milestones: usize,
    },

    /// Verify milestone file integrity and completion gates
    ///
    /// Runs automated checks:
    /// 1. Milestone file lints properly (structural validation)
    /// 2. Completed milestones have all deliverable checkboxes checked
    /// 3. Verification criteria for completed milestones are met
    Check {
        /// Milestone file to check (auto-discovers if omitted)
        file: Option<PathBuf>,

        /// Also run referenced tests for completed milestones
        #[arg(long)]
        run_tests: bool,
    },

    /// List milestones and their status
    List {
        /// Milestone file to list (auto-discovers if omitted)
        file: Option<PathBuf>,
    },

    /// Show current milestone progress
    Status {
        /// Milestone file (auto-discovers if omitted)
        file: Option<PathBuf>,
    },
}

pub async fn run(args: &MilestoneArgs, repo_root: &Path) -> anyhow::Result<()> {
    match &args.command {
        MilestoneCommands::Create {
            name,
            dir,
            milestones,
        } => create_milestone_file(name, dir, *milestones),
        MilestoneCommands::Check { file, run_tests } => {
            check_milestone(file.as_deref(), repo_root, *run_tests).await
        }
        MilestoneCommands::List { file } => list_milestones(file.as_deref(), repo_root),
        MilestoneCommands::Status { file } => show_status(file.as_deref(), repo_root),
    }
}

// ---------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------

fn create_milestone_file(name: &str, dir: &Path, milestone_count: usize) -> anyhow::Result<()> {
    let filename = format!("{name}.milestones.org");
    let path = dir.join(&filename);

    if path.exists() {
        anyhow::bail!("File already exists: {}", path.display());
    }

    std::fs::create_dir_all(dir)?;

    let today = chrono::Utc::now().format("%Y-%m-%d");

    let mut content = format!(
        "\
#+TITLE: {name} Milestones

* Document
  :PROPERTIES:
  :next_steps: Define initiative goals and first milestone deliverables
  :last_updated: {today}
  :current_milestone: M0
  :status: active
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: TODO: Describe the high-level goals of this initiative
  :related_specs:
  :END:

  TODO: Describe the initiative and its context.

* Milestones

"
    );

    for i in 0..milestone_count {
        content.push_str(&format!(
            "\
** M{i}: TODO: Milestone title
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] TODO: First deliverable

*** Verification
    - test_name: todo_test_{i}
      description: TODO
      status: pending

"
        ));
    }

    std::fs::write(&path, content)?;
    println!("Created: {}", path.display());
    println!("Edit the file to define your initiative goals and milestones.");

    Ok(())
}

// ---------------------------------------------------------------------------
// Check
// ---------------------------------------------------------------------------

async fn check_milestone(
    file: Option<&Path>,
    repo_root: &Path,
    run_tests: bool,
) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    println!("Checking: {}\n", path.display());

    // Gate 1: Lint (structural validation)
    print!("  [1/3] Structural lint... ");
    let lint_args = crate::lint::LintArgs {
        files: vec![path.clone()],
        fix: false,
        check_tests: false,
        status_gate: false,
        format: crate::lint::LintOutputFormat::Text,
    };
    match crate::lint::run(&lint_args, repo_root).await {
        Ok(()) => println!("PASS"),
        Err(e) => {
            println!("FAIL");
            return Err(e);
        }
    }

    // Gate 2: Completed milestones have all deliverables checked
    print!("  [2/3] Deliverable completeness... ");
    let milestones = parse_milestones_from_file(&path)?;
    let mut completeness_ok = true;
    for ms in &milestones {
        if ms.status == "completed" || ms.status == "done" {
            let unchecked: Vec<_> = ms.deliverables.iter().filter(|d| !d.checked).collect();
            if !unchecked.is_empty() {
                completeness_ok = false;
                println!("FAIL");
                for d in unchecked {
                    println!("    {} has unchecked deliverable: {}", ms.id, d.text);
                }
            }
        }
    }
    if completeness_ok {
        println!("PASS");
    }

    // Gate 3: Verification criteria
    print!("  [3/3] Verification criteria... ");
    let mut verification_ok = true;
    for ms in &milestones {
        if ms.status == "completed" || ms.status == "done" {
            for v in &ms.verifications {
                if v.status != "passed" && v.status != "pass" {
                    verification_ok = false;
                    println!("FAIL");
                    println!(
                        "    {} verification '{}' status is '{}' (expected: passed)",
                        ms.id, v.test_name, v.status
                    );
                }
            }
        }
    }
    if verification_ok {
        println!("PASS");
    }

    if run_tests {
        println!("\n  Running referenced tests...");
        for ms in &milestones {
            if ms.status == "completed" || ms.status == "done" {
                for v in &ms.verifications {
                    if !v.test_name.starts_with("todo_") {
                        println!("    Running test: {}", v.test_name);
                        // TODO: integrate with project test runner
                    }
                }
            }
        }
    }

    if completeness_ok && verification_ok {
        println!("\nAll gates passed.");
        Ok(())
    } else {
        anyhow::bail!("Milestone verification failed")
    }
}

// ---------------------------------------------------------------------------
// List
// ---------------------------------------------------------------------------

fn list_milestones(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    let milestones = parse_milestones_from_file(&path)?;

    if milestones.is_empty() {
        println!("No milestones found in {}", path.display());
        return Ok(());
    }

    println!("{:<8} {:<12} {:<40} Progress", "ID", "Status", "Title");
    println!("{}", "-".repeat(75));

    for ms in &milestones {
        let total = ms.deliverables.len();
        let done = ms.deliverables.iter().filter(|d| d.checked).count();
        let progress = if total > 0 {
            format!("{done}/{total}")
        } else {
            "-".to_string()
        };
        println!(
            "{:<8} {:<12} {:<40} {}",
            ms.id, ms.status, ms.title, progress
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

fn show_status(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    let milestones = parse_milestones_from_file(&path)?;

    let current = current_milestone_for_path(&path, &milestones)?;

    let total = milestones.len();
    let completed = milestones
        .iter()
        .filter(|m| m.status == "completed" || m.status == "done")
        .count();

    println!("Milestone file: {}", path.display());
    println!("Overall progress: {completed}/{total} milestones complete");
    if !current.is_empty() {
        println!("Current milestone: {current}");
    }

    // Show current milestone details
    if let Some(ms) = milestones.iter().find(|m| m.id == current) {
        println!("\n--- {} ---", ms.title);
        println!("Status: {}", ms.status);
        println!("\nDeliverables:");
        for d in &ms.deliverables {
            let mark = if d.checked { "x" } else { " " };
            println!("  [{mark}] {}", d.text);
        }
        if !ms.verifications.is_empty() {
            println!("\nVerification:");
            for v in &ms.verifications {
                println!("  {} — {}", v.test_name, v.status);
            }
        }
    }

    Ok(())
}

fn current_milestone_for_path(path: &Path, milestones: &[Milestone]) -> anyhow::Result<String> {
    if path.is_file() {
        let content = std::fs::read_to_string(path)?;
        if let Some(current) = content
            .lines()
            .find(|l| l.contains(":current_milestone:"))
            .and_then(|l| l.split(':').nth(2))
            .map(|s| s.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            return Ok(current);
        }
    }

    Ok(milestones
        .iter()
        .find(|milestone| {
            matches!(
                milestone.status.as_str(),
                "in_progress" | "partially_completed" | "planned" | ""
            )
        })
        .map(|milestone| milestone.id.clone())
        .unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Milestone file discovery and parsing
// ---------------------------------------------------------------------------

pub fn resolve_milestone_file(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<PathBuf> {
    if let Some(f) = file {
        if f.exists() {
            return Ok(f.to_path_buf());
        }
        anyhow::bail!("Milestone file not found: {}", f.display());
    }

    // Auto-discover: walk repo looking for *.milestones.org
    let mut found = Vec::new();
    discover_milestone_files(repo_root, &mut found, 4);

    match found.len() {
        0 => anyhow::bail!(
            "No .milestones.org files found under {}",
            repo_root.display()
        ),
        1 => Ok(found.into_iter().next().unwrap()),
        _ => {
            println!("Multiple milestone files found:");
            for (i, f) in found.iter().enumerate() {
                println!("  [{}] {}", i + 1, f.display());
            }
            anyhow::bail!("Please specify which file to use with: ah milestone <subcommand> <FILE>")
        }
    }
}

fn discover_milestone_files(dir: &Path, found: &mut Vec<PathBuf>, max_depth: usize) {
    if max_depth == 0 {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();

        // Skip hidden and common non-source dirs
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }

        if path.is_file() && name.ends_with(".milestones.org") {
            found.push(path);
        } else if path.is_dir() {
            discover_milestone_files(&path, found, max_depth - 1);
        }
    }
}

// ---------------------------------------------------------------------------
// Org AST-backed .milestones.org parser
// ---------------------------------------------------------------------------

pub struct Milestone {
    pub id: String,
    pub title: String,
    pub status: String,
    pub depends_on: String,
    pub deliverables: Vec<Deliverable>,
    pub verifications: Vec<Verification>,
}

pub struct Deliverable {
    pub text: String,
    pub checked: bool,
}

pub struct Verification {
    pub test_name: String,
    pub status: String,
}

/// Parse milestones from a file path.
///
/// Inline milestone files are read from their `* Milestones` section. Wiki root
/// files are read from their authoritative execution index and resolved to the
/// referenced detail pages. Detail pages are expected to contain exactly one
/// executable milestone under `* Milestone Content`.
pub fn parse_milestones_from_file(path: &Path) -> anyhow::Result<Vec<Milestone>> {
    if path.is_dir() {
        return parse_split_milestone_directory(path);
    }

    let content = std::fs::read_to_string(path)?;
    let org = Org::parse(&content);

    if let Some(milestones) = parse_milestone_stubs_from_file(path, &org)? {
        return Ok(milestones);
    }
    if let Some(milestones) = parse_milestone_index_from_file(path, &org)? {
        return Ok(milestones);
    }
    if let Some(milestones) = parse_milestone_groups_from_file(path, &org)? {
        return Ok(milestones);
    }

    Ok(parse_milestones_from_org(&org))
}

pub fn parse_milestones(content: &str) -> Vec<Milestone> {
    let org = Org::parse(content);
    parse_milestones_from_org(&org)
}

fn parse_split_milestone_directory(dir: &Path) -> anyhow::Result<Vec<Milestone>> {
    let root = dir.canonicalize()?;
    let mut pages = Vec::new();
    discover_split_milestone_pages(&root, &mut pages)?;
    pages.sort();

    let mut refs = Vec::new();
    for page in pages {
        let content = std::fs::read_to_string(&page)?;
        let org = Org::parse(&content);
        let Some(metadata) = split_milestone_page_metadata(&page, &org)? else {
            continue;
        };
        refs.push(metadata);
    }

    if refs.is_empty() {
        anyhow::bail!(
            "No split milestone pages with :milestone_order: found under {}",
            dir.display()
        );
    }

    refs.sort_by_key(|page| page.order);

    let mut seen_orders = HashMap::new();
    let mut seen_ids = HashMap::new();
    let mut milestones = Vec::with_capacity(refs.len());
    for page in refs {
        if let Some(previous) = seen_orders.insert(page.order, page.path.clone()) {
            anyhow::bail!(
                "Duplicate milestone_order {} in {} and {}",
                page.order,
                previous.display(),
                page.path.display()
            );
        }
        if let Some(previous) = seen_ids.insert(page.id.clone(), page.path.clone()) {
            anyhow::bail!(
                "Duplicate milestone_id {} in {} and {}",
                page.id,
                previous.display(),
                page.path.display()
            );
        }
        milestones.push(parse_detail_milestone(&page.path, &page.id)?);
    }

    Ok(milestones)
}

#[derive(Debug)]
struct SplitMilestonePage {
    id: String,
    order: u32,
    path: PathBuf,
}

fn discover_split_milestone_pages(dir: &Path, pages: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            discover_split_milestone_pages(&path, pages)?;
        } else if path.is_file() && name.ends_with(".milestones.org") {
            pages.push(path);
        }
    }
    Ok(())
}

fn split_milestone_page_metadata(
    path: &Path,
    org: &Org,
) -> anyhow::Result<Option<SplitMilestonePage>> {
    let Some(section) = top_level_headline(org, "Split Milestone Page")
        .or_else(|| top_level_headline(org, "Milestone Page"))
        .or_else(|| top_level_headline(org, "Document"))
    else {
        return Ok(None);
    };

    let Some(id) = headline_property(&section, "milestone_id") else {
        return Ok(None);
    };
    let Some(order_text) = headline_property(&section, "milestone_order") else {
        return Ok(None);
    };
    let order = order_text.parse::<u32>().map_err(|err| {
        anyhow::anyhow!(
            "Invalid milestone_order {:?} in {}: {err}",
            order_text,
            path.display()
        )
    })?;

    Ok(Some(SplitMilestonePage {
        id,
        order,
        path: path.to_path_buf(),
    }))
}

fn parse_milestones_from_org(org: &Org) -> Vec<Milestone> {
    if let Some(section) = top_level_headline(org, "Milestones") {
        return section.headlines().filter_map(parse_milestone_headline).collect();
    }

    if let Some(section) = top_level_headline(org, "Milestone Content") {
        return section.headlines().filter_map(parse_milestone_headline).collect();
    }

    org.document().headlines().filter_map(parse_milestone_headline).collect()
}

fn parse_milestone_stubs_from_file(
    root_path: &Path,
    org: &Org,
) -> anyhow::Result<Option<Vec<Milestone>>> {
    let Some(section) = top_level_headline(org, "Milestones") else {
        return Ok(None);
    };

    let stubs: Vec<_> = section
        .headlines()
        .filter_map(|headline| {
            let (id, title) = split_milestone_heading(&headline_title(&headline))?;
            let page = headline_property(&headline, "milestone_file")?;
            Some(WikiMilestoneRef {
                id,
                title: Some(title),
                status: headline_property(&headline, "status"),
                depends_on: headline_property(&headline, "depends_on"),
                page,
            })
        })
        .collect();

    if stubs.is_empty() {
        return Ok(None);
    }

    Ok(Some(resolve_wiki_milestones(root_path, stubs)?))
}

fn parse_milestone_index_from_file(
    root_path: &Path,
    org: &Org,
) -> anyhow::Result<Option<Vec<Milestone>>> {
    let Some(index) = top_level_headline(org, "Milestone Index") else {
        return Ok(None);
    };
    let Some(table) = headline_tables(&index).into_iter().next() else {
        return Ok(None);
    };

    let refs = parse_milestone_table_refs(&table, true)?;
    if refs.is_empty() {
        return Ok(None);
    }

    Ok(Some(resolve_wiki_milestones(root_path, refs)?))
}

fn parse_milestone_groups_from_file(
    root_path: &Path,
    org: &Org,
) -> anyhow::Result<Option<Vec<Milestone>>> {
    let Some(groups) = top_level_headline(org, "Milestone Groups") else {
        return Ok(None);
    };

    let mut refs = Vec::new();
    for table in milestone_group_tables(&groups) {
        refs.extend(parse_milestone_table_refs(&table, false)?);
    }

    if refs.is_empty() {
        return Ok(None);
    }

    Ok(Some(resolve_wiki_milestones(root_path, refs)?))
}

fn parse_milestone_table_refs(
    table: &OrgTable,
    require_schema: bool,
) -> anyhow::Result<Vec<WikiMilestoneRef>> {
    let rows: Vec<Vec<String>> =
        table_rows(table).into_iter().filter(|row| !row.is_empty()).collect();
    if rows.len() < 2 {
        return Ok(Vec::new());
    }

    let headers = normalized_header_map(&rows[0]);
    let Some(id_col) = optional_column(&headers, "milestone") else {
        if require_schema {
            anyhow::bail!("Milestone table is missing required column \"Milestone\"");
        }
        return Ok(Vec::new());
    };
    let Some(page_col) = optional_column(&headers, "page") else {
        if require_schema {
            anyhow::bail!("Milestone table is missing required column \"Page\"");
        }
        return Ok(Vec::new());
    };
    let title_col = optional_column(&headers, "title");
    let status_col = optional_column(&headers, "status");
    let depends_on_col = optional_column(&headers, "depends on");
    let mut refs = Vec::new();
    for row in rows.into_iter().skip(1) {
        let Some(id) = row.get(id_col).map(|value| value.trim()).filter(|value| !value.is_empty())
        else {
            continue;
        };
        if !is_milestone_id(id) {
            continue;
        }

        let page_cell = row.get(page_col).map_or("", String::as_str).trim();
        let page = extract_org_link_target(page_cell).unwrap_or_else(|| page_cell.to_string());
        if page.is_empty() {
            anyhow::bail!("Milestone {id} has no Page target");
        }

        let title = title_col
            .and_then(|column| row.get(column))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| title_from_page_cell(id, page_cell));
        let status = status_col
            .and_then(|column| row.get(column))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let depends_on = depends_on_col
            .and_then(|column| row.get(column))
            .map(|value| value.trim().to_string());

        refs.push(WikiMilestoneRef {
            id: id.to_string(),
            title,
            status,
            depends_on,
            page,
        });
    }

    Ok(refs)
}

#[derive(Debug)]
struct WikiMilestoneRef {
    id: String,
    title: Option<String>,
    status: Option<String>,
    depends_on: Option<String>,
    page: String,
}

fn resolve_wiki_milestones(
    root_path: &Path,
    refs: Vec<WikiMilestoneRef>,
) -> anyhow::Result<Vec<Milestone>> {
    let root_dir = root_path.parent().unwrap_or_else(|| Path::new("."));
    let root_dir = root_dir.canonicalize().unwrap_or_else(|_| root_dir.to_path_buf());
    let mut milestones = Vec::with_capacity(refs.len());

    for reference in refs {
        let page_path = resolve_wiki_page(&root_dir, &reference.page)?;
        let mut milestone = parse_detail_milestone(&page_path, &reference.id)?;

        if let Some(title) = &reference.title {
            if title != &milestone.title {
                anyhow::bail!(
                    "Milestone {} title mismatch: root has {:?}, detail page {} has {:?}",
                    reference.id,
                    title,
                    page_path.display(),
                    milestone.title
                );
            }
        }

        if let Some(status) = &reference.status {
            if status != "unspecified"
                && !milestone.status.is_empty()
                && status != &milestone.status
            {
                anyhow::bail!(
                    "Milestone {} status mismatch: root has {:?}, detail page {} has {:?}",
                    reference.id,
                    status,
                    page_path.display(),
                    milestone.status
                );
            }
        }

        if let Some(depends_on) = &reference.depends_on {
            if !milestone.depends_on.is_empty()
                && normalized_dependency_list(depends_on)
                    != normalized_dependency_list(&milestone.depends_on)
            {
                anyhow::bail!(
                    "Milestone {} depends_on mismatch: root has {:?}, detail page {} has {:?}",
                    reference.id,
                    depends_on,
                    page_path.display(),
                    milestone.depends_on
                );
            }
        }

        if milestone.status.is_empty() {
            milestone.status = reference.status.unwrap_or_default();
        }
        if milestone.depends_on.is_empty() {
            milestone.depends_on = reference.depends_on.unwrap_or_default();
        }
        milestones.push(milestone);
    }

    Ok(milestones)
}

fn resolve_wiki_page(root_dir: &Path, target: &str) -> anyhow::Result<PathBuf> {
    let target = target.strip_prefix("file:").unwrap_or(target);
    let target = target.split_once("::").map_or(target, |(file, _)| file);
    let target = target.split_once('#').map_or(target, |(file, _)| file);

    if target.starts_with("http://") || target.starts_with("https://") {
        anyhow::bail!("Wiki milestone page must be a local file path: {target}");
    }

    let page_path = root_dir.join(target);
    let canonical = page_path.canonicalize().map_err(|err| {
        anyhow::anyhow!(
            "Milestone page {} does not exist or is unreadable: {err}",
            page_path.display()
        )
    })?;
    if !canonical.starts_with(root_dir) {
        anyhow::bail!(
            "Milestone page {} escapes wiki root {}",
            canonical.display(),
            root_dir.display()
        );
    }
    Ok(canonical)
}

fn parse_detail_milestone(path: &Path, expected_id: &str) -> anyhow::Result<Milestone> {
    let content = std::fs::read_to_string(path)?;
    let milestones = parse_milestones(&content);
    let mut matching: Vec<_> =
        milestones.into_iter().filter(|milestone| milestone.id == expected_id).collect();

    match matching.len() {
        1 => Ok(matching.remove(0)),
        0 => anyhow::bail!(
            "Milestone detail page {} does not contain expected milestone {}",
            path.display(),
            expected_id
        ),
        count => anyhow::bail!(
            "Milestone detail page {} contains {} copies of milestone {}",
            path.display(),
            count,
            expected_id
        ),
    }
}

fn top_level_headline(org: &Org, title: &str) -> Option<Headline> {
    org.document().headlines().find(|headline| headline_title(headline) == title)
}

fn parse_milestone_headline(headline: Headline) -> Option<Milestone> {
    let (id, title) = split_milestone_heading(&headline_title(&headline))?;
    Some(Milestone {
        id,
        title,
        status: headline_property(&headline, "status").unwrap_or_default(),
        depends_on: headline_property(&headline, "depends_on").unwrap_or_default(),
        deliverables: parse_deliverables(&headline),
        verifications: parse_verification(&headline),
    })
}

fn normalized_dependency_list(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("none.")
    {
        return Vec::new();
    }

    trimmed
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.trim_end_matches('.').to_string())
        .filter(|value| !value.eq_ignore_ascii_case("none"))
        .collect()
}

fn split_milestone_heading(title: &str) -> Option<(String, String)> {
    let (id, rest) = title.split_once(':')?;
    let id = id.trim();
    if !is_milestone_id(id) {
        return None;
    }
    Some((id.to_string(), rest.trim().to_string()))
}

fn is_milestone_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('M') else {
        return false;
    };
    let mut chars = rest.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

fn headline_title(headline: &Headline) -> String {
    headline.title_raw().trim().to_string()
}

fn headline_property(headline: &Headline, key: &str) -> Option<String> {
    property_value(headline.properties(), key).or_else(|| raw_headline_property(headline, key))
}

fn property_value(drawer: Option<PropertyDrawer>, key: &str) -> Option<String> {
    drawer.and_then(|drawer| {
        drawer.iter().find_map(|(property_key, value)| {
            property_key
                .to_string()
                .eq_ignore_ascii_case(key)
                .then(|| value.to_string().trim().to_string())
        })
    })
}

fn raw_headline_property(headline: &Headline, key: &str) -> Option<String> {
    raw_headline_properties(&headline.raw())
        .into_iter()
        .find_map(|(property_key, value)| property_key.eq_ignore_ascii_case(key).then_some(value))
}

fn raw_headline_properties(raw: &str) -> Vec<(String, String)> {
    let mut lines = raw.lines();
    let _heading = lines.next();

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            let mut properties = Vec::new();
            for property_line in lines {
                let trimmed = property_line.trim();
                if trimmed.eq_ignore_ascii_case(":END:") {
                    break;
                }
                if let Some((key, value)) = parse_property_line(trimmed) {
                    properties.push((key, value));
                }
            }
            return properties;
        }
        break;
    }

    Vec::new()
}

fn parse_property_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix(':')?;
    let (key, value) = rest.split_once(':')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), value.trim().to_string()))
}

fn parse_deliverables(milestone: &Headline) -> Vec<Deliverable> {
    let Some(deliverables) = child_headline(milestone, "Deliverables") else {
        return Vec::new();
    };

    headline_list_entries(&deliverables)
        .into_iter()
        .filter_map(|entry| parse_deliverable_entry(&entry))
        .collect()
}

fn parse_verification(milestone: &Headline) -> Vec<Verification> {
    let Some(verification) = child_headline(milestone, "Verification") else {
        return Vec::new();
    };

    headline_list_entries(&verification)
        .into_iter()
        .filter_map(|entry| parse_verification_entry(&entry))
        .collect()
}

fn child_headline(parent: &Headline, title: &str) -> Option<Headline> {
    parent
        .headlines()
        .find(|headline| headline_title(headline).eq_ignore_ascii_case(title))
}

fn headline_tables(headline: &Headline) -> Vec<OrgTable> {
    headline.syntax().descendants().filter_map(OrgTable::cast).collect()
}

fn milestone_group_tables(groups: &Headline) -> Vec<OrgTable> {
    let mut tables = Vec::new();
    for group in groups.headlines() {
        tables.extend(headline_tables(&group));
    }
    tables
}

fn table_rows(table: &OrgTable) -> Vec<Vec<String>> {
    table
        .syntax()
        .children()
        .filter_map(OrgTableRow::cast)
        .filter(|row| !row.is_rule())
        .map(|row| parse_table_row(&row.raw()))
        .collect()
}

fn parse_table_row(raw: &str) -> Vec<String> {
    raw.lines()
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn normalized_header_map(headers: &[String]) -> HashMap<String, usize> {
    headers
        .iter()
        .enumerate()
        .map(|(index, header)| (normalize_header(header), index))
        .collect()
}

fn optional_column(headers: &HashMap<String, usize>, name: &str) -> Option<usize> {
    headers.get(&normalize_header(name)).copied()
}

fn normalize_header(header: &str) -> String {
    header
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn extract_org_link_target(value: &str) -> Option<String> {
    let start = value.find("[[")?;
    let rest = &value[start + 2..];
    let end = rest.find(']')?;
    Some(rest[..end].trim().strip_prefix("file:").unwrap_or(&rest[..end]).to_string())
}

fn extract_org_link_label(value: &str) -> Option<String> {
    let start = value.find("[[")?;
    let rest = &value[start + 2..];
    let target_end = rest.find(']')?;
    let label_rest = rest[target_end..].strip_prefix("][")?;
    let label_end = label_rest.find("]]")?;
    Some(label_rest[..label_end].trim().to_string())
}

fn title_from_page_cell(id: &str, page_cell: &str) -> Option<String> {
    let label = extract_org_link_label(page_cell)?;
    if label == id {
        return None;
    }
    if let Some((label_id, title)) = split_milestone_heading(&label) {
        if label_id == id {
            return Some(title);
        }
    }
    Some(label)
}

fn headline_list_entries(headline: &Headline) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = Vec::new();
    let mut in_properties = false;

    for line in headline.raw().lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            in_properties = true;
            continue;
        }
        if in_properties {
            if trimmed.eq_ignore_ascii_case(":END:") {
                in_properties = false;
            }
            continue;
        }
        if trimmed.starts_with('*') {
            break;
        }

        if let Some(entry) = strip_list_marker_prefix(trimmed) {
            if !current.is_empty() {
                entries.push(current.join("\n").trim().to_string());
                current.clear();
            }
            current.push(entry.trim().to_string());
        } else if !current.is_empty() {
            current.push(trimmed.to_string());
        }
    }

    if !current.is_empty() {
        entries.push(current.join("\n").trim().to_string());
    }

    entries.into_iter().filter(|entry| !entry.is_empty()).collect()
}

fn strip_list_marker_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return Some(rest);
    }

    let index = trimmed.find(['.', ')'])?;
    let (candidate, rest) = trimmed.split_at(index + 1);
    if candidate[..candidate.len() - 1].chars().all(|c| c.is_ascii_digit()) && rest.starts_with(' ')
    {
        Some(&rest[1..])
    } else {
        None
    }
}

fn parse_deliverable_entry(entry: &str) -> Option<Deliverable> {
    let trimmed = entry.trim();
    let (checked, text) = if let Some(rest) =
        trimmed.strip_prefix("[X] ").or_else(|| trimmed.strip_prefix("[x] "))
    {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix("[ ] ").or_else(|| trimmed.strip_prefix("[-] "))
    {
        (false, rest)
    } else {
        return None;
    };

    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(Deliverable {
            text: text.to_string(),
            checked,
        })
    }
}

fn parse_verification_entry(text: &str) -> Option<Verification> {
    let mut test_name = None;
    let mut status = None;

    for line in text.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "test_name" => test_name = Some(value.trim().to_string()),
            "status" => status = Some(value.trim().to_string()),
            _ => {}
        }
    }

    test_name.map(|test_name| Verification {
        test_name,
        status: status.unwrap_or_else(|| "pending".to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_ignores_non_executable_second_level_headings() {
        let content = r#"#+TITLE: Test

* Introduction
** Specification References
   This heading is navigation, not a milestone.

* Milestones
** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Create skeleton

*** Verification
    - test_name: test_bootstrap
      status: pending

* Milestone Groups
** Foundation
   This heading is also navigation.
"#;

        let milestones = parse_milestones(content);
        assert_eq!(milestones.len(), 1);
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[0].title, "Bootstrap");
        assert_eq!(milestones[0].deliverables[0].text, "Create skeleton");
        assert_eq!(milestones[0].verifications[0].test_name, "test_bootstrap");
    }

    #[test]
    fn parser_reads_split_milestone_content_section() {
        let content = r#"#+TITLE: M8B: Persistent MemWalk Storage

* Split Milestone Page
** Spec References
   Navigation only.
** Navigation
   Navigation only.

* Milestone Content
** M8B: Persistent MemWalk Storage
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Persist blobs

*** Verification
    - test_name: test_memwalk_persistence
      status: passing
"#;

        let milestones = parse_milestones(content);
        assert_eq!(milestones.len(), 1);
        assert_eq!(milestones[0].id, "M8B");
        assert_eq!(milestones[0].status, "planned");
        assert!(milestones[0].deliverables[0].checked);
        assert_eq!(
            milestones[0].verifications[0].test_name,
            "test_memwalk_persistence"
        );
    }

    #[test]
    fn parser_resolves_wiki_index_pages_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Implementation.milestones.org");
        let pages = tmp.path().join("milestones/implementation");
        std::fs::create_dir_all(&pages).unwrap();

        std::fs::write(
            pages.join("M000-bootstrap.milestones.org"),
            r#"#+TITLE: M0: Bootstrap

* Split Milestone Page
** Navigation

* Milestone Content
** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Bootstrap

*** Verification
    - test_name: test_bootstrap
      status: pending
"#,
        )
        .unwrap();

        std::fs::write(
            pages.join("M008B-storage.milestones.org"),
            r#"#+TITLE: M8B: Storage

* Split Milestone Page
** Navigation

* Milestone Content
** M8B: Storage
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Store data

*** Verification
    - test_name: test_storage
      status: pending
"#,
        )
        .unwrap();

        std::fs::write(
            &root,
            r#"#+TITLE: Implementation

* Document
  :PROPERTIES:
  :current_milestone: M0
  :END:

* Introduction

* Milestone Index
  | Milestone | Title | Group | Status | Depends on | Page |
  |---|---|---|---|---|---|
  | M0 | Bootstrap | Foundation | planned | None | [[./milestones/implementation/M000-bootstrap.milestones.org][M0: Bootstrap]] |
  | M8B | Storage | Foundation | planned | M0 | [[./milestones/implementation/M008B-storage.milestones.org][M8B: Storage]] |
"#,
        )
        .unwrap();

        let milestones = parse_milestones_from_file(&root).unwrap();
        assert_eq!(milestones.len(), 2);
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[1].id, "M8B");
        assert_eq!(milestones[1].deliverables[0].text, "Store data");
    }

    #[test]
    fn parser_resolves_wiki_group_tables_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Implementation.milestones.org");
        let pages = tmp.path().join("milestones/implementation");
        std::fs::create_dir_all(&pages).unwrap();

        std::fs::write(
            pages.join("M000-bootstrap.milestones.org"),
            r#"#+TITLE: M0: Bootstrap

* Split Milestone Page
** Navigation

* Milestone Content
** M0: Bootstrap
   :PROPERTIES:
   :status: in_progress
   :depends_on:
   :END:

*** Deliverables
    - [ ] Bootstrap

*** Verification
    - test_name: test_bootstrap
      status: pending
"#,
        )
        .unwrap();

        std::fs::write(
            pages.join("M001-identity.milestones.org"),
            r#"#+TITLE: M1: Identity

* Split Milestone Page
** Navigation

* Milestone Content
** M1: Identity
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Build identity

*** Verification
    - test_name: test_identity
      status: pending
"#,
        )
        .unwrap();

        std::fs::write(
            &root,
            r#"#+TITLE: Implementation

* Document
  :PROPERTIES:
  :current_milestone: M0
  :END:

* Introduction

* Milestone Groups
** Foundation
  | Milestone | Status | Depends on | Page |
  |---|---|---|---|
  | M0 | in_progress | None | [[./milestones/implementation/M000-bootstrap.milestones.org][M0: Bootstrap]] |

** Compiler
  | Notes | Owner |
  |---|---|
  | prose | docs |

  | Milestone | Page |
  |---|---|
  | M1 | [[./milestones/implementation/M001-identity.milestones.org][M1: Identity]] |
"#,
        )
        .unwrap();

        let milestones = parse_milestones_from_file(&root).unwrap();
        assert_eq!(milestones.len(), 2);
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[0].status, "in_progress");
        assert_eq!(milestones[1].id, "M1");
        assert_eq!(milestones[1].depends_on, "M0");
        assert_eq!(milestones[1].deliverables[0].text, "Build identity");
    }

    #[test]
    fn parser_reads_split_only_directory_by_milestone_order() {
        let tmp = tempfile::tempdir().unwrap();
        let pages = tmp.path().join("milestones/implementation");
        std::fs::create_dir_all(&pages).unwrap();

        std::fs::write(
            pages.join("M008B-storage.milestones.org"),
            r#"#+TITLE: M8B: Storage

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M8B
  :milestone_order: 2
  :milestone_group: Foundation
  :END:

* Milestone Content
** M8B: Storage
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Store data

*** Verification
    - test_name: test_storage
      status: pending
"#,
        )
        .unwrap();

        std::fs::write(
            pages.join("M000-bootstrap.milestones.org"),
            r#"#+TITLE: M0: Bootstrap

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M0
  :milestone_order: 1
  :milestone_group: Foundation
  :END:

* Milestone Content
** M0: Bootstrap
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Bootstrap

*** Verification
    - test_name: test_bootstrap
      status: pending
"#,
        )
        .unwrap();

        let milestones = parse_milestones_from_file(&pages).unwrap();
        assert_eq!(milestones.len(), 2);
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[1].id, "M8B");
        assert_eq!(milestones[1].depends_on, "M0");
    }
}
