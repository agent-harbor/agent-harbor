// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Spawned Manager sessions share their seed's prefix
//! (`specs/Manager-Agent.md` § The seed, § Verifying the cached prefix,
//! method 1, and § Zero-Compaction Rolling Session Restart).
//!
//! Each test keeps a real workspace root repository on disk and builds each
//! spawn as the server hands it to a mechanism
//! (`ah_manager_agent::spawn::ManagerContextSource`): the seed, then the
//! event part with the standing state, the uncommitted work and the event,
//! whose prompt starts with the shared role prompt as an evaluation prompt
//! does. It spawns a fresh **Claude Code** session per event, given that
//! whole prompt. What the
//! tests assert is what the agent actually sent, off the proxy's request
//! log: never the cache-read tokens, which a scenario file supplies itself
//! and which therefore prove nothing about a provider's cache. Only the
//! proxy's live usage feed proves that (method 2).
//!
//! The session is given its seed as its first prompt, the simplest way to
//! make one ("a fresh session given the seed"). The properties checked are
//! the ones every mechanism must produce, whichever is built for an agent
//! (the mechanism is chosen per agent): the agent's own part of the prefix
//! (its system prompt and tools) is the same on every spawn; the seed and
//! the event part in the request are the ones built, byte for byte, the
//! event part without the role prompt the seed holds; a spawn's seed starts with
//! the previous spawn's and differs only by what was appended; uncommitted
//! work travels after the seed and moves into it only when committed; and a
//! rolling restart starts the seed over from the planned baseline. A mechanism that
//! carries the seed another way adds its own cell over the same checks.
//!
//! ## Mocks
//!
//! Only the LLM is scripted (`tests/scenarios/manager-seed/manager_seed.yaml`,
//! the scenario mock every test in this crate uses): it answers each event
//! with a fixed decision naming it. It must be, because these tests assert
//! on the exact bytes the agent sends, which needs a deterministic answer to
//! every turn, and a live provider would also cost money and fail without
//! credentials in CI. The agent binary, the repository and `git` are real.
//!
//! ## Determinism
//!
//! Every spawn asks its own `MANAGER-EVENT-<n>:`, and the scenario routes by
//! it, so no answer depends on arrival order. The agent runs in an empty
//! working directory, not in the workspace repository, so its own
//! per-launch view of a repository (which § The seed leaves open for each
//! agent's launch) does not enter these requests.

use std::path::{Path, PathBuf};
use std::process::Command;

use acp_client_runs_scenario::agent_fork_harness::{
    CLAUDE_MODEL, Captured, ClaudeCli, ForkRun, require_binary,
};
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_config_types::manager::ManagerContextConfig;
use ah_manager_agent::seed::{JournalItem, JournalWindow, Seed, estimate_tokens};
use ah_manager_agent::seed_source::read_seed_source;
use ah_manager_agent::spawn::{ManagerContextSource, ManagerSpawn};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

const ROLE_PROMPT: &str = "You are the Manager. Answer each event with a decision.";
const JOURNAL: &str = ".ah/manager-journal";

/// A window of about four entries, retaining two, so a restart comes within
/// a few spawns.
const RESTART_WINDOW: JournalWindow = JournalWindow {
    window_tokens: 200,
    retain_tokens: 100,
};

/// The workspace root repository the Manager's context lives in.
struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn create(at: &Path) -> Result<Self> {
        std::fs::create_dir_all(at)?;
        let workspace = Self {
            root: at.to_path_buf(),
        };
        workspace.git(&["init", "-q", "-b", "latest"])?;
        workspace.write("AGENTS.md", "Workspace rules.\n")?;
        workspace.write(".ah/manager/escalation.md", "Escalate data loss.\n")?;
        workspace.write(".ah/workspace-index.md", "- agent-harbor: the product\n")?;
        workspace.write(
            &format!("{JOURNAL}/standing-state.org"),
            "* Nothing urgent\n",
        )?;
        workspace.commit("the Manager context")?;
        Ok(workspace)
    }

    fn write(&self, path: &str, text: &str) -> Result<()> {
        let path = self.root.join(path);
        std::fs::create_dir_all(path.parent().context("a parent")?)?;
        std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))
    }

    /// Write journal entry `n`, a few lines as FM-AREQ26 asks.
    fn entry(&self, n: usize) -> Result<String> {
        let path = format!("{JOURNAL}/2026/11/2026-11-13T10-{n:02}-00Z-entry-{n}.org");
        self.write(
            &path,
            &format!("* Entry {n}\n  Session s{n} finished its milestone; next is review.\n"),
        )?;
        Ok(path)
    }

    fn commit(&self, message: &str) -> Result<()> {
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-q", "-m", message])
    }

    fn git(&self, args: &[&str]) -> Result<()> {
        let status = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args([
                "-c",
                "user.name=Manager Test",
                "-c",
                "user.email=manager@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .context("run git")?;
        ensure!(status.success(), "git {args:?} failed");
        Ok(())
    }

    /// Spawn `n` as the server builds it: the standing state is rewritten
    /// first, as a Manager rewrites it in place, and the event's prompt
    /// starts with the shared role prompt, as an evaluation prompt does.
    fn spawn(&self, window: JournalWindow, n: usize) -> Result<ManagerSpawn> {
        self.write(
            &format!("{JOURNAL}/standing-state.org"),
            &format!("* Spawn {n}: nothing urgent\n"),
        )?;
        let source = ManagerContextSource {
            root: self.root.clone(),
            context: ManagerContextConfig::default(),
            role_prompt: ROLE_PROMPT.into(),
            window,
        };
        Ok(source.spawn(&format!(
            "{ROLE_PROMPT}\n\nMANAGER-EVENT-{n}: decide what to do next."
        ))?)
    }
}

/// What one spawn's request carried, split where the cache sees it.
#[derive(Debug)]
struct Sent {
    /// Everything before the seed: the agent's tools and system prompt, and
    /// any content it puts ahead of the prompt, canonically serialised.
    before_seed: Vec<String>,
    /// The seed as the request carries it: from its first heading up to the
    /// standing state.
    seed: String,
    /// The event part after it: the standing state, the uncommitted work
    /// and the event.
    rest: String,
}

/// Spawn a fresh session for event `n` given `spawn`'s whole prompt, and
/// return what its request carried, checked to be `spawn` byte for byte.
async fn spawn(run: &ForkRun, claude: &ClaudeCli, n: usize, spawn: &ManagerSpawn) -> Result<Sent> {
    let marker = format!("MANAGER-EVENT-{n}:");
    let prompt = spawn.prompt();
    let session = uuid::Uuid::new_v4().to_string();
    let answer = claude.turn(&session, true, &prompt).await?;
    ensure!(
        answer.contains(&format!("MANAGER-DECISION-{n}")),
        "spawn {n} answered {answer:?}"
    );
    let captured = run.captured()?;
    let request = captured
        .iter()
        .rev()
        .find(|request| request.text().contains(&marker) && is_turn(request))
        .with_context(|| format!("no captured request carries {marker}"))?;
    let sent = split_at_seed(request)?;
    ensure!(
        sent.seed == spawn.seed.text,
        "spawn {n} sent a seed other than the built one:\n--- sent\n{}\n--- built\n{}",
        sent.seed,
        spawn.seed.text
    );
    ensure!(
        sent.rest == spawn.event_part,
        "spawn {n} sent an event part other than the built one:\n--- sent\n{}\n--- built\n{}",
        sent.rest,
        spawn.event_part
    );
    ensure!(
        sent.rest.starts_with(&format!(
            "# Standing state\n\n* Spawn {n}: nothing urgent\n"
        )),
        "spawn {n}'s event part does not start with its standing state:\n{}",
        sent.rest
    );
    ensure!(
        !sent.rest.contains(ROLE_PROMPT),
        "spawn {n} repeated the role prompt after the seed:\n{}",
        sent.rest
    );
    Ok(sent)
}

/// Whether `request` is a conversation turn on the Manager's model, not a
/// side request the agent makes (a title, a quota probe).
fn is_turn(request: &Captured) -> bool {
    request.body.get("model").and_then(Value::as_str) == Some(CLAUDE_MODEL)
        && request
            .body
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|m| !m.is_empty())
}

/// Split an Anthropic Messages request at the seed's first heading.
fn split_at_seed(request: &Captured) -> Result<Sent> {
    let body = &request.body;
    let canonical = |value: Option<&Value>| value.map(Value::to_string).unwrap_or_default();
    let mut before_seed = vec![canonical(body.get("tools")), canonical(body.get("system"))];
    let first = body.pointer("/messages/0").context("the request has no first message")?;
    ensure!(
        first.get("role").and_then(Value::as_str) == Some("user"),
        "the first message is not the user's: {first}"
    );
    let blocks: Vec<String> = match first.get("content") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| block.to_string())
            })
            .collect(),
        other => anyhow::bail!("unexpected content: {other:?}"),
    };
    for block in blocks {
        let Some(at) = block.find("# Manager role") else {
            before_seed.push(block);
            continue;
        };
        before_seed.push(block[..at].to_string());
        let rest = &block[at..];
        // The last one: the event part follows it, and an entry in the seed
        // may quote the heading.
        let end = rest
            .rfind("# Standing state")
            .context("the seed is not followed by the standing state")?;
        return Ok(Sent {
            before_seed,
            seed: rest[..end].to_string(),
            rest: rest[end..].to_string(),
        });
    }
    anyhow::bail!("no content block carries the seed")
}

async fn start(label: &str) -> Result<(ForkRun, ClaudeCli)> {
    require_binary("claude")?;
    let scenario = acp_client_runs_scenario::workspace_binaries::workspace_root()
        .join("tests/scenarios/manager-seed/manager_seed.yaml");
    let run = ForkRun::start_with(label, HarnessAgent::ClaudeCode, scenario).await?;
    let claude = run.claude_cli()?;
    Ok((run, claude))
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_spawns_share_the_seed_prefix_and_differ_only_by_what_was_appended() -> Result<()> {
    let (run, claude) = start("manager-seed-prefix").await?;
    let workspace = Workspace::create(&run.dir().join("workspace"))?;
    let window = JournalWindow::default();

    // Spawn 1: the context as committed, one entry.
    workspace.entry(1)?;
    workspace.commit("entry 1")?;
    let sent_1 = spawn(&run, &claude, 1, &workspace.spawn(window, 1)?).await?;

    // Spawn 2: an uncommitted entry and an edit to the Workspace Index,
    // which travel after the seed and leave it as spawn 1's.
    workspace.entry(2)?;
    workspace.write(
        ".ah/workspace-index.md",
        "- agent-harbor: the product\n- infra\n",
    )?;
    let sent_2 = spawn(&run, &claude, 2, &workspace.spawn(window, 2)?).await?;
    ensure!(
        sent_2.seed == sent_1.seed,
        "uncommitted work moved the seed"
    );
    let request_2 = sent_2.rest.find("entry-2.org").context("spawn 2 did not carry entry 2")?;
    ensure!(
        sent_2.rest[request_2..].contains("+- infra"),
        "spawn 2 did not carry the uncommitted index edit after entry 2:\n{}",
        sent_2.rest
    );

    // Spawn 3: both committed, so both are in the seed.
    workspace.commit("entry 2, index")?;
    let spawn_3 = workspace.spawn(window, 3)?;
    ensure!(
        !spawn_3.event_part.contains("# Uncommitted Manager context"),
        "committed work stayed uncommitted: {}",
        spawn_3.event_part
    );
    let sent_3 = spawn(&run, &claude, 3, &spawn_3).await?;
    for (n, (earlier, later)) in [(&sent_1, &sent_2), (&sent_2, &sent_3)].into_iter().enumerate() {
        let n = n + 1;
        ensure!(
            later.before_seed == earlier.before_seed,
            "the agent's part of the prefix changed between spawns {} and {}:\n{:#?}\n{:#?}",
            n,
            n + 1,
            earlier.before_seed,
            later.before_seed
        );
        ensure!(
            later.seed.starts_with(&earlier.seed),
            "spawn {}'s seed does not start with spawn {}'s",
            n + 1,
            n
        );
    }
    ensure!(
        sent_3.seed.len() > sent_2.seed.len(),
        "committing appended nothing"
    );
    // What spawn 3 appended: the committed entry, then the index edit.
    let appended = &sent_3.seed[sent_2.seed.len()..];
    let entry_at = appended.find("entry-2.org").context("entry 2 was not appended")?;
    let delta_at = appended
        .find("## [WORKSPACE-INDEX-DELTA] .ah/workspace-index.md")
        .context("the index edit was not appended")?;
    ensure!(
        entry_at < delta_at,
        "the index edit came before the entry:\n{appended}"
    );
    ensure!(
        appended.contains("+- infra"),
        "the index edit carries no diff:\n{appended}"
    );

    // The fixed order, in what the agent sent.
    let mut from = 0;
    for part in [
        "# Manager role",
        "# Manager behavior files\n\n## AGENTS.md",
        "## .ah/manager/escalation.md",
        "# Workspace index\n\n## .ah/workspace-index.md",
        "# Manager journal",
        "entry-1.org",
        "entry-2.org",
        "[WORKSPACE-INDEX-DELTA]",
    ] {
        let at = sent_3.seed[from..]
            .find(part)
            .with_context(|| format!("{part:?} is not where the fixed order puts it"))?;
        from += at + part.len();
    }
    ensure!(
        !sent_3.seed.contains("nothing urgent"),
        "the standing state is in the seed"
    );
    run.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_a_rolling_restart_starts_the_seed_over_from_the_planned_baseline() -> Result<()> {
    let (run, claude) = start("manager-seed-restart").await?;
    let workspace = Workspace::create(&run.dir().join("workspace"))?;
    let window = RESTART_WINDOW;

    let mut previous: Option<(Seed, Sent)> = None;
    let mut restarted_at = None;
    for n in 1..=12 {
        workspace.entry(n)?;
        if n == 2 {
            // An edit the restart will fold into the Workspace Index.
            workspace.write(".ah/workspace-index.md", "- agent-harbor\n- folded\n")?;
        }
        workspace.commit(&format!("entry {n}"))?;
        let built = workspace.spawn(window, n)?;
        let sent = spawn(&run, &claude, n, &built).await?;
        let seed = built.seed;
        if let Some((last_seed, last_sent)) = &previous {
            ensure!(
                sent.before_seed == last_sent.before_seed,
                "the agent's prefix changed at {n}"
            );
            if seed.plan.restarts == last_seed.plan.restarts {
                ensure!(
                    sent.seed.starts_with(&last_sent.seed),
                    "spawn {n} broke the prefix without a restart"
                );
                if restarted_at.is_some() {
                    // A spawn after the restart extends the new prefix.
                    ensure!(
                        sent.seed.len() > last_sent.seed.len(),
                        "spawn {n} appended nothing"
                    );
                    previous = Some((seed, sent));
                    break;
                }
            } else {
                ensure!(
                    !sent.seed.starts_with(&last_sent.seed),
                    "spawn {n} restarted but kept the old prefix"
                );
                check_restart(&workspace, &seed, &sent, n)?;
                restarted_at = Some(n);
            }
        }
        previous = Some((seed, sent));
    }
    let restarted_at = restarted_at.context("twelve entries never crossed the window")?;
    ensure!(
        previous.is_some_and(|(seed, _)| seed.plan.restarts == 1 && restarted_at < 12),
        "the run did not end on a spawn extending the restarted seed (restart at {restarted_at})"
    );
    run.finish().await
}

/// The restarted seed `sent` at spawn `n`: its journal part begins with the
/// planned baseline's entry, the entries before it are gone, and the index
/// edit is folded into part 4.
fn check_restart(workspace: &Workspace, seed: &Seed, sent: &Sent, n: usize) -> Result<()> {
    let source = read_seed_source(
        &workspace.root,
        &ManagerContextConfig::default(),
        ROLE_PROMPT.into(),
    )?;
    let JournalItem::Entry(first_kept) = &source.journal[seed.plan.baseline] else {
        anyhow::bail!("the baseline at {n} is not an entry: {:?}", seed.plan);
    };
    let journal = &sent.seed[sent.seed.find("# Manager journal\n\n").context("no journal")?..];
    ensure!(
        journal.starts_with(&format!("# Manager journal\n\n## {}", first_kept.path)),
        "the journal part at {n} does not begin at the baseline {}:\n{journal}",
        first_kept.path
    );
    ensure!(
        !sent.seed.contains("entry-1.org"),
        "entry 1 stayed after the restart at {n}"
    );
    // The kept entries fit the retain budget, and the entry before them
    // would not have: the oldest entry that fits, measured on what was sent.
    let kept = &journal["# Manager journal\n\n".len()..];
    ensure!(
        estimate_tokens(kept) <= RESTART_WINDOW.retain_tokens,
        "the restart at {n} kept {} tokens",
        estimate_tokens(kept)
    );
    let dropped = source.journal[..seed.plan.baseline]
        .iter()
        .rev()
        .find_map(|item| match item {
            JournalItem::Entry(file) => Some(file),
            JournalItem::Delta(_) => None,
        })
        .context("no entry left at the restart")?;
    let dropped = format!(
        "## {}\n\n{}\n\n",
        dropped.path,
        dropped.text.trim_end_matches('\n')
    );
    ensure!(
        estimate_tokens(&format!("{dropped}{kept}")) > RESTART_WINDOW.retain_tokens,
        "the restart at {n} dropped an entry the retain budget had room for"
    );
    ensure!(
        sent.seed.contains("## .ah/workspace-index.md\n\n- agent-harbor\n- folded\n"),
        "the index edit was not folded at {n}"
    );
    ensure!(
        !sent.seed.contains("[WORKSPACE-INDEX-DELTA]"),
        "a folded delta stayed at {n}"
    );
    Ok(())
}

/// Technique G (`specs/Manager-Agent.md` § G. Proxy prefix normalization),
/// against the scenario mock: Claude Code's first request of a session ends
/// with a `system`-role environment message, which its process fork carries
/// in another form (2.1.322: a plain string instead of a list of text blocks),
/// so the fork's prefix leaves the baseline's first request at that point.
/// The TEST-ONLY normalizer of the proxy
/// (`llm_api_proxy::manager_prefix_norm_poc`) puts the first request's form
/// back, after which the baseline's first request is, part for part, a prefix
/// of the fork's.
///
/// The normalizer is applied to the requests the agent really sent, as the
/// proxy would apply it before forwarding. The mock's answers do not depend on
/// those bytes, so the result is the request the provider would see. Whether
/// the provider then reads its cache is measured live only
/// (`scripts/measure_manager_fork_live.py --normalize`).
///
/// Runs with the crate's TEST-ONLY `manager-feed-poc` feature. The dev
/// shell's Claude Code (2.1.300) has no first-request system message, and the
/// test then checks that G leaves its fork alone; `AH_TEST_CLAUDE` names
/// 2.1.322, the version whose re-encoding G restores.
///
/// @tag e2e
#[cfg(feature = "manager-feed-poc")]
#[tokio::test(flavor = "multi_thread")]
async fn e2e_g_restores_the_first_requests_environment_in_a_claude_fork() -> Result<()> {
    use ah_agents::agent_fork::matrix::compare_fork_prefix;
    use llm_api_proxy::manager_prefix_norm_poc::{CLAUDE_FIRST_REQUEST_SYSTEM, Normalizer};
    let (run, claude) = start("mgr-g-claude").await?;
    let result = async {
        let session = uuid::Uuid::new_v4().to_string();
        let seed = "# Manager seed\n\nJournal entry 1: the build host is healthy.\n\n\
                    MANAGER-EVENT-1: acknowledge the journal.";
        let answer = claude.turn(&session, true, seed).await?;
        ensure!(
            answer.contains("MANAGER-DECISION-1"),
            "baseline answered {answer:?}"
        );
        let question = "MANAGER-EVENT-2: what does the journal say?";
        let fork = claude
            .fork_spec(
                &session,
                acp_client_runs_scenario::agent_fork_harness::PARENT_KEY,
                question,
                None,
            )
            .run()
            .await?;
        ensure!(
            fork.answer.contains("MANAGER-DECISION-2"),
            "fork answered {:?}",
            fork.answer
        );

        let captured = run.captured()?;
        let first = captured
            .iter()
            .find(|request| is_turn(request) && request.text().contains("MANAGER-EVENT-1:"))
            .context("no captured baseline request")?;
        let forked = captured
            .iter()
            .find(|request| is_turn(request) && request.text().contains("MANAGER-EVENT-2:"))
            .context("no captured fork request")?;
        let format = first.format();
        let trailing_system =
            first.body.get("messages").and_then(Value::as_array).map_or(0, |messages| {
                messages
                    .iter()
                    .rev()
                    .take_while(|m| m.get("role").and_then(Value::as_str) == Some("system"))
                    .count()
            });
        let raw = compare_fork_prefix(format, &first.body, &answer, question, &forked.body);
        if trailing_system == 0 {
            // Claude Code before 2.1.322 (the dev shell's 2.1.300) puts its
            // environment in the first user message, which a fork replays
            // unchanged: the prefix already holds and G must change nothing.
            let mut normalizer = Normalizer::default();
            let mut first_body = first.body.clone();
            let mut fork_body = forked.body.clone();
            let recorded = normalizer.normalize(&mut first_body);
            let rewritten = normalizer.normalize(&mut fork_body);
            ensure!(
                raw.parent_prefix_reproduced && !recorded.changed() && !rewritten.changed(),
                "without a first-request system message the fork keeps the prefix and G changes \
                 nothing: {raw:#?} {recorded:?} {rewritten:?}"
            );
            return Ok(());
        }
        ensure!(
            !raw.parent_prefix_reproduced,
            "without G the fork leaves the first request's prefix: {raw:#?}"
        );

        let mut normalizer = Normalizer::default();
        let mut first_body = first.body.clone();
        let mut fork_body = forked.body.clone();
        let recorded = normalizer.normalize(&mut first_body);
        ensure!(recorded.recorded == [CLAUDE_FIRST_REQUEST_SYSTEM] && !recorded.changed());
        let rewritten = normalizer.normalize(&mut fork_body);
        ensure!(
            rewritten.rewrote == [CLAUDE_FIRST_REQUEST_SYSTEM],
            "{rewritten:?}"
        );
        let normalized = compare_fork_prefix(format, &first_body, &answer, question, &fork_body);
        ensure!(
            normalized.parent_prefix_reproduced
                && normalized.carries_parent_response
                && normalized.ends_with_question,
            "with G the baseline's first request is a prefix of the fork's: {normalized:#?}"
        );
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}
