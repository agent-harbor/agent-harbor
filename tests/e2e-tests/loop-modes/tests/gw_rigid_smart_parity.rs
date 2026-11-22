// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `e2e_gw_rigid_smart_behavioral_parity` — milestone GW5 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`
//! (`specs/Graph-Workflows.md` §"Loop modes and shipped graphs").
//!
//! The existing `ah implement` fixtures — the scenarios the loop-mode suite
//! drives the script loops with (`implement-campaign.yaml`: a `CONTINUE`
//! then a `COMPLETE`, so smart's Manager heartbeat fires once;
//! `implement-never-closes.yaml`: a supervisor that never recommends closure)
//! — are run through BOTH command adapters of each fixed loop mode:
//!
//! - the legacy script adapter (`ah implement --loop <mode>`, the ah-lib loop
//!   script spawning each phase through the SDK), and
//! - the graph-backed adapter (`ah implement --loop <mode> --graph`: the
//!   mode's versioned shipped graph, started as ONE durable workflow run on the
//!   campaign's task and executed by the server's workflow-run engine — its
//!   session nodes launched as session operations, its step script run by the
//!   daemon's executor as script nodes, the gate run inside the run),
//!
//! and the two are compared on what the milestone requires to be the same:
//!
//! - **ordered operations and prompts**: every agent run, in order, with the
//!   exact opening prompt the real agent CLI sent to the provider (system
//!   prompt included) — so the same phases, the same roles, the same order,
//!   byte-identical prompts and therefore the same LLM cost;
//! - **decision-agent invocation counts**: supervisor turns and Manager
//!   heartbeats;
//! - **gates**: what the `ah review milestone` integrity gate did, in order;
//! - **outputs**: the plan file afterwards (statuses, ticks and the milestone
//!   log entries — `milestone_started`, `supervisor_decision`,
//!   `milestone_completed` — in order), every artifact the campaign wrote under
//!   `.ah/implement/`, the campaign's success or its refusal.
//!
//! Neither side is weakened to make them match. And so that "the same" cannot
//! be the same run twice, the substrate is checked: the graph-backed run left
//! exactly one workflow run pinned at the committed shipped revision's digest,
//! whose session operations launched every agent session, while the script
//! run left no workflow run and no operation at all.
//!
//! **What is mocked, and why.** Only the LLM PROVIDER: `llm-api-proxy`'s mock
//! server answers each agent from the scenario file, because a test cannot
//! call a real model deterministically or for free. Everything above that
//! seam is real — the `ah` binary, the private daemon and its server, the
//! workflow-run engine and the scheduler, the executor running the step
//! script, the real `claude` agent CLI, the real milestone-file writer and the
//! real closure gate. The fixtures are the loop-mode suite's own, unmodified.

use std::collections::BTreeMap;
use std::path::Path;

use loop_modes_e2e::{LoopModeTest, Seam};

/// The agent both adapters run. One agent is enough: the per-agent argv
/// contracts are the loop-mode matrix's subject, and parity is a property of
/// the loop, which every agent sees the same way.
const AGENT: &str = "claude";

/// The plan the loop-mode suite's implement drivers run (`loop_modes.rs`).
const PLAN: &str = r#"#+TITLE: Probe

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-08-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Observe the milestone status transition
  :related_specs:
  :END:

  Context.

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Nothing to do

*** Verification
    - test_name: test_nothing
      description: nothing to run
      status: passed
"#;

/// The phase an agent run belongs to, read off its prompt by the same markers
/// the scenarios match phases by.
fn phase_of(prompt: &str) -> &'static str {
    if prompt.contains("# Milestone Campaign Heartbeat") {
        "heartbeat"
    } else if prompt.contains("You are the supervisor for milestone") {
        "supervision"
    } else if prompt.contains("correctness and completeness") {
        "review: correctness and completeness"
    } else if prompt.contains("design, risk and maintainability") {
        "review: design, risk and maintainability"
    } else if prompt.contains("Coordinate milestone") {
        "coordination"
    } else if prompt.contains("Implement milestone") {
        "implementation"
    } else {
        "other"
    }
}

/// What one campaign did, in the terms the comparison is made in, with every
/// path the two harnesses' temporary roots differ in normalized away.
#[derive(Debug)]
struct Observed {
    ok: bool,
    stdout: String,
    stderr: String,
    /// Every agent run's opening prompt (system prompt included), in order.
    prompts: Vec<String>,
    /// The phase of each of `prompts`.
    phases: Vec<&'static str>,
    /// What the integrity gate did, in order: `closed` or `refused`.
    gate: Vec<&'static str>,
    /// The campaign's refusal, if it failed.
    refusal: Option<String>,
    /// The plan file afterwards, entry timestamps normalized.
    plan: String,
    /// Every file under `.ah/implement/`, by relative path.
    artifacts: BTreeMap<String, String>,
    /// The task's workflow runs: `(definition digest, status)`.
    runs: Vec<(String, String)>,
    /// The task's operations: `(kind, status)`, in creation order.
    operations: Vec<(String, String)>,
    /// The task's agent sessions' roles, in creation order, and how many of
    /// them a session operation launched.
    session_roles: Vec<String>,
    sessions_bound_to_operations: usize,
}

/// Replace this harness's temporary roots in `text` with stable names.
fn normalize(t: &LoopModeTest, text: &str) -> String {
    let mut roots: Vec<(String, &str)> = Vec::new();
    for (path, name) in [(t.workspace(), "<workspace>"), (t.ah_home(), "<ah-home>")] {
        let mut spellings = vec![path.display().to_string()];
        if let Ok(real) = path.canonicalize() {
            spellings.push(real.display().to_string());
        }
        for spelling in spellings {
            // The agent CLI also names a per-project directory after the
            // workspace, every character that is not alphanumeric made `-`
            // (Claude Code's `~/.claude/projects/<mangled path>`).
            let mangled: String = spelling
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            roots.push((mangled, name));
            roots.push((spelling, name));
        }
    }
    // Longest first, so a root that is a prefix of another never wins.
    roots.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    let mut out = text.to_string();
    for (root, name) in roots {
        out = out.replace(&root, name);
    }
    out
}

/// The plan with each `*** SDK Entry <instant>` heading and `timestamp:` value
/// (the server's clock at append time) replaced by `<instant>`.
fn normalize_entry_times(plan: &str) -> String {
    plan.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("*** SDK Entry ") {
                let _ = rest;
                format!(
                    "{}*** SDK Entry <instant>",
                    &line[..line.len() - trimmed.len()]
                )
            } else if trimmed.starts_with("timestamp: ") {
                format!(
                    "{}timestamp: <instant>",
                    &line[..line.len() - trimmed.len()]
                )
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn files_under(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(root, &path, out);
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            let relative = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            out.insert(relative.replace('\\', "/"), text);
        }
    }
}

/// What [`substrate`] reads: the runs as `(definition digest, status)`, the
/// operations as `(kind, status)`, the agent sessions' roles, and how many of
/// those sessions an operation launched.
type Substrate = (
    Vec<(String, String)>,
    Vec<(String, String)>,
    Vec<String>,
    usize,
);

/// Read the task's runs, operations and sessions from the daemon's database —
/// the real storage both adapters wrote to.
fn substrate(t: &LoopModeTest) -> Substrate {
    let db = rusqlite::Connection::open_with_flags(
        t.daemon_db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open the daemon database");
    let runs = db
        .prepare("SELECT definition_digest, status FROM workflow_runs ORDER BY created_at")
        .expect("query workflow runs")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read workflow runs")
        .collect::<Result<Vec<(String, String)>, _>>()
        .expect("workflow run rows");
    let operations = db
        .prepare(
            "SELECT json_extract(document, '$.record.kind'), status FROM task_operations \
             ORDER BY created_at, operation_id",
        )
        .expect("query operations")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read operations")
        .collect::<Result<Vec<(String, String)>, _>>()
        .expect("operation rows");
    // Agent sessions only: an operation's EXECUTION session (a script node)
    // runs a program, not an agent, and is accounted for by `operations`.
    let mut roles = Vec::new();
    let mut bound = 0;
    let mut statement = db
        .prepare(
            "SELECT s.id, COALESCE(s.role, ''), \
             (SELECT COUNT(*) FROM task_operations o WHERE o.bound_session_id = s.id) \
             FROM sessions s ORDER BY s.started_at, s.id",
        )
        .expect("query sessions");
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
        })
        .expect("read sessions");
    for row in rows {
        let (role, operations_bound) = row.expect("session row");
        if role == "script" || role == "workflow" || role.is_empty() {
            continue;
        }
        roles.push(role);
        if operations_bound > 0 {
            bound += 1;
        }
    }
    (runs, operations, roles, bound)
}

/// Run one campaign of `mode` through one adapter and observe it.
fn campaign(scenario: &str, mode: &str, graph: bool, extra: &[&str]) -> Observed {
    let t = LoopModeTest::new(AGENT, scenario).expect("prepare the loop-mode harness");
    std::fs::write(t.workspace().join("plan.milestones.org"), PLAN).expect("write the plan");
    let mut args = vec![
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        mode,
        "--agent",
        AGENT,
        "--milestone-strategy",
        "single",
    ];
    args.extend_from_slice(extra);
    if graph {
        args.push("--graph");
    }
    let (stdout, stderr, ok) = t.run_ah(&args);
    let prompts: Vec<String> = t.agent_prompts().iter().map(|p| normalize(&t, p)).collect();
    let phases = prompts.iter().map(|p| phase_of(p)).collect();
    let combined = format!("{stdout}\n{stderr}");
    let gate = combined
        .lines()
        .filter_map(|line| {
            if line.contains("closed through the integrity gate.") {
                Some("closed")
            } else if line.contains("`ah review milestone` refused:") {
                Some("refused")
            } else {
                None
            }
        })
        .collect();
    let refusal = combined.lines().find(|line| line.contains("did not close after")).map(|line| {
        let start = line.find("Milestone ").unwrap_or(0);
        line[start..].trim().to_string()
    });
    let plan = normalize_entry_times(&normalize(&t, &t.read("plan.milestones.org")));
    let mut artifacts = BTreeMap::new();
    let implement_dir = t.workspace().join(".ah").join("implement");
    files_under(&implement_dir, &implement_dir, &mut artifacts);
    let artifacts = artifacts.into_iter().map(|(k, v)| (k, normalize(&t, &v))).collect();
    let (runs, operations, session_roles, sessions_bound_to_operations) = substrate(&t);
    t.assert_only_the_named_agent_spoke();
    Observed {
        ok,
        stdout,
        stderr,
        prompts,
        phases,
        gate,
        refusal,
        plan,
        artifacts,
        runs,
        operations,
        session_roles,
        sessions_bound_to_operations,
    }
}

/// The digest the committed shipped revision of `mode` pins.
fn shipped_digest(mode: &str) -> String {
    let path = loop_modes_e2e::workspace_root()
        .join("ah-lib/workflows/graphs/implement")
        .join(format!("ah.implement.{mode}.revision.json"));
    let revision: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read the shipped revision"))
            .expect("the shipped revision is JSON");
    revision["definitionDigest"].as_str().expect("a definition digest").to_string()
}

fn count(phases: &[&str], phase: &str) -> usize {
    phases.iter().filter(|p| **p == phase).count()
}

/// Compare one fixture through both adapters of `mode`.
fn assert_parity(scenario: &str, mode: &str, extra: &[&str], expect_ok: bool) {
    let script = campaign(scenario, mode, false, extra);
    let graph = campaign(scenario, mode, true, extra);
    let context = |what: &str| {
        format!(
            "{scenario} --loop {mode}: {what} differ\n--- script stdout ---\n{}\n--- script stderr \
             ---\n{}\n--- graph stdout ---\n{}\n--- graph stderr ---\n{}",
            script.stdout, script.stderr, graph.stdout, graph.stderr
        )
    };

    // The campaign's outcome is the fixture's, through both adapters.
    assert_eq!(
        script.ok,
        expect_ok,
        "{}",
        context("the script adapter's outcome and the fixture's")
    );
    assert_eq!(graph.ok, script.ok, "{}", context("outcomes"));
    assert_eq!(graph.refusal, script.refusal, "{}", context("refusals"));

    // Ordered operations and prompts: the same agent runs, in the same order,
    // asked exactly the same things.
    assert_eq!(graph.phases, script.phases, "{}", context("ordered phases"));
    assert_eq!(
        graph.prompts.len(),
        script.prompts.len(),
        "{}",
        context("agent run counts")
    );
    for (i, (g, s)) in graph.prompts.iter().zip(&script.prompts).enumerate() {
        assert_eq!(
            g,
            s,
            "{}",
            context(&format!("prompts of agent run {i} ({})", script.phases[i]))
        );
    }
    // The decision agents, counted.
    for phase in ["supervision", "heartbeat"] {
        assert_eq!(
            count(&graph.phases, phase),
            count(&script.phases, phase),
            "{}",
            context(&format!("{phase} invocation counts"))
        );
    }
    assert_eq!(
        graph.session_roles,
        script.session_roles,
        "{}",
        context("session roles in order")
    );

    // Gates and outputs.
    assert_eq!(graph.gate, script.gate, "{}", context("gate outcomes"));
    assert_eq!(graph.plan, script.plan, "{}", context("plans afterwards"));
    assert_eq!(
        graph.artifacts,
        script.artifacts,
        "{}",
        context("campaign artifacts")
    );

    // And the two really were different mechanisms.
    assert!(
        script.runs.is_empty(),
        "the script adapter started a workflow run: {:?}",
        script.runs
    );
    assert!(
        script.operations.is_empty(),
        "the script adapter created operations: {:?}",
        script.operations
    );
    assert_eq!(script.sessions_bound_to_operations, 0);
    let expected_status = if expect_ok { "succeeded" } else { "failed" };
    assert_eq!(
        graph.runs,
        vec![(shipped_digest(mode), expected_status.to_string())],
        "{}",
        context("the graph adapter's workflow run")
    );
    assert_eq!(
        graph.sessions_bound_to_operations,
        graph.session_roles.len(),
        "every agent session of the graph-backed campaign is a session operation of its run: {:?}",
        graph.operations
    );
    assert_eq!(
        graph.operations.iter().filter(|(kind, _)| kind == "session").count(),
        graph.session_roles.len(),
        "{:?}",
        graph.operations
    );
    assert!(
        graph.operations.iter().any(|(kind, _)| kind == "script"),
        "the step script ran as script nodes: {:?}",
        graph.operations
    );
}

#[test]
fn e2e_gw_rigid_smart_behavioral_parity() {
    // This test does not skip: the agent CLI, `ah` and the mock provider are
    // all built or provided by the development environment the `just test-*`
    // targets run in, so their absence is a broken environment to report.
    if let Some(unavailable) = loop_modes_e2e::unavailable_for(AGENT, Seam::SessionEdit) {
        panic!(
            "e2e_gw_rigid_smart_behavioral_parity cannot run: {}",
            unavailable.reason()
        );
    }

    // CONTINUE, then COMPLETE: two iterations, the gate closes M0 on the
    // second; smart asks its Manager once, after the first.
    assert_parity("implement-campaign.yaml", "rigid", &[], true);
    assert_parity("implement-campaign.yaml", "smart", &[], true);
    // A supervisor that never recommends closure: the iteration budget runs
    // out, the milestone stays open and the campaign fails, with the same
    // refusal from both adapters.
    assert_parity(
        "implement-never-closes.yaml",
        "rigid",
        &["--max-retries", "2"],
        false,
    );
}
