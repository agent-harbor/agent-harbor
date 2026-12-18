// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah milestone` — Milestone file management and verification commands.

use ah_config_types::milestones::{MilestonesConfig, SpecApprovalMode};
use ah_lib_loader::AhLib;
use clap::{Args, Subcommand};
use orgize::Org;
use orgize::ast::{Headline, List, ListItem, OrgTable, OrgTableRow, PropertyDrawer};
use rowan::ast::AstNode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::lint::status_gate::verification_is_passing;

#[derive(Args)]
pub struct MilestoneArgs {
    #[command(subcommand)]
    pub command: MilestoneCommands,
}

#[derive(Subcommand)]
pub enum MilestoneCommands {
    /// Create a new milestone file with standard structure.
    ///
    /// By default scaffolds a milestone-wiki layout: an index
    /// `<NAME>.milestones.org` that references individual milestone detail
    /// pages under `<NAME>/milestones/`. This is the recommended model for
    /// new initiatives. Pass `--no-wiki` to create the legacy single-file
    /// layout instead.
    Create {
        /// Initiative name (used as filename: <NAME>.milestones.org)
        name: String,

        /// Directory to create the file in
        #[arg(long, default_value = "milestones")]
        dir: PathBuf,

        /// Number of initial milestone stubs
        #[arg(long, default_value = "3")]
        milestones: usize,

        /// Scaffold a milestone-wiki layout (index + per-milestone detail pages).
        /// This is the recommended model; use --no-wiki for the legacy single-file layout.
        #[arg(long, default_value = "true", action = clap::ArgAction::Set)]
        wiki: bool,
    },

    /// Verify milestone file integrity and completion gates
    ///
    /// Runs automated checks:
    /// 1. Milestone file lints properly (structural validation)
    /// 2. Completed milestones have every deliverable row addressed (ticked
    ///    `[x]`), with every `addressed:` line well formed. Rows addressed
    ///    without being implemented (`finding`, `not-applicable`) are listed
    ///    per milestone as "addressed, not implemented: N", each with its
    ///    status, decider, date and reason, whether the gate passes or fails.
    ///    See Milestones-Files.md "Deliverable Rows"
    /// 3. Verification criteria for completed milestones are met
    /// 4. Per-entry specification approval satisfies the configured policy
    Check {
        /// Milestone file to check (auto-discovers if omitted)
        file: Option<PathBuf>,

        /// Also run referenced tests for completed milestones
        #[arg(long)]
        run_tests: bool,
    },

    /// Close a milestone through the enforced integrity + completion gate.
    ///
    /// Check-then-close: runs `ah lint` plus the same gates as `ah milestone
    /// check` (structural integrity, all deliverables `[x]`, verification
    /// criteria and per-entry specification approval satisfied) and ONLY if
    /// every gate passes flips the milestone's `:status:` to `completed`. On
    /// any failure it exits non-zero, prints the failing gate, and leaves
    /// `:status:` unchanged.
    ///
    /// A ticked row that carries an `addressed:` line (a `finding` or
    /// `not-applicable` row, decided by a named human) satisfies the
    /// deliverable gate. The gate prints every such row of the target, and
    /// the closing message gives their count. Nothing more is required for
    /// them.
    Complete {
        /// Milestone ID to close (e.g. `M2`).
        id: String,

        /// Milestone file (auto-discovers if omitted).
        file: Option<PathBuf>,

        /// Also run referenced tests for the milestone before closing.
        #[arg(long)]
        run_tests: bool,
    },

    /// Announce a milestone the file records as completed, on the agent
    /// notification channel (`workflow.milestone_landed`).
    ///
    /// `complete` (and `ah review milestone`) announce the milestone they
    /// close by themselves. This is for a workflow that records a milestone's
    /// completion without that gate — the native loop driver's planning
    /// strategy accepts a milestone on its supervisor's decision — so its
    /// boundary reaches the agent that launched it all the same. It refuses a
    /// milestone the file does not record as completed: nothing landed.
    Announce {
        /// Milestone ID to announce (e.g. `M2`).
        id: String,

        /// Milestone file (auto-discovers if omitted).
        file: Option<PathBuf>,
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

/// Run an `ah milestone` subcommand.
///
/// `ah_lib` is the invocation's ah-lib chain (`--ah-lib`, `--ah-lib-overlay`,
/// the configured ah-lib). The structural-lint gate of `check` and `complete`
/// lints through it and the configured Manager Journal directories, so it
/// judges a file exactly as `ah lint` in the same invocation would
/// (`ah-lib/specs/Milestones-Files.md` § "Closing a Milestone").
pub async fn run(
    args: &MilestoneArgs,
    repo_root: &Path,
    config: &crate::config::Config,
    ah_lib: &AhLib,
) -> anyhow::Result<()> {
    let policy = config.milestones().cloned().unwrap_or_default();
    let lint_context = || {
        crate::lint::LintContext::new(
            repo_root,
            ah_lib.clone(),
            &crate::lint::configured_journal_dirs(config),
        )
    };
    match &args.command {
        MilestoneCommands::Create {
            name,
            dir,
            milestones,
            wiki,
        } => {
            if *wiki {
                create_milestone_wiki(name, dir, *milestones)
            } else {
                create_milestone_file(name, dir, *milestones)
            }
        }
        MilestoneCommands::Check { file, run_tests } => {
            check_milestone(
                file.as_deref(),
                repo_root,
                *run_tests,
                &policy,
                &lint_context(),
            )
            .await
        }
        MilestoneCommands::Complete {
            id,
            file,
            run_tests,
        } => {
            complete_milestone(
                id,
                file.as_deref(),
                repo_root,
                *run_tests,
                &policy,
                &lint_context(),
            )
            .await
        }
        MilestoneCommands::Announce { id, file } => {
            announce_milestone(id, file.as_deref(), repo_root).await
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
// Create (wiki layout)
// ---------------------------------------------------------------------------

/// Scaffold a milestone-wiki layout: an index `.milestones.org` file that
/// references individual milestone detail pages under `<NAME>/milestones/`.
///
/// This is the recommended model going forward. Single-file layout remains
/// fully supported via `--no-wiki`.
fn create_milestone_wiki(name: &str, dir: &Path, milestone_count: usize) -> anyhow::Result<()> {
    let index_filename = format!("{name}.milestones.org");
    let index_path = dir.join(&index_filename);

    if index_path.exists() {
        anyhow::bail!("File already exists: {}", index_path.display());
    }

    let detail_dir = dir.join(name).join("milestones");
    std::fs::create_dir_all(&detail_dir)?;

    let today = chrono::Utc::now().format("%Y-%m-%d");

    // Build the index stub rows and detail pages
    let mut index_rows = String::new();
    let mut milestone_stubs = String::new();

    for i in 0..milestone_count {
        let id = format!("M{i}");
        let order = format!("{i:03}");
        let slug = format!("m{i}-milestone-{i}");
        let detail_file = format!("{order}-{slug}.milestones.org");
        let rel_detail = format!("{name}/milestones/{detail_file}");

        // Index row
        index_rows.push_str(&format!(
            "  | {id} | TODO: Title | planned | None | [[file:./{rel_detail}][{id}]] |\n"
        ));

        // Per-milestone detail page
        let detail_content = format!(
            "\
#+TITLE: {id}: TODO: Milestone title

* Document
  :PROPERTIES:
  :milestone_id: {id}
  :milestone_order: {i}
  :last_updated: {today}
  :END:

* Milestone Content
** {id}: TODO: Milestone title
   :PROPERTIES:
   :status: planned
   :depends_on:
   :complexity: medium
   :END:

*** Deliverables
    - [ ] TODO: First deliverable

*** Verification
    - test_name: todo_test_{i}
      description: TODO
      status: pending
"
        );

        let detail_path = detail_dir.join(&detail_file);
        std::fs::write(&detail_path, detail_content)?;
        println!("Created: {}", detail_path.display());

        milestone_stubs.push_str(&format!(
            "\
** {id}: TODO: Milestone title
   :PROPERTIES:
   :status: planned
   :milestone_file: ./{rel_detail}
   :END:

"
        ));
    }

    // Write the index file
    let index_content = format!(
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

{milestone_stubs}"
    );

    std::fs::write(&index_path, index_content)?;
    println!("Created: {}", index_path.display());
    println!(
        "Wiki layout: edit each detail page under {}/{}/milestones/",
        dir.display(),
        name
    );
    println!("The index file references each detail page via :milestone_file: properties.");

    Ok(())
}

// ---------------------------------------------------------------------------
// Check
// ---------------------------------------------------------------------------

async fn check_milestone(
    file: Option<&Path>,
    repo_root: &Path,
    run_tests: bool,
    policy: &MilestonesConfig,
    lint_context: &crate::lint::LintContext,
) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    println!("Checking: {}\n", path.display());

    // Gate 1: Lint (structural validation)
    print!("  [1/4] Structural lint... ");
    let lint_args = crate::lint::LintArgs {
        files: vec![path.clone()],
        fix: false,
        check_tests: false,
        check_paths: false,
        status_gate: false,
        format: crate::lint::LintOutputFormat::Text,
        // Gate 4 judges Spec Changes records; the lint warning would repeat it.
        suppressed_rules: vec![crate::lint::SPEC_CHANGES_RECORD_RULE.to_string()],
    };
    match crate::lint::run_with_context(&lint_args, repo_root, lint_context).await {
        Ok(()) => println!("PASS"),
        Err(e) => {
            println!("FAIL");
            return Err(e);
        }
    }

    // Gate 2: completed milestones have every deliverable row addressed.
    print!("  [2/4] Deliverable completeness... ");
    let milestones = parse_milestones_from_file(&path)?;
    let judged: Vec<DeliverableGate> = milestones
        .iter()
        .filter(|ms| ms.status == "completed" || ms.status == "done")
        .map(DeliverableGate::judge)
        .collect();
    let completeness_ok = judged.iter().all(DeliverableGate::passes);
    report_deliverable_gate(&judged);

    // Gate 3: Verification criteria
    print!("  [3/4] Verification criteria... ");
    let mut verification_ok = true;
    for ms in &milestones {
        if ms.status == "completed" || ms.status == "done" {
            for v in &ms.verifications {
                if !verification_is_passing(&v.status) {
                    verification_ok = false;
                    println!("FAIL");
                    println!(
                        "    {} verification '{}' status is '{}' (expected: passing/passed)",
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

    // Gate 4: per-entry specification approval. Pending entries remain legal
    // in plans, so only completion claims (completed milestones) are checked.
    print!("  [4/4] Per-entry specification approval... ");
    let mut failures = Vec::new();
    let mut advisories = Vec::new();
    for ms in milestones.iter().filter(|ms| ms.status == "completed" || ms.status == "done") {
        match spec_approval_gate(ms, policy.spec_approval) {
            Ok(pending) => advisories.extend(pending),
            Err(error) => failures.push(error),
        }
    }
    let approval_ok = failures.is_empty();
    println!("{}", if approval_ok { "PASS" } else { "FAIL" });
    for error in &failures {
        println!("    {error}");
    }
    for diagnostic in &advisories {
        println!("    Advisory: {diagnostic}");
    }

    if completeness_ok && verification_ok && approval_ok {
        println!("\nAll gates passed.");
        Ok(())
    } else {
        anyhow::bail!("Milestone verification failed")
    }
}

/// Gate 2 (deliverable completeness) for one judged milestone, shared by
/// `check` and `complete` (Milestones-Files.md § "Closing a Milestone").
struct DeliverableGate<'a> {
    milestone: &'a Milestone,
    /// `[ ]` and `[-]` rows.
    unticked: Vec<&'a Deliverable>,
    /// One message per row whose `addressed:` line breaks the grammar.
    malformed: Vec<String>,
    /// Ticked rows addressed without being implemented, in document order.
    addressed: Vec<(&'a Deliverable, &'a Addressed)>,
}

impl<'a> DeliverableGate<'a> {
    fn judge(milestone: &'a Milestone) -> Self {
        let mut gate = Self {
            milestone,
            unticked: Vec::new(),
            malformed: Vec::new(),
            addressed: Vec::new(),
        };
        for row in &milestone.deliverables {
            if !row.checked {
                gate.unticked.push(row);
            }
            if let Err(problem) = &row.addressed {
                gate.malformed.push(addressed_problem_message(
                    &milestone.id,
                    row.first_line(),
                    problem,
                ));
            }
            if let Some(addressed) = row.alternative_status() {
                gate.addressed.push((row, addressed));
            }
        }
        gate
    }

    /// Every row is ticked and every `addressed:` line is well formed.
    fn passes(&self) -> bool {
        self.unticked.is_empty() && self.malformed.is_empty()
    }
}

/// Print gate 2's verdict line, then the rows that failed it (unticked rows,
/// then malformed `addressed:` lines), then, for each judged milestone that
/// has any, its rows addressed without being implemented. That list prints
/// whether the gate passes or fails, so such a row is never silent.
fn report_deliverable_gate(judged: &[DeliverableGate]) {
    let passes = judged.iter().all(DeliverableGate::passes);
    println!("{}", if passes { "PASS" } else { "FAIL" });
    for gate in judged {
        for row in &gate.unticked {
            println!(
                "    {} has unchecked deliverable: {}",
                gate.milestone.id, row.text
            );
        }
    }
    for message in judged.iter().flat_map(|gate| &gate.malformed) {
        println!("    {message}");
    }
    for gate in judged.iter().filter(|gate| !gate.addressed.is_empty()) {
        println!(
            "    {} addressed, not implemented: {}",
            gate.milestone.id,
            gate.addressed.len()
        );
        for (row, addressed) in &gate.addressed {
            println!(
                "      {} (decided {} by {}): {}",
                addressed.status.keyword(),
                addressed.date,
                addressed.decider,
                row.first_line()
            );
            println!("        reason: {}", addressed.reason);
        }
    }
}

// ---------------------------------------------------------------------------
// Complete (integrity + completion gate → flip :status: to completed)
// ---------------------------------------------------------------------------

/// Close a single milestone through the check-then-close gate.
///
/// Runs `ah lint` (structural integrity) plus completeness, verification and
/// per-entry specification approval gates for the *target* milestone, and only
/// on full success flips its `:status:` to `completed` via the surgical writer.
/// On any failure it returns an error and leaves the file unchanged.
///
/// This is the mechanism `ah review` invokes on pass so the outer agentic loop
/// never has to hand-edit `:status:`.
pub async fn complete_milestone(
    id: &str,
    file: Option<&Path>,
    repo_root: &Path,
    run_tests: bool,
    policy: &MilestonesConfig,
    lint_context: &crate::lint::LintContext,
) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    println!("Completing milestone {id} in: {}\n", path.display());

    // Gate 1: structural lint of the whole file.
    print!("  [1/4] Structural lint... ");
    let lint_args = crate::lint::LintArgs {
        files: vec![path.clone()],
        fix: false,
        check_tests: false,
        check_paths: false,
        status_gate: false,
        format: crate::lint::LintOutputFormat::Text,
        // Gate 4 judges Spec Changes records; the lint warning would repeat it.
        suppressed_rules: vec![crate::lint::SPEC_CHANGES_RECORD_RULE.to_string()],
    };
    match crate::lint::run_with_context(&lint_args, repo_root, lint_context).await {
        Ok(()) => println!("PASS"),
        Err(e) => {
            println!("FAIL");
            return Err(e.context(format!("milestone {id} not closed: structural lint failed")));
        }
    }

    let milestones = parse_milestones_from_file(&path)?;
    let target = milestones
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| anyhow::anyhow!("Milestone {id} not found in {}", path.display()))?;

    // Gate 2: every deliverable row of the target is addressed.
    print!("  [2/4] Deliverable completeness... ");
    let deliverables = DeliverableGate::judge(target);
    report_deliverable_gate(std::slice::from_ref(&deliverables));
    if !deliverables.passes() {
        let mut reasons = Vec::new();
        if !deliverables.unticked.is_empty() {
            reasons.push(format!(
                "{} deliverable(s) still unchecked",
                deliverables.unticked.len()
            ));
        }
        if !deliverables.malformed.is_empty() {
            reasons.push(format!(
                "{} malformed addressed: line(s)",
                deliverables.malformed.len()
            ));
        }
        anyhow::bail!("milestone {id} not closed: {}", reasons.join(", "));
    }
    let addressed_count = deliverables.addressed.len();

    // Gate 3: the target milestone's verification criteria are satisfied.
    print!("  [3/4] Verification criteria... ");
    let unmet: Vec<&Verification> = target
        .verifications
        .iter()
        .filter(|v| !verification_is_passing(&v.status))
        .collect();
    if !unmet.is_empty() {
        println!("FAIL");
        for v in &unmet {
            println!(
                "    {id} verification '{}' status is '{}' (expected: passing/passed)",
                v.test_name, v.status
            );
        }
        anyhow::bail!(
            "milestone {id} not closed: {} verification criterion/criteria not satisfied",
            unmet.len()
        );
    }
    println!("PASS");

    if run_tests {
        println!("\n  (--run-tests) referenced tests would run here before closing.");
    }

    report_spec_approval_gate(target, policy.spec_approval)?;

    if target.status == "completed" || target.status == "done" {
        println!("Milestone {id} is already completed; all gates passed.");
        return Ok(());
    }

    // All gates passed — flip :status: to completed via the surgical writer.
    set_milestone_status_on_disk(&path, id, "completed")?;
    let addressed_note = match addressed_count {
        0 => String::new(),
        1 => " (1 deliverable addressed, not implemented)".to_string(),
        n => format!(" ({n} deliverables addressed, not implemented)"),
    };
    println!("\nAll gates passed. Milestone {id} status set to `completed`{addressed_note}.");

    // The milestone boundary is news for whoever launched the workflow.
    publish_milestone_landed(&path, id).await;
    Ok(())
}

/// Publish `workflow.milestone_landed` for milestone `id` of `plan`, which
/// the gate just closed (`specs/Agent-Notification-Channel.md` § "2. Progress
/// from sessions this agent spawned").
///
/// ## Why here
///
/// This gate is the one milestone boundary every `ah implement` loop mode
/// closes through: the fixed loops run `ah review milestone`, the agentic
/// supervisor is instructed to, and an authored program calls
/// `ah milestone complete` — both of which are this function. Publishing at
/// the flip, and only after it, means the event exists exactly when the plan
/// says the milestone is completed, never for a gate that refused.
///
/// ## Whose queue
///
/// Resolved the way every producer resolves it
/// ([`crate::session_progress::resolve_recipient_session`]): the supervising
/// session a launcher displaced, else the enclosing `AH_SESSION_ID` — the
/// agent that launched `ah implement`, whose environment the loop and its
/// gate inherit — else the workflow run's own registered session when it is a
/// detached run. Nothing names one when a person closes a milestone from a
/// plain shell, and then nothing is published.
///
/// Best-effort: the milestone is closed whether or not a line was appended.
/// Returns the session the event was published to, if it was.
async fn publish_milestone_landed(plan: &Path, id: &str) -> Option<String> {
    let run_session = crate::detach::detached_child_session_id();
    let channel = crate::session_progress::ProgressChannel::attach(run_session.as_deref()).await?;
    let plan = std::path::absolute(plan).unwrap_or_else(|_| plan.to_path_buf());
    if let Some(event) = channel
        .publish_milestone_landed(&ah_notification_routing::LandedMilestone {
            milestone_id: id,
            plan: &plan,
            run_session: run_session.as_deref(),
        })
        .await
    {
        tracing::info!(
            component = "ah-cli",
            operation = "milestone_complete",
            milestone = id,
            recipient_session = channel.recipient_session(),
            event_id = event.id,
            "announced the landed milestone on the notification channel"
        );
        return Some(channel.recipient_session().to_string());
    }
    None
}

/// `ah milestone announce <ID> [FILE]`: publish `workflow.milestone_landed`
/// for a milestone the file records as completed.
///
/// The substrate check is the file: an announcement of a milestone that is
/// not recorded as completed is refused, naming its recorded status, so a
/// caller cannot announce a boundary that did not happen. A milestone that is
/// completed but has no session to tell is not an error — it is the ordinary
/// case of a workflow run from a plain shell — and says so.
pub async fn announce_milestone(
    id: &str,
    file: Option<&Path>,
    repo_root: &Path,
) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    let milestones = parse_milestones_from_file(&path)?;
    let target = milestones
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| anyhow::anyhow!("Milestone {id} not found in {}", path.display()))?;
    if target.status != "completed" && target.status != "done" {
        anyhow::bail!(
            "milestone {id} is recorded as `{}` in {}, not completed: there is no landed \
             milestone to announce",
            target.status,
            path.display()
        );
    }
    match publish_milestone_landed(&path, id).await {
        Some(recipient) => println!("Announced milestone {id} to session {recipient}."),
        None => println!(
            "Milestone {id} is completed; no session to notify (neither \
             AH_NOTIFY_SESSION_ID (alias AH_SUPERVISOR_SESSION_ID) nor AH_SESSION_ID names one, or its database is \
             unavailable)."
        ),
    }
    Ok(())
}

/// Surgically set a milestone's `:status:` in the milestone file on disk.
///
/// For single-file plans this rewrites the `:status:` line under the milestone
/// heading. For milestone-wiki / split layouts the milestone lives on a detail
/// page, so we locate the page that contains the milestone heading and rewrite
/// it there.
pub fn set_milestone_status_on_disk(
    path: &Path,
    milestone_id: &str,
    new_status: &str,
) -> anyhow::Result<()> {
    // Resolve the authoritative detail page (or inline file) and rewrite the
    // milestone heading there rather than scanning arbitrary files.
    let detail_page = resolve_milestone_detail_page(path, milestone_id)?;
    let content = std::fs::read_to_string(&detail_page)?;
    if !content.lines().any(|line| heading_matches_milestone(line, milestone_id)) {
        anyhow::bail!(
            "resolved detail page {} does not contain milestone {}",
            detail_page.display(),
            milestone_id
        );
    }
    let updated = set_status_in_content(&content, milestone_id, new_status);
    std::fs::write(&detail_page, updated)?;

    Ok(())
}

/// Surgically set a milestone's `:<key>:` property to `value` in the
/// milestone file on disk, on the page that holds the milestone, as
/// [`set_milestone_status_on_disk`] sets `:status:`. A property the
/// milestone does not have yet is added at the end of its drawer.
pub fn set_milestone_property_on_disk(
    path: &Path,
    milestone_id: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    let detail_page = resolve_milestone_detail_page(path, milestone_id)?;
    let content = std::fs::read_to_string(&detail_page)?;
    let Some(updated) = set_property_in_content(&content, milestone_id, key, value) else {
        anyhow::bail!(
            "milestone {milestone_id} in {} has no property drawer to record :{key}: in",
            detail_page.display()
        );
    };
    std::fs::write(&detail_page, updated)?;
    Ok(())
}

/// `content` with milestone `milestone_id`'s `:<key>:` set to `value`: the
/// first such line of its block rewritten, else a line added before its
/// drawer's `:END:`, indented as the drawer is. `None` when the milestone
/// has no drawer.
fn set_property_in_content(
    content: &str,
    milestone_id: &str,
    key: &str,
    value: &str,
) -> Option<String> {
    let prefix = format!(":{key}:");
    let mut out = String::with_capacity(content.len() + prefix.len() + value.len() + 8);
    let mut lines = content.lines().peekable();
    let mut done = false;
    while let Some(line) = lines.next() {
        out.push_str(line);
        out.push('\n');
        if done || !heading_matches_milestone(line, milestone_id) {
            continue;
        }
        // The milestone's block: its lines up to the next heading.
        let mut block = Vec::new();
        while let Some(&peek) = lines.peek() {
            if peek.trim_start().starts_with('*') {
                break;
            }
            block.push(peek);
            lines.next();
        }
        let replace_at = block.iter().position(|line| line.trim_start().starts_with(&prefix));
        let end_at = block.iter().position(|line| line.trim() == ":END:");
        for (index, line) in block.iter().enumerate() {
            let leading: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            if Some(index) == replace_at {
                out.push_str(&format!("{leading}{prefix} {value}\n"));
                continue;
            }
            if replace_at.is_none() && Some(index) == end_at {
                out.push_str(&format!("{leading}{prefix} {value}\n"));
            }
            out.push_str(line);
            out.push('\n');
        }
        done = replace_at.is_some() || end_at.is_some();
        if !done {
            return None;
        }
    }
    done.then_some(out)
}

fn resolve_milestone_detail_page(path: &Path, milestone_id: &str) -> anyhow::Result<PathBuf> {
    if path.is_dir() {
        return resolve_split_directory_detail_page(path, milestone_id);
    }

    let content = std::fs::read_to_string(path)?;
    let org = Org::parse(&content);

    if let Some(section) = top_level_headline(&org, "Milestones") {
        let refs: Vec<_> = section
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
        if !refs.is_empty() {
            return resolve_detail_page_from_refs(path, refs, milestone_id);
        }
    }

    if let Some(index) = top_level_headline(&org, "Milestone Index") {
        if let Some(table) = headline_tables(&index).into_iter().next() {
            let refs = parse_milestone_table_refs(&table, true)?;
            if !refs.is_empty() {
                return resolve_detail_page_from_refs(path, refs, milestone_id);
            }
        }
    }

    if let Some(groups) = top_level_headline(&org, "Milestone Groups") {
        let mut refs = Vec::new();
        for table in milestone_group_tables(&groups) {
            refs.extend(parse_milestone_table_refs(&table, false)?);
        }
        if !refs.is_empty() {
            return resolve_detail_page_from_refs(path, refs, milestone_id);
        }
    }

    if content.lines().any(|line| heading_matches_milestone(line, milestone_id)) {
        return Ok(path.to_path_buf());
    }

    anyhow::bail!(
        "could not locate milestone {milestone_id} heading to update status under {}",
        path.display()
    )
}

fn resolve_detail_page_from_refs(
    root_path: &Path,
    refs: Vec<WikiMilestoneRef>,
    milestone_id: &str,
) -> anyhow::Result<PathBuf> {
    let root_dir = root_path.parent().unwrap_or_else(|| Path::new("."));
    let root_dir = root_dir.canonicalize().unwrap_or_else(|_| root_dir.to_path_buf());
    let reference =
        refs.into_iter().find(|reference| reference.id == milestone_id).ok_or_else(|| {
            anyhow::anyhow!(
                "Milestone {milestone_id} not found in {}",
                root_path.display()
            )
        })?;
    resolve_wiki_page(&root_dir, &reference.page)
}

fn resolve_split_directory_detail_page(path: &Path, milestone_id: &str) -> anyhow::Result<PathBuf> {
    let root = path.canonicalize()?;
    let mut pages = Vec::new();
    discover_split_milestone_pages(&root, &mut pages)?;
    for page in pages {
        let content = std::fs::read_to_string(&page)?;
        let org = Org::parse(&content);
        let Some(metadata) = split_milestone_page_metadata(&page, &org)? else {
            continue;
        };
        if metadata.id == milestone_id {
            return Ok(metadata.path);
        }
    }

    anyhow::bail!(
        "could not locate milestone {milestone_id} heading to update status under {}",
        path.display()
    )
}

/// Does this line open a `** <ID>:` milestone heading for `milestone_id`?
fn heading_matches_milestone(line: &str, milestone_id: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('*') {
        return false;
    }
    let after_stars = trimmed.trim_start_matches('*').trim_start();
    match after_stars.split_once(':') {
        Some((id, _)) => id.trim() == milestone_id,
        None => false,
    }
}

/// Replace the `:status:` value for a specific milestone in org content,
/// preserving all other content and indentation.
fn set_status_in_content(content: &str, milestone_id: &str, new_status: &str) -> String {
    let mut out = String::with_capacity(content.len() + 16);
    let mut lines = content.lines().peekable();

    while let Some(line) = lines.next() {
        out.push_str(line);
        out.push('\n');

        if !heading_matches_milestone(line, milestone_id) {
            continue;
        }

        // Within this milestone's block, rewrite the first :status: line up to
        // the next heading.
        let mut replaced = false;
        while let Some(&peek) = lines.peek() {
            let trimmed = peek.trim_start();
            if trimmed.starts_with('*') {
                break; // next heading — stop
            }
            if !replaced && trimmed.starts_with(":status:") {
                let leading: String = peek.chars().take_while(|c| c.is_whitespace()).collect();
                out.push_str(&format!("{leading}:status: {new_status}\n"));
                replaced = true;
            } else {
                out.push_str(peek);
                out.push('\n');
            }
            lines.next();
        }
    }

    out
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
        // A ticked row is addressed; say how many of those were addressed
        // without being implemented, so the ratio never overstates the work.
        let addressed = ms.deliverables.iter().filter(|d| d.alternative_status().is_some()).count();
        let progress = match (total, addressed) {
            (0, _) => "-".to_string(),
            (_, 0) => format!("{done}/{total}"),
            _ => format!("{done}/{total} ({addressed} addressed)"),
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
            println!("  {}", d.checkbox_line());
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
    /// Optional `:complexity: small|medium|large` property (empty when absent).
    pub complexity: String,
    /// Optional `:requires:` property — the capabilities this milestone's work
    /// NEEDS, in the vocabulary the executor fleet already advertises
    /// (`os.windows`, `gpu.metal`, …). Empty when absent.
    ///
    /// M19. See [`milestone_required_features`] for the parse, and
    /// `specs/ah-lib/specs/Milestones-Files.md` for why a property set
    /// that deliberately forbids effort/time estimates admits this one.
    pub requires: Vec<String>,
    pub deliverables: Vec<Deliverable>,
    pub verifications: Vec<Verification>,
    /// Raw per-entry review records from this milestone's Spec Changes subtree.
    pub spec_changes: Vec<SpecChange>,
}

/// One Spec Changes list entry. Values stay raw to end-of-line, including Org
/// markup and outer quotes; only approval classification interprets quotes.
#[derive(Debug, Default)]
pub struct SpecChange {
    pub fields: HashMap<String, String>,
    pub duplicate_fields: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum SpecApproval {
    Pending,
    Approved,
    Editorial,
}

/// Interpret exactly the grammar in Milestones-Files.md § "Review Record".
/// Merely starting with `approved` is not evidence of an approval.
fn classify_spec_approval(raw: &str) -> anyhow::Result<SpecApproval> {
    let value = if raw.len() >= 2
        && ((raw.starts_with('\'') && raw.ends_with('\''))
            || (raw.starts_with('"') && raw.ends_with('"')))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    match value {
        "pending" => return Ok(SpecApproval::Pending),
        "editorial" => return Ok(SpecApproval::Editorial),
        _ => {}
    }
    if is_valid_approved_record(value) {
        Ok(SpecApproval::Approved)
    } else {
        anyhow::bail!("malformed spec approval {raw:?}")
    }
}

/// Whether `value` is `approved <date> by <who>`, optionally followed by a
/// parenthesised note: `approved `, a strict date, ` by `, then `<who>` alone
/// or `<who>` followed by ` (` and ending in `)` (Milestones-Files.md
/// § "Approval."). `<who>` is the text before the first ` (`; it must be
/// non-blank and hold no bracket. The note is free text and never interpreted,
/// and no approver name is required.
fn is_valid_approved_record(value: &str) -> bool {
    let Some((date, record)) =
        value.strip_prefix("approved ").and_then(|rest| rest.split_once(" by "))
    else {
        return false;
    };
    if !is_strict_calendar_date(date) {
        return false;
    }
    let who = match record.split_once(" (") {
        Some((who, note)) if note.ends_with(')') => who,
        Some(_) => return false,
        None => record,
    };
    !who.trim().is_empty() && !who.contains(['(', ')'])
}

/// Exactly ten ASCII bytes in `YYYY-MM-DD` form naming a real calendar day.
/// The byte check comes first because chrono's `%Y` also accepts signed and
/// extended years (`+2026`, `20261`), which the record grammar forbids.
fn is_strict_calendar_date(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
        && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// Central completion policy, shared by check, complete and review. The caller
/// selects the target: planning-time pending entries are not structural errors.
/// Returns pending-entry diagnostics in advisory mode; malformed records always
/// fail so a misspelling cannot silently approve a change.
fn spec_approval_gate(
    milestone: &Milestone,
    mode: SpecApprovalMode,
) -> anyhow::Result<Vec<String>> {
    let mut pending = Vec::new();
    for (index, change) in milestone.spec_changes.iter().enumerate() {
        let context = format!(
            "milestone {} Spec Changes entry {}",
            milestone.id,
            index + 1
        );
        if !change.duplicate_fields.is_empty() {
            anyhow::bail!("{context}: duplicate fields {:?}", change.duplicate_fields);
        }
        for field in ["spec", "summary", "commits", "approval"] {
            if change.fields.get(field).is_none_or(|value| value.trim().is_empty()) {
                anyhow::bail!("{context}: missing {field}");
            }
        }
        let spec = &change.fields["spec"];
        match classify_spec_approval(&change.fields["approval"])
            .map_err(|error| anyhow::anyhow!("{context} ({spec}): {error}"))?
        {
            SpecApproval::Pending => pending.push(format!("{context} ({spec}): approval pending")),
            SpecApproval::Approved | SpecApproval::Editorial => {}
        }
    }
    if mode == SpecApprovalMode::Required && !pending.is_empty() {
        anyhow::bail!(
            "per-entry specification approval required: {}",
            pending.join("; ")
        );
    }
    Ok(pending)
}

fn report_spec_approval_gate(milestone: &Milestone, mode: SpecApprovalMode) -> anyhow::Result<()> {
    print!("  [4/4] Per-entry specification approval... ");
    match spec_approval_gate(milestone, mode) {
        Ok(pending) => {
            println!("PASS");
            for diagnostic in pending {
                println!("    Advisory: {diagnostic}");
            }
            Ok(())
        }
        Err(error) => {
            println!("FAIL");
            Err(error)
        }
    }
}

/// One deliverable row: a checkbox item under `*** Deliverables`
/// (Milestones-Files.md § "Deliverable Rows").
pub struct Deliverable {
    /// The row's text after the checkbox, as the plan wrote it, without its
    /// `addressed:` line.
    pub text: String,
    /// Whether the checkbox is ticked (`[x]` or `[X]`), i.e. the row is
    /// addressed. `[ ]` and `[-]` are not.
    pub checked: bool,
    /// The row's `addressed:` line: `Ok(None)` when it has none (a ticked row
    /// is then implemented), `Ok(Some(_))` when it is well formed, and
    /// `Err(problem)` when it breaks the grammar. The problem text is the
    /// suffix of the message gate 2 and the `deliverables.addressed` schema
    /// rule print (see [`addressed_problem_message`]).
    pub addressed: Result<Option<Addressed>, String>,
}

impl Deliverable {
    /// The first line of the row's text, which names the row in diagnostics.
    pub fn first_line(&self) -> &str {
        self.text.lines().next().unwrap_or_default()
    }

    /// The row as `[x] <text>`, `[ ] <text>`, or, for a row addressed
    /// without being implemented, `[x] (<status>) <text>`, so a reader (or an
    /// implementing agent) never takes it for implemented work.
    pub fn checkbox_line(&self) -> String {
        match (self.checked, self.alternative_status()) {
            (true, Some(addressed)) => {
                format!("[x] ({}) {}", addressed.status.keyword(), self.text)
            }
            (true, None) => format!("[x] {}", self.text),
            (false, _) => format!("[ ] {}", self.text),
        }
    }

    /// The row's alternative status, when it is ticked and was addressed
    /// without being implemented.
    pub fn alternative_status(&self) -> Option<&Addressed> {
        match &self.addressed {
            Ok(Some(addressed)) if self.checked => Some(addressed),
            _ => None,
        }
    }
}

/// The closed set of alternative statuses of a ticked deliverable row. There
/// is no `implemented` keyword: a ticked row without an `addressed:` line is
/// implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressedStatus {
    /// The row's work was attempted and its outcome is a recorded result,
    /// not the implementation the row asked for.
    Finding,
    /// The row is conditional and its condition did not arise.
    NotApplicable,
}

impl AddressedStatus {
    /// The keyword that spells the status on the `addressed:` line.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Finding => "finding",
            Self::NotApplicable => "not-applicable",
        }
    }

    fn from_keyword(keyword: &str) -> Option<Self> {
        match keyword {
            "finding" => Some(Self::Finding),
            "not-applicable" => Some(Self::NotApplicable),
            _ => None,
        }
    }
}

/// A well-formed `addressed: <status> (decided <date> by <decider>) <reason>`
/// line of a ticked deliverable row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addressed {
    pub status: AddressedStatus,
    /// The day the decider decided, strict `YYYY-MM-DD`.
    pub date: String,
    /// The named human who decided.
    pub decider: String,
    /// Why the row is addressed without being implemented.
    pub reason: String,
}

/// The diagnostic gate 2 prints, and the `deliverables.addressed` schema rule
/// reports, for a malformed `addressed:` line. Both must produce exactly this
/// text; a differential test holds them together.
pub(crate) fn addressed_problem_message(milestone_id: &str, row: &str, problem: &str) -> String {
    format!("milestone {milestone_id} deliverable '{row}': {problem}")
}

/// Interpret a row's `addressed:` line values (the text after `addressed:`,
/// trimmed), in the order and with the messages of
/// Milestones-Files.md § "Deliverable Rows" → "Errors"; the first failure is
/// reported.
fn parse_addressed(checked: bool, values: &[String]) -> Result<Option<Addressed>, String> {
    const MALFORMED_DECISION: &str = "missing or malformed (decided <YYYY-MM-DD> by <decider>)";
    let value = match values {
        [] => return Ok(None),
        _ if !checked => return Err("addressed: line on an unticked row".to_string()),
        [value] => value,
        _ => return Err("more than one addressed: line".to_string()),
    };
    let token_end = value.find(char::is_whitespace).unwrap_or(value.len());
    let keyword = value[..token_end].trim_end_matches([',', ';', ':']);
    let status = AddressedStatus::from_keyword(keyword).ok_or_else(|| {
        format!("unknown addressed status '{keyword}', expected one of: finding, not-applicable")
    })?;
    let (inner, reason) = value[token_end..]
        .trim_start()
        .strip_prefix("(decided ")
        .and_then(|decision| decision.split_once(')'))
        .ok_or(MALFORMED_DECISION)?;
    let (date, decider) = inner.split_once(" by ").ok_or(MALFORMED_DECISION)?;
    if !is_strict_calendar_date(date) {
        return Err(format!(
            "decision date '{date}' is not a real day in YYYY-MM-DD form"
        ));
    }
    let decider = decider.trim();
    if decider.is_empty() {
        return Err("empty decider".to_string());
    }
    if decider.starts_with('@') || decider.eq_ignore_ascii_case("operator") {
        return Err(format!(
            "decider '{decider}' is not a named human (an agent alias or the bare word operator)"
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("empty reason".to_string());
    }
    Ok(Some(Addressed {
        status,
        date: date.to_string(),
        decider: decider.to_string(),
        reason: reason.to_string(),
    }))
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
        complexity: headline_property(&headline, "complexity").unwrap_or_default(),
        requires: milestone_required_features(
            &headline_property(&headline, "requires").unwrap_or_default(),
        ),
        deliverables: parse_deliverables(&headline),
        verifications: parse_verification(&headline),
        spec_changes: parse_spec_changes(&headline),
    })
}

/// Split a `:requires:` property into canonical feature names.
///
/// Space- or comma-separated, the same shape `:depends_on:` uses, because a
/// plan author writing both should not have to remember two separators. The
/// names are NOT validated here: the canonical catalog lives in
/// `ah_domain_types::executor_features::canonical`, executors may legitimately
/// advertise non-canonical names, and a linter that rejected those would make
/// this file the gate on a vocabulary it does not own. An unsatisfiable
/// requirement is caught where it matters — at placement, naming the feature.
pub fn milestone_required_features(value: &str) -> Vec<String> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|entry| !entry.is_empty() && !entry.eq_ignore_ascii_case("none"))
        .map(|entry| entry.trim_end_matches('.').to_string())
        .collect()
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
    let rest = rest.trim();
    // A heading with no name is not a milestone heading. Matches the
    // TypeScript rule's trailing `(.+)`, which likewise refuses `** M1:`.
    if rest.is_empty() {
        return None;
    }
    Some((id.to_string(), rest.to_string()))
}

/// Does `value` name a milestone?
///
/// This is the Rust half of a rule that has to hold in two languages, and it
/// used to be much narrower than the other half: it required a literal `M`
/// followed by a digit, so `ah milestone list` answered "No milestones found"
/// for FOURTEEN campaign files that ship in this repository — every plan whose
/// milestones are named `CM0`, `SW1`, `E.1`, `AG0`, `CFG1`, `CU0`, `F.1`,
/// `EX0`, `IP-M0`, `A.1`, `OT1`, `X0`, `S.1` or `FM1`. The TypeScript parser
/// read all of them, which is what made this a disagreement rather than a
/// shared limitation: the same file was a plan to one tool and empty to the
/// other.
///
/// The accepted shape is exactly `MILESTONE_HEADLINE_RE` in
/// `js-libs/milestones-file/src/parser.ts`, which is the grammar of
/// `ah-lib/specs/Milestones-Files.md` § "Milestone ID Format" with lowercase
/// letters also allowed:
///
/// ```text
/// (?:(?:[A-Za-z][A-Za-z0-9]*-)*[A-Za-z][A-Za-z0-9_.]*\d|(?:[A-Za-z][A-Za-z0-9]*-)+\d)[A-Za-z0-9_.]*
/// ```
///
/// Zero or more `PREFIX-` segments (a letter, then letters and digits), then a
/// core with no `-`: either a letter followed by letters, digits, `_` and `.`
/// with at least one digit (`M0`, `F.13`, `IP-M1`), so that ordinary prose
/// headings (`Deliverables`, `Verification`) are not mistaken for milestones;
/// or, only after at least one prefix, a digit followed by the same characters
/// (`DEL-9`, `CXP-EVM-6`, `YH-3a`, `M-S0L-12`). A bare `9` is not an id.
///
/// `milestone_parser_conformance` holds the two implementations to this shape
/// on every `.milestones.org` in `specs/`.
fn is_milestone_id(value: &str) -> bool {
    // `-` is in neither core's character class, so every `-`-separated
    // segment but the last is a prefix and the last is the core. No
    // backtracking is needed: `M0-a` is rejected because `a` is no core.
    let mut segments = value.split('-');
    let core = segments.next_back().unwrap_or_default();
    let mut prefixes = 0usize;
    for prefix in segments {
        let mut chars = prefix.chars();
        if !(chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric()))
        {
            return false;
        }
        prefixes += 1;
    }

    let mut chars = core.chars();
    let mut saw_digit = match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => false,
        // A numeric core (`DEL-9`) needs a prefix; a bare number is no id.
        Some(c) if c.is_ascii_digit() && prefixes > 0 => true,
        _ => return false,
    };
    for c in chars {
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            return false;
        }
        saw_digit |= c.is_ascii_digit();
    }
    saw_digit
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

    let addressed = addressed_lines_by_item_line(&deliverables);
    headline_list_entries_with_lines(&deliverables)
        .into_iter()
        .filter_map(|(line, entry)| {
            parse_deliverable_entry(
                &entry,
                addressed.get(&line).map(Vec::as_slice).unwrap_or_default(),
            )
        })
        .collect()
}

/// The `addressed:` values of each list item in `headline`'s own section,
/// keyed by the item's line index within `headline.raw()`.
///
/// Rows themselves come from the line-based [`headline_list_entries`], which
/// joins every non-bullet line into the preceding entry. Which lines are a
/// row's `addressed:` lines, though, follows Org's structure, as
/// Milestones-Files.md § "Deliverable Rows" defines them and the schema rule
/// `deliverables.addressed` reads them: a line of the item's own paragraphs,
/// after its first line, never of a nested item, block, drawer or table.
fn addressed_lines_by_item_line(headline: &Headline) -> HashMap<usize, Vec<String>> {
    let mut by_line = HashMap::new();
    let Some(section) = headline.section() else {
        return by_line;
    };
    let raw = headline.syntax().to_string();
    let headline_start = headline.syntax().text_range().start();
    for item in section.syntax().descendants().filter_map(ListItem::cast) {
        let offset = usize::from(item.syntax().text_range().start() - headline_start);
        let line = raw.get(..offset).unwrap_or_default().matches('\n').count();
        let values: Vec<String> = list_item_paragraph_lines(&item)
            .into_iter()
            .filter(|(on_first_line, _)| !on_first_line)
            .filter_map(|(_, text)| {
                text.trim().strip_prefix("addressed:").map(|value| value.trim().to_string())
            })
            .collect();
        if !values.is_empty() {
            by_line.insert(line, values);
        }
    }
    by_line
}

/// The lines of `item`'s own paragraphs, in order, each flagged with whether
/// it sits on the item's first (bullet) line.
///
/// orgize wraps an item's body in LIST_ITEM_CONTENT; only its immediate
/// paragraphs are read, so nested lists, blocks, drawers, tables, keywords
/// and comments contribute no line. The Spec Changes review records and the
/// deliverable rows' `addressed:` lines are both read this way.
fn list_item_paragraph_lines(item: &ListItem) -> Vec<(bool, String)> {
    let item_raw = item.syntax().to_string();
    let item_start = item.syntax().text_range().start();
    let mut lines = Vec::new();
    for paragraph in item
        .syntax()
        .children()
        .filter(|node| node.kind() == orgize::SyntaxKind::LIST_ITEM_CONTENT)
        .flat_map(|body| body.children().collect::<Vec<_>>())
        .filter_map(orgize::ast::Paragraph::cast)
    {
        let offset = usize::from(paragraph.syntax().text_range().start() - item_start);
        let starts_on_first_line = !item_raw.get(..offset).unwrap_or_default().contains('\n');
        for (index, line) in paragraph.raw().lines().enumerate() {
            lines.push((starts_on_first_line && index == 0, line.to_string()));
        }
    }
    lines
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

fn parse_spec_changes(milestone: &Headline) -> Vec<SpecChange> {
    // Collect every matching direct subsection, including the allowed heading
    // suffixes. A second review-record section must not hide pending entries.
    milestone
        .headlines()
        .filter(|headline| {
            headline_title(headline).to_ascii_lowercase().starts_with("spec changes")
        })
        .filter_map(|headline| headline.section())
        .flat_map(|section| section.syntax().children().filter_map(List::cast).collect::<Vec<_>>())
        .flat_map(|list| list.syntax().children().filter_map(ListItem::cast).collect::<Vec<_>>())
        .map(|item| {
            let mut change = SpecChange::default();
            // Only the record's own paragraphs, so nested lists and blocks
            // can never grant approval.
            for (_, line) in list_item_paragraph_lines(&item) {
                let Some((key, value)) = line.trim().split_once(':') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                if change.fields.insert(key.clone(), value.trim().to_string()).is_some() {
                    change.duplicate_fields.push(key);
                }
            }
            change
        })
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
    headline_list_entries_with_lines(headline)
        .into_iter()
        .map(|(_, entry)| entry)
        .collect()
}

/// The list entries of `headline`'s body, each with the index of its bullet
/// line within `headline.raw()` (the heading line is index 0). An entry joins
/// its bullet line, without the bullet, and every following non-bullet line,
/// each trimmed.
fn headline_list_entries_with_lines(headline: &Headline) -> Vec<(usize, String)> {
    let mut entries = Vec::new();
    let mut current = Vec::new();
    let mut current_line = 0;
    let mut in_properties = false;

    for (index, line) in headline.raw().lines().enumerate().skip(1) {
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
                entries.push((current_line, current.join("\n").trim().to_string()));
                current.clear();
            }
            current_line = index;
            current.push(entry.trim().to_string());
        } else if !current.is_empty() {
            current.push(trimmed.to_string());
        }
    }

    if !current.is_empty() {
        entries.push((current_line, current.join("\n").trim().to_string()));
    }

    entries.into_iter().filter(|(_, entry)| !entry.is_empty()).collect()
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

/// One deliverable row from its joined `entry` text and the `addressed:`
/// values [`addressed_lines_by_item_line`] found for its item.
fn parse_deliverable_entry(entry: &str, addressed: &[String]) -> Option<Deliverable> {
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

    // The row's text stays as the plan wrote it; its `addressed:` line is
    // reported through `addressed`, not as part of the text.
    let text = if addressed.is_empty() {
        text.trim().to_string()
    } else {
        text.trim()
            .lines()
            .enumerate()
            .filter(|(index, line)| *index == 0 || !line.trim().starts_with("addressed:"))
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    if text.is_empty() {
        None
    } else {
        Some(Deliverable {
            text,
            checked,
            addressed: parse_addressed(checked, addressed),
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

    /// `Milestones-Files.md` § "Milestone ID Format", lenient (lowercase) form.
    #[test]
    fn milestone_id_grammar_accepts_prefix_numeric_ids() {
        for id in [
            "M0",
            "M0b",
            "M17B",
            "F.13",
            "IP-M1",
            "P0-M1",
            "AB-CD-M1",
            "DEL-9",
            "CS-5",
            "ID-1",
            "CXP-EVM-6",
            "YH-3a",
            "SB-2b",
            "M-S0L-12",
            "LI0-2",
            "m1",
        ] {
            assert!(is_milestone_id(id), "{id} should be a milestone id");
        }
        for id in [
            "",
            "9",
            "12a",
            "-9",
            "DEL-",
            "DEL--9",
            "Solana",
            "COMPLETE",
            "CS-Complete",
            "none",
            "[2026-07-16:",
            "M4-perf",
            "MR-M3:",
            "M8/M11",
            "M0-a",
            "MW92-EMU-MILESTONES",
        ] {
            assert!(!is_milestone_id(id), "{id:?} should not be a milestone id");
        }
        assert_eq!(
            split_milestone_heading("DEL-4: Ship the chain"),
            Some(("DEL-4".to_string(), "Ship the chain".to_string()))
        );
        assert_eq!(split_milestone_heading("9: Not a milestone"), None);
    }

    // No mocks: the domain test parses the same valid Org fixture as the real
    // compiled CLI integration test and executes the production semantic gate.
    #[test]
    fn test_milestone_per_entry_spec_approval_gate() {
        use std::io::Write;
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
        std::fs::create_dir_all(&directory).unwrap();
        let (mut log, path) = tempfile::Builder::new()
            .prefix("spec-approval-domain-")
            .suffix(".log")
            .tempfile_in(directory)
            .unwrap()
            .keep()
            .unwrap();
        // Log before each assertion: even an unwinding assertion preserves the
        // exact input and production result in this test's unique full log.
        struct FailureLog(PathBuf);
        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    eprintln!(
                        "Spec approval log: {} ({} bytes)",
                        self.0.display(),
                        std::fs::metadata(&self.0).unwrap().len()
                    );
                }
            }
        }
        let _failure = FailureLog(path);
        let approved = include_str!("../tests/fixtures/per-entry-spec-approval.milestones.org");
        let pending = approved.replacen(
            "approval: approved 2026-11-04 by operator (relayed by fm-mgr)",
            "approval: pending",
            1,
        );
        let check = |source: &str, mode| {
            let milestones = parse_milestones(source);
            let target = milestones.iter().find(|ms| ms.id == "M1").unwrap();
            spec_approval_gate(target, mode)
        };
        writeln!(log, "pending fixture:\n{pending}").unwrap();
        let rejected = check(&pending, SpecApprovalMode::Required);
        writeln!(log, "{rejected:?}").unwrap();
        assert!(rejected.is_err(), "required pending must refuse completion");
        assert!(
            rejected.unwrap_err().to_string().contains("approval required"),
            "required pending must refuse completion"
        );
        let advisory = check(&pending, SpecApprovalMode::Advisory).unwrap();
        writeln!(log, "advisory: {advisory:?}").unwrap();
        assert_eq!(advisory.len(), 1);
        assert!(advisory[0].contains("specs/Fixture.md"));
        let result = check(approved, SpecApprovalMode::Required);
        writeln!(log, "approved fixture:\n{approved}\n{result:?}").unwrap();
        assert!(result.unwrap().is_empty());
        let milestones = parse_milestones(approved);
        let target = &milestones[1];
        assert_eq!(target.spec_changes.len(), 2);
        assert_eq!(
            target.spec_changes[0].fields["summary"],
            "Preserve [[file:Fixture.md][links]], =markup= and \"quotes\": exactly."
        );
        assert_eq!(target.spec_changes[1].fields["approval"], "'editorial'");
        assert!(target.depends_on.is_empty());
        assert!(!milestones[0].deliverables[0].checked);
        // M0/FM0 checkbox state never controls approval: checking the planning
        // milestone neither approves M1's pending entry nor is required when
        // M1's entries are approved (M0 stays unchecked in `approved`).
        let m0_checked = pending
            .replacen(
                "[ ] Specification planning",
                "[x] Specification planning",
                1,
            )
            .replacen("- [ ] M0:", "- [x] M0:", 1);
        assert!(parse_milestones(&m0_checked)[0].deliverables[0].checked);
        let result = check(&m0_checked, SpecApprovalMode::Required);
        writeln!(log, "checked M0 with pending M1: {result:?}").unwrap();
        assert!(
            result.is_err(),
            "a checked M0 must not approve M1's entries"
        );
        // A leap-day approval names a real calendar day and passes.
        let leap = approved.replacen("2026-11-04", "2028-02-29", 1);
        assert!(check(&leap, SpecApprovalMode::Required).unwrap().is_empty());
        for raw in [
            "approved",
            "approved yesterday by operator (feedback abc)",
            "approved 2026-02-30 by operator (feedback abc)",
            "approved +10000-11-04 by operator (feedback abc)",
            "approved -0001-11-04 by operator (feedback abc)",
            // Signed, extended and non-canonical dates: the grammar is exactly
            // ASCII YYYY-MM-DD naming a real calendar day.
            "approved +2026-11-04 by operator (feedback abc)",
            "approved -2026-11-04 by operator (feedback abc)",
            "approved 20261-11-04 by operator (feedback abc)",
            "approved 2026-1-04 by operator (feedback abc)",
            "approved 2026-11-4 by operator (feedback abc)",
            "approved 2026/11/04 by operator (feedback abc)",
            "approved 2026-13-01 by operator (feedback abc)",
            "approved 2025-02-29 by operator (feedback abc)",
            "approved 2026-11-31 by operator (feedback abc)",
            "approved \u{ff12}\u{ff10}\u{ff12}\u{ff16}-11-04 by operator (feedback abc)",
            "approved  2026-11-04 by operator (feedback abc)",
            "approved 2026-11-04 by  (feedback abc)",
            "approved 2026-11-04 by operator) (feedback abc)",
            "approved 2026-11-04 by operator (feedback abc",
            "APPROVED 2026-11-04 by operator (feedback abc)",
            "=editorial=",
            "[editorial]",
            "\"'editorial'\"",
            "'editorial\"",
            "unknown",
        ] {
            let source = pending.replacen("approval: pending", &format!("approval: {raw}"), 1);
            for mode in [SpecApprovalMode::Required, SpecApprovalMode::Advisory] {
                let result = check(&source, mode);
                writeln!(log, "{raw:?} {mode:?}: {result:?}").unwrap();
                assert!(result.is_err(), "malformed approval accepted: {raw:?}");
            }
        }
        for field in ["spec", "summary", "commits", "approval"] {
            let mut source = approved.to_string();
            let record_start = source.find("*** Spec Changes").unwrap();
            let start = record_start + source[record_start..].find(&format!("{field}: ")).unwrap();
            let end = start + source[start..].find('\n').unwrap();
            source.replace_range(start..end, &format!("{field}: "));
            let result = check(&source, SpecApprovalMode::Required);
            writeln!(log, "missing {field}: {result:?}").unwrap();
            assert!(result.is_err());
        }
        for raw in [
            "editorial",
            "\"editorial\"",
            "'pending'",
            "\"pending\"",
            "approved 2026-11-04 by A Human (feedback fb-81c2)",
            "approved 2026-11-04 by Alice (operator) (feedback fb-1)",
            "approved 2026-11-04 by operator (relayed by Morgan (manager))",
            "'approved 2026-11-04 by operator (relayed by fm-mgr)'",
            // The note is free text: blank, or absent altogether.
            "approved 2026-11-04 by operator (feedback )",
            "approved 2026-11-04 by operator (relayed by )",
            "approved 2026-11-04 by operator",
        ] {
            let result = classify_spec_approval(raw);
            writeln!(log, "valid {raw:?}: {result:?}").unwrap();
            assert!(result.is_ok());
        }
        let source_block = approved.replacen(
            "approval: 'editorial'",
            "#+begin_src text\n      approval: editorial\n      #+end_src",
            1,
        );
        let result = check(&source_block, SpecApprovalMode::Required);
        writeln!(log, "embedded source-block approval: {result:?}").unwrap();
        assert!(
            result.is_err(),
            "an approval example is not an approval field"
        );
        let legacy = approved.replacen(
            "    - spec: specs/Editorial.md\n      summary: Correct a link.\n      commits: pending\n      approval: 'editorial'",
            "    - =specs/Editorial.md= (links)", 1);
        let result = check(&legacy, SpecApprovalMode::Required);
        writeln!(log, "unstructured entry: {result:?}").unwrap();
        assert!(
            result.is_err(),
            "an unstructured entry cannot implicitly approve a change"
        );
        for suffix in ["", " — Details"] {
            let source =
                pending.replacen("*** Spec Changes", &format!("*** Spec Changes{suffix}"), 1);
            let result = check(&source, SpecApprovalMode::Required);
            writeln!(log, "section suffix {suffix:?}: {result:?}").unwrap();
            assert!(result.is_err());
            let source =
                approved.replacen("*** Spec Changes", &format!("*** Spec Changes{suffix}"), 1);
            assert!(check(&source, SpecApprovalMode::Required).unwrap().is_empty());
        }
        let extra = "*** Spec Changes — More
    - spec: specs/More.md
      summary: More behavior.
      commits: pending
      approval: pending

";
        let source = approved.replacen(
            "*** Verification
    - test_name: test_per_entry_fixture",
            &format!(
                "{extra}*** Verification
    - test_name: test_per_entry_fixture"
            ),
            1,
        );
        let result = check(&source, SpecApprovalMode::Required);
        writeln!(log, "second matching subsection: {result:?}").unwrap();
        assert!(result.is_err());
        let second_approved = source.replacen(
            "approval: pending",
            "approval: approved 2026-11-04 by operator (relayed by fm-mgr)",
            1,
        );
        let result = check(&second_approved, SpecApprovalMode::Required);
        writeln!(log, "approved second matching subsection: {result:?}").unwrap();
        assert!(result.unwrap().is_empty());
        let pending_example = pending.replacen(
            "approval: pending",
            "approval: pending
      #+begin_example
      approval: editorial
      #+end_example",
            1,
        );
        let result = check(&pending_example, SpecApprovalMode::Required);
        writeln!(log, "outer pending with approved example: {result:?}").unwrap();
        assert!(result.is_err());
        let duplicate = approved.replacen(
            "approval: 'editorial'",
            "approval: pending\n      approval: editorial",
            1,
        );
        assert!(check(&duplicate, SpecApprovalMode::Required).is_err());
        // No record is dropped merely because another record approved a spec.
        let last_pending = approved.replacen("approval: 'editorial'", "approval: pending", 1);
        assert!(check(&last_pending, SpecApprovalMode::Required).is_err());
        writeln!(log, "duplicate and final-entry rejection passed").unwrap();
    }

    const GATE_ORG: &str = r#"#+TITLE: Gate Test

* Milestones

** M1: Ready to close
   :PROPERTIES:
   :status: planned
   :complexity: large
   :END:

*** Deliverables
    - [x] Build the thing
    - [x] Test the thing

*** Verification
    - test_name: test_thing
      status: passing

** M2: Not ready
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Unfinished work

*** Verification
    - test_name: test_other
      status: pending
"#;

    #[test]
    #[serial_test::parallel(env)]
    fn complexity_property_is_parsed_and_absent_tolerant() {
        let milestones = parse_milestones(GATE_ORG);
        let m1 = milestones.iter().find(|m| m.id == "M1").unwrap();
        let m2 = milestones.iter().find(|m| m.id == "M2").unwrap();
        assert_eq!(m1.complexity, "large");
        assert_eq!(m2.complexity, "", "absent :complexity: yields empty string");
    }

    /// `ah review milestone` records `:review:` in the reviewed milestone's
    /// drawer only: added before `:END:` the first time, rewritten after.
    #[test]
    #[serial_test::parallel(env)]
    fn set_property_in_content_adds_then_rewrites_review_in_one_milestone() {
        let content = "* Milestones\n** M1: One\n   :PROPERTIES:\n   :status: completed\n   :END:\n** M2: Two\n   :PROPERTIES:\n   :status: planned\n   :END:\n";
        let added = set_property_in_content(content, "M1", "review", "passed 2026-11-24 by r")
            .expect("M1 has a drawer");
        assert_eq!(
            added,
            "* Milestones\n** M1: One\n   :PROPERTIES:\n   :status: completed\n   :review: passed 2026-11-24 by r\n   :END:\n** M2: Two\n   :PROPERTIES:\n   :status: planned\n   :END:\n"
        );
        let rewritten = set_property_in_content(&added, "M1", "review", "passed 2026-11-25 by s")
            .expect("M1 has a drawer");
        assert_eq!(
            rewritten,
            added.replace("2026-11-24 by r", "2026-11-25 by s")
        );
        assert!(
            set_property_in_content("** M3: Bare\nText.\n", "M3", "review", "x").is_none(),
            "a milestone without a drawer is refused"
        );
        assert!(set_property_in_content(content, "M9", "review", "x").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn set_status_in_content_flips_only_target_milestone() {
        let updated = set_status_in_content(GATE_ORG, "M1", "completed");
        // M1 status flipped
        assert!(updated.contains("** M1: Ready to close\n   :PROPERTIES:\n   :status: completed"));
        // M2 untouched
        assert!(updated.contains("** M2: Not ready\n   :PROPERTIES:\n   :status: planned"));
        // Deliverables preserved
        assert!(updated.contains("- [x] Build the thing"));
        assert!(updated.contains("- [ ] Unfinished work"));
        // :complexity: preserved
        assert!(updated.contains(":complexity: large"));
    }

    /// Work selection must skip every terminal status, `superseded` included.
    ///
    /// `superseded` names a retired product path — the work will never be done
    /// because a later plan replaced it (see `ah-lib/specs/Milestones-Files.md`
    /// §"Terminal statuses"). The selector in [`current_milestone_for_path`] is
    /// an allow-list, so the status is excluded by construction; this test
    /// pins that, because a future edit that turned the allow-list into a
    /// deny-list (`!= "completed"`) would silently dispatch an agent to build
    /// a product path the project deliberately abandoned. That failure is
    /// silent by nature, so it needs an explicit regression test rather than
    /// review attention.
    #[test]
    #[serial_test::parallel(env)]
    fn current_milestone_skips_terminal_statuses_including_superseded() {
        fn ms(id: &str, status: &str) -> Milestone {
            Milestone {
                id: id.to_string(),
                title: format!("{id} title"),
                status: status.to_string(),
                depends_on: String::new(),
                complexity: String::new(),
                requires: Vec::new(),
                deliverables: Vec::new(),
                verifications: Vec::new(),
                spec_changes: Vec::new(),
            }
        }

        // A file with no `:current_milestone:` pointer, so selection falls
        // through to the status scan rather than short-circuiting.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("plan.milestones.org");
        std::fs::write(&path, "#+TITLE: Test Milestones\n").unwrap();

        // Every terminal status precedes the only live milestone.
        let milestones = vec![
            ms("M0", "completed"),
            ms("M1", "done"),
            ms("M2", "blocked"),
            ms("M3", "superseded"),
            ms("M4", "planned"),
        ];
        assert_eq!(
            current_milestone_for_path(&path, &milestones).unwrap(),
            "M4",
            "selection must skip superseded (and the other terminal statuses) \
             and pick the first genuinely incomplete milestone"
        );

        // A plan whose only non-completed milestone is superseded has no work
        // left: selection must report none rather than offering the retired one.
        let retired = vec![ms("M0", "completed"), ms("M1", "superseded")];
        assert_eq!(
            current_milestone_for_path(&path, &retired).unwrap(),
            "",
            "a superseded milestone must never be offered as the current work item"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn heading_matches_milestone_matches_only_exact_id() {
        assert!(heading_matches_milestone("** M1: Foo", "M1"));
        assert!(heading_matches_milestone("*** M8B: Bar", "M8B"));
        assert!(!heading_matches_milestone("** M12: Foo", "M1"));
        assert!(!heading_matches_milestone("  not a heading", "M1"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn set_milestone_status_on_disk_single_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("plan.milestones.org");
        std::fs::write(&path, GATE_ORG).unwrap();
        set_milestone_status_on_disk(&path, "M1", "completed").unwrap();
        let milestones = parse_milestones_from_file(&path).unwrap();
        assert_eq!(
            milestones.iter().find(|m| m.id == "M1").unwrap().status,
            "completed"
        );
        assert_eq!(
            milestones.iter().find(|m| m.id == "M2").unwrap().status,
            "planned"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // -------------------------------------------------------------------------
    // create_milestone_wiki — wiki layout scaffolding
    // -------------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn create_milestone_wiki_produces_index_and_detail_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        create_milestone_wiki("MyInit", &dir, 2).unwrap();

        // Index file exists
        let index = dir.join("MyInit.milestones.org");
        assert!(index.exists(), "index file not created");
        let index_content = std::fs::read_to_string(&index).unwrap();
        assert!(index_content.contains("#+TITLE: MyInit Milestones"));
        assert!(index_content.contains("* Milestones"));
        assert!(index_content.contains("** M0:"), "M0 stub in index");
        assert!(index_content.contains("** M1:"), "M1 stub in index");
        assert!(
            index_content.contains(":milestone_file:"),
            "milestone_file property in index"
        );

        // Detail pages exist
        let detail_dir = dir.join("MyInit").join("milestones");
        assert!(detail_dir.is_dir(), "milestones sub-directory not created");
        let mut detail_files: Vec<_> = std::fs::read_dir(&detail_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("org"))
            .collect();
        detail_files.sort_by_key(|e| e.file_name());
        assert_eq!(detail_files.len(), 2, "2 detail pages for 2 milestones");

        // Each detail page contains :milestone_id: and :milestone_order:
        for entry in &detail_files {
            let content = std::fs::read_to_string(entry.path()).unwrap();
            assert!(
                content.contains(":milestone_id:"),
                "detail page missing :milestone_id:"
            );
            assert!(
                content.contains(":milestone_order:"),
                "detail page missing :milestone_order:"
            );
            assert!(content.contains("* Milestone Content"));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_milestone_wiki_detail_pages_parseable_as_milestones() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        create_milestone_wiki("ParseTest", &dir, 2).unwrap();

        let detail_dir = dir.join("ParseTest").join("milestones");
        let mut detail_files: Vec<_> =
            std::fs::read_dir(&detail_dir).unwrap().filter_map(|e| e.ok()).collect();
        detail_files.sort_by_key(|e| e.file_name());

        for (i, entry) in detail_files.iter().enumerate() {
            let milestones = parse_milestones_from_file(&entry.path()).unwrap();
            assert_eq!(
                milestones.len(),
                1,
                "each detail page has exactly 1 milestone"
            );
            assert_eq!(milestones[0].id, format!("M{i}"));
            assert_eq!(milestones[0].status, "planned");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_milestone_wiki_fails_if_index_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        std::fs::write(dir.join("Clash.milestones.org"), "existing").unwrap();
        let result = create_milestone_wiki("Clash", &dir, 1);
        assert!(result.is_err(), "should fail when index already exists");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_milestone_file_single_layout_still_works() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        create_milestone_file("Legacy", &dir, 2).unwrap();

        let path = dir.join("Legacy.milestones.org");
        assert!(path.exists());
        let milestones = parse_milestones_from_file(&path).unwrap();
        assert_eq!(milestones.len(), 2);
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[1].id, "M1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_milestone_wiki_index_parseable_via_stubs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        create_milestone_wiki("RoundTrip", &dir, 2).unwrap();

        let index = dir.join("RoundTrip.milestones.org");
        let milestones = parse_milestones_from_file(&index).unwrap();
        assert_eq!(
            milestones.len(),
            2,
            "index stub path must yield 2 milestones"
        );
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[1].id, "M1");
        assert_eq!(milestones[0].status, "planned");
        assert_eq!(milestones[1].status, "planned");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn set_milestone_status_on_disk_wiki_stub_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        create_milestone_wiki("WikiStatus", &dir, 2).unwrap();
        let index = dir.join("WikiStatus.milestones.org");
        let m0_detail = dir
            .join("WikiStatus")
            .join("milestones")
            .join("000-m0-milestone-0.milestones.org");
        let original_index = std::fs::read_to_string(&index).unwrap();

        set_milestone_status_on_disk(&index, "M0", "completed").unwrap();

        assert_eq!(
            std::fs::read_to_string(&index).unwrap(),
            original_index,
            "wiki status updates must not rewrite the index stub"
        );

        let detail_milestones = parse_milestones_from_file(&m0_detail).unwrap();
        assert_eq!(
            detail_milestones[0].status, "completed",
            "M0 status must be flipped on the authoritative detail page"
        );

        let err = match parse_milestones_from_file(&index) {
            Ok(_) => panic!("stale wiki index status should not parse successfully"),
            Err(err) => err.to_string(),
        };
        assert!(
            err.contains("Milestone M0 status mismatch"),
            "stale wiki index status should be reported as a mismatch, got: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn check_milestone_verification_accepts_passing_status() {
        let content = r#"#+TITLE: Passing Status Test

* Milestones

** M1: Done
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Work done

*** Verification
    - test_name: test_thing
      status: passing
"#;
        let milestones = parse_milestones(content);
        let ms = milestones.iter().find(|m| m.id == "M1").unwrap();
        assert_eq!(ms.verifications[0].status, "passing");
        let unmet: Vec<_> = ms
            .verifications
            .iter()
            .filter(|v| !verification_is_passing(&v.status))
            .collect();
        assert!(
            unmet.is_empty(),
            "check_milestone gate must accept 'passing' status"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn check_milestone_verification_accepts_done_alias() {
        let content = r#"#+TITLE: Done Status Test

* Milestones

** M1: Done
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Work done

*** Verification
    - test_name: test_thing
      status: done
"#;
        let milestones = parse_milestones(content);
        let ms = milestones.iter().find(|m| m.id == "M1").unwrap();
        assert_eq!(ms.verifications[0].status, "done");
        let unmet: Vec<_> = ms
            .verifications
            .iter()
            .filter(|v| !verification_is_passing(&v.status))
            .collect();
        assert!(
            unmet.is_empty(),
            "check_milestone gate must accept 'done' status"
        );
    }

    /// Approval records the Review Record grammar accepts: `approved <date> by
    /// <who>`, optionally followed by ` (<note>)` whose text is never checked
    /// (Milestones-Files.md § "Approval."). No approver name is special.
    const FREE_NOTE_APPROVALS: &[&str] = &[
        "approved 2026-12-12 by ZK",
        "approved 2026-12-12 by Ana Ruiz (RM-1)",
        "approved 2026-12-12 by operator (relayed by the operator's manager)",
        "approved 2026-12-12 by operator (feedback fb-1)",
        "approved 2026-12-12 by x (anything: at all, even (nested))",
        "approved 2026-12-12 by operator ()",
        "approved 2026-12-12 by a by b (c)",
        "'approved 2026-12-12 by Ana Ruiz (RM-1)'",
        "\"approved 2026-12-12 by ZK\"",
    ];

    /// Approval records the grammar refuses even though the note is free text:
    /// a malformed date, a blank `<who>`, a bracket in `<who>`, an unclosed
    /// note, a misspelt keyword or no `by <who>` at all.
    const MALFORMED_FREE_NOTE_APPROVALS: &[&str] = &[
        "approved 2026-02-30 by ZK (RM-1)",
        "approved +2026-11-04 by ZK (RM-1)",
        "approved 2026-12-12 by ",
        "approved 2026-12-12 by  (RM-1)",
        "approved 2026-12-12 by ZK)",
        "approved 2026-12-12 by Z(K) (RM-1)",
        "approved 2026-12-12 by ZK(RM-1)",
        "approved 2026-12-12 by ZK (RM-1",
        "approved 2026-12-12 by ZK (RM-1) later",
        "approvedx 2026-12-12 by ZK",
        "approved 2026-12-12",
        "'approved 2026-12-12 by ZK (RM-1",
    ];

    /// Operator ruling 2026-12-12: the parenthesised note after `<who>` is free
    /// text and optional; nothing inside it is enforced and no approver name is
    /// required. Drives the production classifier the gate uses.
    #[test]
    fn test_spec_approval_note_is_free_text() {
        use std::io::Write;
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
        std::fs::create_dir_all(&directory).unwrap();
        let (mut log, path) = tempfile::Builder::new()
            .prefix("spec-approval-note-")
            .suffix(".log")
            .tempfile_in(directory)
            .unwrap()
            .keep()
            .unwrap();
        let mut failures = Vec::new();
        for (values, expect_approved) in [
            (FREE_NOTE_APPROVALS, true),
            (MALFORMED_FREE_NOTE_APPROVALS, false),
        ] {
            for raw in values {
                let result = classify_spec_approval(raw);
                writeln!(log, "{raw:?}: {result:?}").unwrap();
                let approved = matches!(result, Ok(SpecApproval::Approved));
                if approved != expect_approved || (!expect_approved && result.is_ok()) {
                    failures.push(format!("{raw:?}: {result:?}"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "misclassified approvals {failures:?}; log {} ({} bytes)",
            path.display(),
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        );
    }

    /// FM1: the schema's `spec-changes.record` rule mirrors the per-entry
    /// approval gate. Differential, no mocks: every variant of M1's first
    /// record is judged by the production gate (`spec_approval_gate`, advisory
    /// mode so `pending` passes) and by the shipped schema through `oq_core`;
    /// a gate refusal must be exactly one warning with the gate's own message,
    /// and a gate pass must be no diagnostic.
    #[test]
    fn test_spec_changes_schema_rule_agrees_with_the_approval_gate() {
        let approved = include_str!("../tests/fixtures/per-entry-spec-approval.milestones.org");
        let approval = "approval: approved 2026-11-04 by operator (relayed by fm-mgr)";
        let record = "    - spec: specs/Fixture.md
      sections: Review: [[file:Fixture.md][links]]; =markup=
      summary: Preserve [[file:Fixture.md][links]], =markup= and \"quotes\": exactly.
      commits: pending
      approval: approved 2026-11-04 by operator (relayed by fm-mgr)";
        assert!(approved.contains(record));
        let mut variants: Vec<String> = [
            "pending",
            "editorial",
            "'editorial'",
            "\"pending\"",
            "approved 2026-11-04 by operator (feedback fb-81c2)",
            "approved 2026-11-04 by operator (relayed by Morgan (manager))",
            "'approved 2026-11-04 by operator (relayed by fm-mgr)'",
            "approved 2028-02-29 by operator (feedback fb-1)",
            "approved 2000-02-29 by operator (feedback fb-1)",
            "approved 0000-02-29 by operator (feedback fb-1)",
            "approved 2026-11-04 by a by b (feedback x (y))",
            "approved",
            "approved 2026-02-30 by operator (feedback fb-1)",
            "approved 2025-02-29 by operator (feedback fb-1)",
            "approved 1900-02-29 by operator (feedback fb-1)",
            "approved 2026-13-01 by operator (feedback fb-1)",
            "approved 2026-00-10 by operator (feedback fb-1)",
            "approved 2026-11-00 by operator (feedback fb-1)",
            "approved +2026-11-04 by operator (feedback fb-1)",
            "approved 20261-11-04 by operator (feedback fb-1)",
            "approved 2026-11-4 by operator (feedback fb-1)",
            "approved 2026-11-04 by  (feedback fb-1)",
            "approved 2026-11-04 by operator (feedback )",
            "approved 2026-11-04 by operator (relayed by )",
            "approved 2026-11-04 by operator (relayed by fm-mgr) later",
            "approved 2026-11-04 by operator, relayed by fm-mgr",
            "requirements approved 2026-11-04 by operator (feedback fb-1)",
            "=editorial=",
            "[editorial]",
            "\"'editorial'\"",
            "'editorial\"",
            "Editorial",
            "unknown",
            "",
        ]
        .iter()
        .chain(FREE_NOTE_APPROVALS)
        .chain(MALFORMED_FREE_NOTE_APPROVALS)
        .map(|value| approved.replacen(approval, &format!("approval: {value}"), 1))
        .collect();
        for (from, to) in [
            // Missing and blank fields, in the gate's field order.
            ("    - spec: specs/Fixture.md\n", "    - sections: x\n"),
            ("      summary: Preserve", "      summery: Preserve"),
            (
                "      commits: pending\n      approval: approved",
                "      commits:\n      approval: approved",
            ),
            (approval, ""),
            // Names are case-insensitive; a repeated name is a duplicate.
            ("      commits: pending", "      Commits: pending"),
            (
                "      commits: pending",
                "      commits: pending\n      Summary: twice",
            ),
            (
                "      commits: pending",
                "      commits: pending\n      commits: twice\n      commits: thrice",
            ),
            // A deeper-indented field line is still a field line.
            ("      commits: pending", "         commits: pending"),
            // A ` :: ` inside a value does not hide the field.
            ("      commits: pending", "      commits: pending :: later"),
            // Nested lists and literal blocks hold no fields.
            (approval, "- note\n        approval: editorial"),
            (
                approval,
                "#+begin_src text\n      approval: editorial\n      #+end_src",
            ),
            (
                approval,
                "approval: pending\n      #+begin_example\n      approval: unknown\n      #+end_example",
            ),
            // An unstructured entry and a description-tag first line.
            (record, "    - =specs/Fixture.md= (links)"),
            (
                "    - spec: specs/Fixture.md",
                "    - spec :: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    1. spec: specs/Fixture.md",
            ),
        ] {
            assert!(approved.contains(from), "{from}");
            variants.push(approved.replacen(from, to, 1));
        }
        // Vacuity guard: both verdicts are exercised many times.
        assert_eq!(spec_changes_rule_agrees_with_the_gate(&variants), (28, 42));
    }

    /// Judge each source's M1 with the production gate (advisory mode, so
    /// `pending` passes) and with the shipped schema's `spec-changes.record`
    /// rule through `oq_core`; a gate refusal must be exactly one warning with
    /// the gate's own message, and a gate pass must be no diagnostic. Returns
    /// `(passed, refused)`.
    fn spec_changes_rule_agrees_with_the_gate(variants: &[String]) -> (usize, usize) {
        let schema = oq_core::Schema::from_toml(
            &ah_lib_loader::AhLib::embedded()
                .load_path("specs/milestones-file.schema.toml")
                .unwrap(),
        )
        .unwrap();
        let (mut refused, mut passed) = (0, 0);
        for source in variants {
            let milestones = parse_milestones(source);
            let target = milestones.iter().find(|ms| ms.id == "M1").unwrap();
            let gate = spec_approval_gate(target, SpecApprovalMode::Advisory)
                .err()
                .map(|error| error.to_string());
            let warnings: Vec<_> = schema
                .validate(source)
                .unwrap()
                .diagnostics
                .into_iter()
                .filter(|d| d.rule_id == crate::lint::SPEC_CHANGES_RECORD_RULE)
                .inspect(|d| assert_eq!(d.severity, oq_core::Severity::Warning))
                .map(|d| d.message)
                .collect();
            assert_eq!(
                warnings,
                gate.iter().cloned().collect::<Vec<_>>(),
                "{source:?}"
            );
            if gate.is_some() {
                refused += 1;
            } else {
                passed += 1;
            }
        }
        (passed, refused)
    }

    /// FM1 review: `spec-changes.record` agrees with the gate on layouts and
    /// characters the first differential does not reach: Unicode and tab
    /// whitespace, CRLF, approval casing, calendar extremes (years 0000 and
    /// 9999, Feb 29 in 1900/2000), a lower-case checkbox, case-different
    /// duplicate names, non-paragraph elements inside a record (drawer,
    /// table, fixed-width, keyword, comment), deeper nested lists and a second
    /// `Spec Changes` subsection. No mocks: production gate and shipped schema.
    #[test]
    fn test_spec_changes_schema_rule_agrees_with_the_gate_on_edge_layouts() {
        let approved = include_str!("../tests/fixtures/per-entry-spec-approval.milestones.org");
        let approval = "approval: approved 2026-11-04 by operator (relayed by fm-mgr)";
        let mut variants: Vec<String> = [
            "Pending",
            "EDITORIAL",
            "pending ",
            "approved 0000-01-01 by operator (feedback fb-1)",
            "approved 9999-12-31 by operator (feedback fb-1)",
            "approved 2000-02-29 by operator (feedback fb-1)",
            "approved 1900-02-29 by operator (feedback fb-1)",
            "approved 2400-02-29 by operator (feedback fb-1)",
            "approved 2100-02-29 by operator (feedback fb-1)",
            "approved 2026-04-31 by operator (feedback fb-1)",
            "approved 2026-11-04 by operator (feedback fb-1)\u{a0}",
            "approved\u{a0}2026-11-04 by operator (feedback fb-1)",
            "approved 2026-11-04 by \u{3000} (feedback fb-1)",
            "approved 2026-11-04 by operator (feedback \u{2003})",
            "approved 2026-11-04\tby operator (feedback fb-1)",
            "approved 2026-11-04 by operator (feedback fb-1)\u{200b}",
            "approved 2026-11-04 by operator (feedback fb-1\u{ad})",
            "approved \u{ff12}026-11-04 by operator (feedback fb-1)",
            "approved 2026-11-04 by operator (feedback \\ \"q\")",
            "approved 2026-11-04 by ope\u{301}rator (feedback \u{1b}\u{7f}\u{85}\u{feff})",
            "approved 2026-11-04 by operator (feedback fb-1) \u{2060}x\u{e0001}",
        ]
        .iter()
        .map(|value| approved.replacen(approval, &format!("approval: {value}"), 1))
        .collect();
        for (from, to) in [
            (
                "    - spec: specs/Fixture.md",
                "    - [x] spec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    - [X] spec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    - [-] spec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    + spec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    1) spec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    -\tspec: specs/Fixture.md",
            ),
            (
                "    - spec: specs/Fixture.md",
                "    - spec\u{a0}: specs/Fixture.md",
            ),
            ("      commits: pending\n", "      commits:\u{a0}\u{3000}\n"),
            ("      commits: pending\n", "\tcommits: pending\n"),
            (
                "      commits: pending\n",
                "      commits: pending\n      COMMITS: again\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      - nested\n        - deeper\n          approval: editorial\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      :LOGBOOK:\n      - a: b\n      :END:\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      | a: b | c |\n      | a: b | c |\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      : x: y\n      : x: y\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      #+caption: a\n      #+caption: b\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      # a: b\n      # a: b\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n\n      note: after a blank line\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n\n\n      approval: editorial\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n  stray: less indented\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      a\u{ad}b: 1\n      a\u{ad}b: 2\n",
            ),
            (
                "      commits: pending\n",
                "      commits: pending\n      \n      \n      approval: editorial\n",
            ),
            (
                "    - spec: specs/Editorial.md\n",
                "\n*** Spec Changes (second)\n    - spec: specs/Second.md\n      summary: s\n      commits: c\n      approval: unknown\n    - spec: specs/Editorial.md\n",
            ),
        ] {
            assert!(approved.contains(from), "{from}");
            variants.push(approved.replacen(from, to, 1));
        }
        // The whole set again with CRLF line endings.
        let crlf: Vec<String> = variants.iter().map(|v| v.replace('\n', "\r\n")).collect();
        variants.extend(crlf);
        let (passed, refused) = spec_changes_rule_agrees_with_the_gate(&variants);
        // Vacuity guard: both verdicts are exercised.
        assert!(
            passed >= 10 && refused >= 10,
            "{passed} passed, {refused} refused"
        );
    }

    /// A plan whose completed M1 holds an implemented row, a decided
    /// `not-applicable` row, and a ticked parent with an implemented child and
    /// a `finding` child (Milestones-Files.md § "Deliverable Rows").
    const ADDRESSED_PLAN: &str = "#+TITLE: Addressed Rows Milestones

* Document
  :PROPERTIES:
  :next_steps: Close M2
  :last_updated: 2026-11-18
  :current_milestone: M2
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Exercise addressed deliverable rows
  :related_specs: ah-lib/specs/Milestones-Files.md
  :END:

* Milestones

** M1: Closed with decided rows
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Implemented row
    - [x] If no key is provided, close the milestone as skipped.
      addressed: not-applicable (decided 2026-11-18 by Zahary Karadjov) the key was provided and the bench ran
    - [x] Drive every provider
      - [x] driven against OpenAI
      - [x] driven against Gemini: not drivable from the page.
        addressed: finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control

*** Verification
    - test_name: test_m1
      description: M1 behaviour
      status: passing

** M2: Planned work
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Future row

*** Verification
    - test_name: test_m2
      description: M2 behaviour
      status: pending
";
    const NOT_APPLICABLE_LINE: &str = "addressed: not-applicable (decided 2026-11-18 by Zahary Karadjov) the key was provided and the bench ran";

    /// The `addressed:` line becomes the row's `Addressed`, leaves the row's
    /// text as written, and nesting implies nothing: the ticked parent is
    /// implemented and its `finding` child is reported on its own.
    #[test]
    fn test_deliverable_addressed_line_is_parsed_into_its_row() {
        let milestones = parse_milestones(ADDRESSED_PLAN);
        let m1 = &milestones[0];
        let rows: Vec<_> = m1.deliverables.iter().map(|d| (d.text.as_str(), d.checked)).collect();
        assert_eq!(
            rows,
            [
                ("Implemented row", true),
                (
                    "If no key is provided, close the milestone as skipped.",
                    true
                ),
                ("Drive every provider", true),
                ("driven against OpenAI", true),
                ("driven against Gemini: not drivable from the page.", true),
            ]
        );
        assert_eq!(m1.deliverables[0].addressed, Ok(None));
        assert_eq!(
            m1.deliverables[1].addressed,
            Ok(Some(Addressed {
                status: AddressedStatus::NotApplicable,
                date: "2026-11-18".to_string(),
                decider: "Zahary Karadjov".to_string(),
                reason: "the key was provided and the bench ran".to_string(),
            }))
        );
        // The parent's tick and the child's line are independent.
        assert_eq!(m1.deliverables[2].addressed, Ok(None));
        assert_eq!(
            m1.deliverables[4].alternative_status().map(|a| a.status),
            Some(AddressedStatus::Finding)
        );
        let gate = DeliverableGate::judge(m1);
        assert!(gate.passes());
        let listed: Vec<_> = gate.addressed.iter().map(|(row, _)| row.first_line()).collect();
        assert_eq!(
            listed,
            [
                "If no key is provided, close the milestone as skipped.",
                "driven against Gemini: not drivable from the page.",
            ]
        );
        assert_eq!(
            m1.deliverables[4].checkbox_line(),
            "[x] (finding) driven against Gemini: not drivable from the page."
        );
        assert_eq!(m1.deliverables[0].checkbox_line(), "[x] Implemented row");
        // CRLF line endings read the same.
        let crlf = parse_milestones(&ADDRESSED_PLAN.replace('\n', "\r\n"));
        assert_eq!(
            crlf[0].deliverables[1].addressed,
            m1.deliverables[1].addressed
        );
    }

    /// Each malformed form the spec lists is refused with its own problem,
    /// and the first failure wins.
    #[test]
    fn test_parse_addressed_refuses_each_malformed_form() {
        let one = |value: &str| parse_addressed(true, &[value.to_string()]);
        let ok = "finding (decided 2026-11-17 by Zahary Karadjov) no control";
        assert!(matches!(one(ok), Ok(Some(_))));
        assert_eq!(
            one("not-applicable, (decided 2028-02-29 by Zahary Karadjov) leap")
                .unwrap()
                .unwrap()
                .date,
            "2028-02-29"
        );
        assert_eq!(
            parse_addressed(false, &[ok.to_string()]),
            Err("addressed: line on an unticked row".to_string())
        );
        assert_eq!(
            parse_addressed(true, &[ok.to_string(), ok.to_string()]),
            Err("more than one addressed: line".to_string())
        );
        assert_eq!(parse_addressed(false, &[]), Ok(None));
        for (value, problem) in [
            (
                "skipped (decided 2026-11-17 by Zahary Karadjov) r",
                "unknown addressed status 'skipped'",
            ),
            (
                "implemented (decided 2026-11-17 by Zahary Karadjov) r",
                "unknown addressed status 'implemented'",
            ),
            (
                "n/a (decided 2026-11-17 by Zahary Karadjov) r",
                "unknown addressed status 'n/a'",
            ),
            (
                "Finding (decided 2026-11-17 by Zahary Karadjov) r",
                "unknown addressed status 'Finding'",
            ),
            ("", "unknown addressed status ''"),
            ("finding", "missing or malformed (decided"),
            (
                "finding decided 2026-11-17 by Zahary Karadjov r",
                "missing or malformed (decided",
            ),
            (
                "finding (decided 2026-11-17 Zahary Karadjov) r",
                "missing or malformed (decided",
            ),
            (
                "finding (decided 2026-11-17 by Zahary Karadjov r",
                "missing or malformed (decided",
            ),
            (
                "finding (decided 2026-02-30 by Zahary Karadjov) r",
                "decision date '2026-02-30'",
            ),
            (
                "finding (decided 2026-11-7 by Zahary Karadjov) r",
                "decision date '2026-11-7'",
            ),
            (
                "finding (decided yesterday by Zahary Karadjov) r",
                "decision date 'yesterday'",
            ),
            ("finding (decided 2026-11-17 by ) r", "empty decider"),
            (
                "finding (decided 2026-11-17 by @vmp-mgr) r",
                "decider '@vmp-mgr' is not a named human",
            ),
            (
                "finding (decided 2026-11-17 by operator) r",
                "decider 'operator' is not a named human",
            ),
            (
                "finding (decided 2026-11-17 by Operator) r",
                "decider 'Operator' is not a named human",
            ),
            (
                "finding (decided 2026-11-17 by Zahary Karadjov)",
                "empty reason",
            ),
            (
                "finding (decided 2026-11-17 by Zahary Karadjov)   ",
                "empty reason",
            ),
        ] {
            let error = one(value).unwrap_err();
            assert!(error.starts_with(problem), "{value:?}: {error}");
        }
        // A named human who is also called an operator is a named human.
        assert!(matches!(
            one("finding (decided 2026-11-17 by the operator Zahary Karadjov) r"),
            Ok(Some(_))
        ));
    }

    /// The `deliverables.addressed` schema rule mirrors gate 2. Differential,
    /// no mocks: every variant is judged by the production gate
    /// ([`DeliverableGate::judge`] on every milestone, so a planned one's
    /// lines count too, as they do in `ah lint`) and by the shipped schema
    /// through `oq_core`; the rule's errors must be exactly the gate's
    /// malformed-line messages, in document order.
    #[test]
    fn test_deliverables_addressed_schema_rule_agrees_with_gate_2() {
        let line = NOT_APPLICABLE_LINE;
        let mut variants: Vec<String> = [
            "not-applicable (decided 2026-11-18 by Zahary Karadjov) r",
            "finding, (decided 2026-11-18 by Zahary Karadjov) r",
            "finding;\t(decided 2026-11-18 by Zahary Karadjov)\tr",
            "finding\u{a0}(decided 2026-11-18 by Zahary Karadjov) r",
            "finding (decided 2028-02-29 by Zahary Karadjov) leap day",
            "finding (decided 2026-11-18 by Zahary (ZK)) a parenthesis in the name",
            "finding (decided 2026-11-18 by a by b) two bys",
            "finding (decided 2026-11-18 by operator Zahary) r",
            "finding:(decided 2026-11-18 by Zahary Karadjov) r",
            "skipped (decided 2026-11-18 by Zahary Karadjov) r",
            "implemented (decided 2026-11-18 by Zahary Karadjov) r",
            "n/a (decided 2026-11-18 by Zahary Karadjov) r",
            "FINDING (decided 2026-11-18 by Zahary Karadjov) r",
            "",
            "finding",
            "finding r",
            "finding (decided 2026-11-18 by Zahary Karadjov r",
            "finding (decided 2026-11-18 Zahary Karadjov) r",
            "finding (Decided 2026-11-18 by Zahary Karadjov) r",
            "finding (decided 2026)-11 by Zahary) r",
            "finding (decided 2026-02-30 by Zahary Karadjov) r",
            "finding (decided 2025-02-29 by Zahary Karadjov) r",
            "finding (decided 2026-11-8 by Zahary Karadjov) r",
            "finding (decided +2026-11-18 by Zahary Karadjov) r",
            "finding (decided \u{ff12}026-11-18 by Zahary Karadjov) r",
            "finding (decided 2026-11-18  by Zahary Karadjov) r",
            "finding (decided 2026-11-18 by ) r",
            "finding (decided 2026-11-18 by \u{3000}) r",
            "finding (decided 2026-11-18 by @vmp-mgr) r",
            "finding (decided 2026-11-18 by  @vmp-mgr) r",
            "finding (decided 2026-11-18 by operator) r",
            "finding (decided 2026-11-18 by OPERATOR ) r",
            "finding (decided 2026-11-18 by Zahary Karadjov)",
            "finding (decided 2026-11-18 by Zahary Karadjov) \u{a0} ",
        ]
        .iter()
        .map(|value| ADDRESSED_PLAN.replacen(line, &format!("addressed: {value}"), 1))
        .collect();
        let row = "    - [x] If no key is provided";
        for (from, to) in [
            // The line on unticked rows, and in a planned milestone.
            (row, "    - [ ] If no key is provided"),
            (row, "    - [-] If no key is provided"),
            (
                "    - [ ] Future row",
                "    - [ ] Future row\n      addressed: finding (decided 2026-11-18 by Zahary Karadjov) r",
            ),
            (
                "    - [ ] Future row",
                "    - [x] Future row\n      addressed: finding (decided 2026-11-18 by @agent) r",
            ),
            // Two lines, and two lines with a paragraph break between them.
            (line, &format!("{line}\n      {line}")),
            (line, &format!("{line}\n\n      {line}")),
            // Not an `addressed:` line: a block, a fixed-width line, a
            // comment, a drawer, the first line, another case, a table.
            (
                line,
                "#+begin_example\n      addressed: skipped\n      #+end_example",
            ),
            (line, ": addressed: skipped"),
            (line, "# addressed: skipped"),
            (line, ":NOTES:\n      addressed: skipped\n      :END:"),
            (line, "| addressed: skipped |"),
            (line, "Addressed: skipped"),
            (
                "    - [x] Implemented row",
                "    - [x] addressed: skipped (the row's own first line)",
            ),
            // Indentation: deeper and tab-indented continuation lines belong
            // to the row; a line under a nested item belongs to that item.
            (line, &format!("        {line}")),
            (line, &format!("\t{line}")),
            (
                line,
                "- [ ] a nested unticked row\n        addressed: finding (decided 2026-11-18 by Zahary Karadjov) r",
            ),
            (
                line,
                "- [x] a nested ticked row\n        addressed: skipped (decided 2026-11-18 by Zahary Karadjov) r",
            ),
            // A line after the nested list, back at the parent's paragraph.
            (
                "        addressed: finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control",
                "      addressed: skipped (decided 2026-11-17 by Zahary Karadjov) back in the parent",
            ),
            // The parent decided too; the child unticked under a ticked parent.
            (
                "    - [x] Drive every provider",
                "    - [x] Drive every provider\n      addressed: finding (decided 2026-11-17 by Zahary Karadjov) parent decided",
            ),
            (
                "      - [x] driven against Gemini",
                "      - [ ] driven against Gemini",
            ),
            // Other bullets and a description tag.
            (row, "    + [x] If no key is provided"),
            (row, "    1. [x] If no key is provided"),
            (row, "    - [X] If no key is provided"),
            (row, "    - [x] If no key :: is provided"),
        ] {
            assert!(ADDRESSED_PLAN.contains(from), "{from}");
            variants.push(ADDRESSED_PLAN.replacen(from, to, 1));
        }
        let crlf: Vec<String> = variants.iter().map(|v| v.replace('\n', "\r\n")).collect();
        variants.extend(crlf);
        let (passed, refused) = deliverables_addressed_rule_agrees_with_gate_2(&variants);
        // Vacuity guard: both verdicts are exercised many times.
        assert!(
            passed >= 30 && refused >= 50,
            "{passed} passed, {refused} refused"
        );
    }

    /// Judge each source with gate 2 on every milestone and with the shipped
    /// schema's `deliverables.addressed` rule through `oq_core`; the rule's
    /// errors must equal the gate's malformed-line messages. Returns
    /// `(passed, refused)`.
    fn deliverables_addressed_rule_agrees_with_gate_2(variants: &[String]) -> (usize, usize) {
        let schema = oq_core::Schema::from_toml(
            &ah_lib_loader::AhLib::embedded()
                .load_path("specs/milestones-file.schema.toml")
                .unwrap(),
        )
        .unwrap();
        let (mut passed, mut refused) = (0, 0);
        for source in variants {
            let milestones = parse_milestones(source);
            let gate: Vec<String> =
                milestones.iter().flat_map(|ms| DeliverableGate::judge(ms).malformed).collect();
            let errors: Vec<String> = schema
                .validate(source)
                .unwrap()
                .diagnostics
                .into_iter()
                .filter(|d| d.rule_id == crate::lint::DELIVERABLES_ADDRESSED_RULE)
                .inspect(|d| assert_eq!(d.severity, oq_core::Severity::Error))
                .map(|d| d.message)
                .collect();
            assert_eq!(errors, gate, "{source:?}");
            if gate.is_empty() {
                passed += 1;
            } else {
                refused += 1;
            }
        }
        (passed, refused)
    }
}
