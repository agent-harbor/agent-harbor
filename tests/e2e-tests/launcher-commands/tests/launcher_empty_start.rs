// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 at the CLI boundary: a launch that starts **empty** in a branch
//! `ah branch create` already made, and the person-versus-agent split.
//!
//! Three things are under test, and they are three different kinds of claim:
//!
//! 1. `--branch <id>` really attaches — the agent runs **in** the branch's
//!    working copy with the branch context exported, and an unknown branch is
//!    refused by the same resolution `ah branch exec` uses.
//! 2. `--non-interactive` with **no prompt** is accepted. Until M8 it exited
//!    with "The --prompt parameter is required when --non-interactive is
//!    specified", which is what forced an agent caller to decide its whole task
//!    up front.
//! 3. The split is one decision: with `IN_AGENT_SHELL` set the empty start
//!    prints the session id and returns; without it the launch holds the
//!    foreground, which is the interactive path a person gets.
//!
//! ## Determinism
//!
//! No cell here runs a model. Two devices, each chosen for what its cell is
//! about:
//!
//! * the **attachment** cells run a fake `claude` through the production
//!   `AH_CLAUDE_BINARY` override — the same seam
//!   `crates/ah-cli/tests/session_recording_directory_layout.rs` uses — which
//!   answers `--version` and writes its own `$PWD` and `$AH_BRANCH_ID` to a
//!   file. The observable is therefore *where the agent ran*, which is the
//!   whole claim, and the invocation finishes in milliseconds;
//! * the **empty-start** cells read the detached launch's own bookkeeping. The
//!   shared launch registers the session, stores its report and creates the
//!   child's log *before* it spawns anything (M4), so the discriminator exists
//!   whether the child then lived or died — the same property
//!   `launcher_detach.rs` is built on. The child is a real recorded launch and
//!   is reaped from the pid the launch prints.
//!
//! One cell goes further and drives the session it produces:
//! `test_the_documented_empty_start_loop_delivers_a_prompt_to_the_printed_id`
//! runs the documented loop end to end against a scenario-driven ACP agent,
//! because each of the layers the others stop short of was broken in a way only
//! the whole loop showed. The multi-turn behaviour of the reverse channel itself
//! is `test_session_prompt_drives_an_empty_session_with_no_special_case` in
//! `tests/e2e-tests/acp-client-runs-scenario/`, at the layer that owns it.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{private_daemon, resolve_ah_bin};

/// The log the shared detached launch creates for its child's output, before it
/// spawns anything.
const DETACHED_LOG_NAME: &str = "detached-run.log";

/// How long any one invocation here may take. Generous for the recorded
/// empty-start launches, which build a workspace and spawn a recorder, and far
/// below any CI budget.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// The message HEAD printed for an empty non-interactive launch, and the one
/// thing no cell here may see.
const PROMPT_REQUIRED: &str = "The --prompt parameter is required";

/// Every command `define_agent_launcher!` generates, as it is spelled.
///
/// The per-agent launchers are generated from one macro, so `--branch` and
/// `--role` land on all of them or on none — and "all of them" is what the
/// deliverable says ("One change, every per-agent launcher"). Listed here by
/// spelling because this suite does not depend on `ah-cli` and so cannot read
/// the macro's invocation list; the unit cell
/// `test_the_launcher_macro_threads_branch_and_role_for_every_generated_agent`
/// compares its own list against that source, so the two together cannot drift
/// silently.
const GENERATED_LAUNCHERS: &[&str] = &[
    "codex",
    "claude",
    "copilot",
    "gemini",
    "goose",
    "amp",
    "cursor",
    "cursor-gui",
    "cursor-agent",
    "opencode",
    "qwen",
    "grok",
    "antigravity",
    "agy",
];

/// `ah claude --branch <id>` with no prompt and `--non-interactive` yields a
/// live session with an id, and the launch runs **in** that branch.
///
/// Two halves of one deliverable pair, in one fixture because they share a
/// branch:
///
/// * attachment: a prompted launch into the branch records its own working
///   directory and `AH_BRANCH_ID`, and both are the branch's — so the agent ran
///   in the workspace `ah branch create` made rather than provisioning a second
///   one inside it. The negative control is `--branch nope`, refused by the
///   shared branch resolution's own words.
/// * the empty start: the same `--branch` with **no prompt** is accepted, hands
///   back a session id, and that id resolves through `ah session show` with no
///   translation. Fails if an empty start is still rejected, which is HEAD's
///   behaviour and the reason an agent must decide the whole task up front —
///   asserted directly, by looking for the refusal HEAD prints.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_a_non_interactive_launch_may_start_empty_in_an_existing_branch() {
    let fixture = Fixture::new();
    let branch = fixture.create_branch("m8-empty-start");

    // --- the branch is really attached -------------------------------------
    let observed = fixture.root.path().join("agent-cwd.txt");
    let prompted = fixture.ah_in_repo(
        &[
            "claude",
            "--branch",
            &branch.name,
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "a prompted launch, so this cell is about the branch and not the prompt",
        ],
        &[
            ("AH_CLAUDE_BINARY", &fixture.fake_agent(&observed)),
            ("IN_AGENT_SHELL", ""),
        ],
    );
    let recorded = std::fs::read_to_string(&observed).unwrap_or_else(|error| {
        panic!(
            "the fake agent never ran, so nothing was observed about where it ran ({error}):\n{}",
            indent(&combined(&prompted))
        )
    });
    let mut lines = recorded.lines();
    let agent_cwd = lines.next().unwrap_or_default().to_string();
    let agent_branch_id = lines.next().unwrap_or_default().to_string();
    assert_eq!(
        canonical(Path::new(&agent_cwd)),
        canonical(Path::new(&branch.exec_path)),
        "the agent ran in the branch's working copy, not in the source and not in a second \
         workspace built inside it"
    );
    assert_eq!(
        agent_branch_id, branch.id,
        "the branch context reached the agent, which is how the sandbox and the snapshot \
         hooks learn not to prepare a nested workspace"
    );
    assert_ne!(
        canonical(Path::new(&agent_cwd)),
        canonical(&fixture.repo),
        "a cell that cannot tell the branch from the source proves nothing"
    );

    // --- an unknown branch is refused, by the shared resolution ------------
    let unknown = fixture.ah_in_repo(
        &[
            "claude",
            "--branch",
            "there-is-no-such-branch",
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "work",
        ],
        &[("IN_AGENT_SHELL", "")],
    );
    assert!(
        !unknown.status.success(),
        "an unknown branch is refused:\n{}",
        indent(&combined(&unknown))
    );
    assert!(
        combined(&unknown).contains("no branch 'there-is-no-such-branch' on this host"),
        "refused in the shared branch resolution's own words, so `--branch` is that \
         resolution and not a second one:\n{}",
        indent(&combined(&unknown))
    );

    // --- the empty start --------------------------------------------------
    let empty = fixture.detached_empty_start(&["--branch", &branch.name]);
    let printed = combined(&empty.output);
    assert!(
        !printed.contains(PROMPT_REQUIRED),
        "an empty start is a supported state, not an error path; this is the refusal HEAD \
         printed:\n{}",
        indent(&printed)
    );
    assert!(
        empty.output.status.success(),
        "the empty start returned successfully:\n{}",
        indent(&printed)
    );
    let session_id = empty
        .session_id
        .as_deref()
        .unwrap_or_else(|| panic!("the launch printed a session id:\n{}", indent(&printed)));

    // The id is a session id, resolvable with no translation.
    let shown = fixture.ah_in_repo(&["session", "show", session_id], &[]);
    assert!(
        shown.status.success(),
        "`ah session show {session_id}` resolves the printed coordinate:\n{}",
        indent(&combined(&shown))
    );
    assert!(
        combined(&shown).contains(session_id),
        "and answers about that session:\n{}",
        indent(&combined(&shown))
    );
}

/// Every launcher `define_agent_launcher!` generates accepts `--branch` and
/// `--role`.
///
/// Asserted over the generated set rather than one command, because the flags
/// live in the macro and "one change, every per-agent launcher" is the
/// deliverable. Each launcher is probed twice, with a *refusal* as the
/// observable, which is what keeps twenty-eight invocations cheap: a flag that
/// is accepted and then reaches the code that refuses its value has been
/// threaded all the way through, and no agent runs.
///
/// The two probes are ordered deliberately. `--role nonsense` is refused in the
/// launch's own argument validation; `--branch nope` is refused one step later,
/// where the branch is resolved. So the role probe passes a valid branch and
/// the branch probe passes a valid role, and each refusal names the flag it is
/// about — a launcher that silently ignored one of them would answer the other
/// cell's message, or none.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_every_per_agent_launcher_accepts_branch_and_role() {
    let fixture = Fixture::new();
    let branch = fixture.create_branch("m8-flag-parity");
    let mut failures: Vec<String> = Vec::new();

    for launcher in GENERATED_LAUNCHERS {
        // `--role`: an unknown role is refused naming the known roles, which
        // proves the flag parsed AND reached the registry.
        let role = fixture.ah_in_repo(
            &[
                launcher,
                "--branch",
                &branch.name,
                "--role",
                "there-is-no-such-role",
                "--non-interactive",
                "--no-record",
                "--no-sandbox",
                "work",
            ],
            &[("IN_AGENT_SHELL", "")],
        );
        let printed = combined(&role);
        if !printed.contains("unknown --role 'there-is-no-such-role'") || role.status.success() {
            failures.push(format!(
                "`ah {launcher} --role …` did not reach the role registry (exit {:?}):\n{}",
                role.status.code(),
                indent(&printed)
            ));
        } else if !printed.contains("reviewer") {
            failures.push(format!(
                "`ah {launcher} --role …` refused without listing the known roles:\n{}",
                indent(&printed)
            ));
        }

        // `--branch`: an unknown branch is refused naming the branch, which
        // proves the flag parsed AND reached the branch resolution.
        let branch_probe = fixture.ah_in_repo(
            &[
                launcher,
                "--branch",
                "there-is-no-such-branch",
                "--role",
                "reviewer",
                "--non-interactive",
                "--no-record",
                "--no-sandbox",
                "work",
            ],
            &[("IN_AGENT_SHELL", "")],
        );
        let printed = combined(&branch_probe);
        if !printed.contains("no branch 'there-is-no-such-branch' on this host")
            || branch_probe.status.success()
        {
            failures.push(format!(
                "`ah {launcher} --branch …` did not reach the branch resolution (exit {:?}):\n{}",
                branch_probe.status.code(),
                indent(&printed)
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {} per-agent launchers do not carry both flags; the flags belong to the macro, \
         so this is all of them or none:\n\n{}",
        failures.len(),
        GENERATED_LAUNCHERS.len(),
        failures.join("\n\n")
    );

    // And the role is refused FIRST, which is what makes a typo free: both
    // flags are wrong in this invocation, and the role's refusal is the one
    // that comes back. The role is validated among the launch's cheap
    // refusals; the branch is resolved a step later, where resolving it
    // touches the branch catalog's activity clock and exports the branch
    // context into this process. A cell that only asserted "refused" would be
    // indifferent to the order, which a mutation of the early check proved:
    // moving it to the delivery site killed nothing.
    let both_wrong = fixture.ah_in_repo(
        &[
            "claude",
            "--branch",
            "there-is-no-such-branch",
            "--role",
            "there-is-no-such-role",
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "work",
        ],
        &[("IN_AGENT_SHELL", "")],
    );
    let printed = combined(&both_wrong);
    assert!(
        printed.contains("unknown --role 'there-is-no-such-role'"),
        "the role is refused before the branch is resolved, so a typo'd role costs \
         nothing:\n{}",
        indent(&printed)
    );
    assert!(
        !printed.contains("no branch 'there-is-no-such-branch' on this host"),
        "…and nothing past the cheap refusals ran:\n{}",
        indent(&printed)
    );
}

/// With `IN_AGENT_SHELL` set an empty start prints the session id and returns;
/// without it the launch holds the foreground.
///
/// The person-versus-agent split, and the cell that keeps it to **one**
/// decision. The third invocation is the one M4's finding demands: the same
/// command with a **prompt**, in the same agent shell, must still hold the
/// foreground — because Agent Harbor launches agents by invoking these very
/// commands inside an `IN_AGENT_SHELL` shell, and an `ah claude` that detached
/// on that signal alone would detach every reviewer of every review out from
/// under the recorder that owns its lifetime.
///
/// What "a person gets a TUI" is asserted as: the launch does **not** detach —
/// no coordinates, no detached log — and therefore takes the foreground path,
/// which is the interactive one. A fixture with no controlling terminal cannot
/// observe an attached TUI, and claiming to would be the vacuous half of this
/// cell; the decision under test is the detach decision, and that is what is
/// read.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_an_agent_caller_gets_an_id_and_a_person_gets_a_tui() {
    let fixture = Fixture::new();

    // An agent caller.
    let agent = fixture.detached_empty_start(&[]);
    let printed = combined(&agent.output);
    assert!(
        agent.detached,
        "an empty start in an agent shell detaches:\n{}",
        indent(&printed)
    );
    let session_id = agent
        .session_id
        .as_deref()
        .unwrap_or_else(|| panic!("…and prints the session id:\n{}", indent(&printed)));
    assert!(
        printed.contains(&format!("ah session prompt {session_id}")),
        "…with the follow-up that drives it, taking the printed id verbatim:\n{}",
        indent(&printed)
    );
    assert!(
        agent.output.status.success(),
        "…and the process returns:\n{}",
        indent(&printed)
    );

    // A person: no agent shell. The launch does not detach.
    let person = fixture.empty_start_without_an_agent_shell();
    assert!(
        !person.detached,
        "without IN_AGENT_SHELL the launch holds the foreground, which is the interactive \
         path:\n{}",
        indent(&combined(&person.output))
    );
    assert!(
        person.session_id.is_none(),
        "…and prints no coordinates, because it did not detach:\n{}",
        indent(&combined(&person.output))
    );
    assert!(
        !combined(&person.output).contains(PROMPT_REQUIRED),
        "…and is not refused for want of a prompt either; a person starting `claude` bare in \
         a checkout is the shape this whole milestone is named after:\n{}",
        indent(&combined(&person.output))
    );
    // The positive half, so "a person gets a TUI" is measured and not merely
    // the absence of the other branch: the launch reached the interactive TUI
    // session start, and says so on its way to failing against this fixture's
    // deliberately absent ACP bridge.
    assert!(
        combined(&person.output).contains("TUI session"),
        "…and took the interactive path, which is what a person gets:\n{}",
        indent(&combined(&person.output))
    );

    // M4's finding, asserted rather than trusted: a PROMPTED launch in the
    // same agent shell still holds the foreground.
    let observed = fixture.root.path().join("prompted-agent-shell.txt");
    let prompted = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "work that Agent Harbor itself would have sent",
        ],
        &[
            ("IN_AGENT_SHELL", "review"),
            ("AH_CLAUDE_BINARY", &fixture.fake_agent(&observed)),
        ],
    );
    assert!(
        !fixture.any_detached_log(),
        "a prompted `ah claude` in an agent shell must NOT detach, or every reviewer of every \
         review detaches out from under its recorder:\n{}",
        indent(&combined(&prompted))
    );
    assert!(
        observed.is_file(),
        "…and it ran the agent in this process instead:\n{}",
        indent(&combined(&prompted))
    );

    // The same, for the spelling Agent Harbor itself uses. `ah review` builds
    // every reviewer's command line with `--prompt-file`, never a positional
    // prompt, so a launch whose prompt arrives that way must be a PROMPTED
    // launch for the purposes of this decision. Reading it as an empty start
    // would adopt the agent-shell clause for every reviewer of every review —
    // the exact outcome M4's finding exists to prevent — and no other cell
    // here passes `--prompt-file`, which a mutation of that one site proved by
    // killing nothing.
    let prompt_file = fixture.root.path().join("reviewer.prompt.md");
    std::fs::write(&prompt_file, "the reviewer prompt a fan-out writes\n")
        .expect("write the prompt file");
    let observed = fixture.root.path().join("prompt-file-agent-shell.txt");
    let from_a_file = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--prompt-file",
            &prompt_file.to_string_lossy(),
        ],
        &[
            ("IN_AGENT_SHELL", "review"),
            ("AH_CLAUDE_BINARY", &fixture.fake_agent(&observed)),
        ],
    );
    assert!(
        !fixture.any_detached_log(),
        "a `--prompt-file` launch in an agent shell must NOT detach: that is how `ah review` \
         launches every reviewer:\n{}",
        indent(&combined(&from_a_file))
    );
    assert!(
        observed.is_file(),
        "…and it ran the agent in this process:\n{}",
        indent(&combined(&from_a_file))
    );

    // A refused empty start must not look like a launch. In an agent shell the
    // detach decision is taken ABOVE the command body, so a combination that
    // cannot wait for a prompt has to be refused before it — otherwise the
    // caller is handed coordinates for a session that will never be
    // addressable, and finds out an hour later. Mutating the launcher's own
    // refusal killed nothing until this assertion existed, because the same
    // rule is also enforced deeper down, where it is too late to matter.
    let refused = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-monitoring",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ],
        &[("IN_AGENT_SHELL", "launcher-empty-start")],
    );
    let printed = combined(&refused);
    assert!(
        !refused.status.success(),
        "a refused empty start exits non-zero:\n{}",
        indent(&printed)
    );
    assert!(
        printed.contains("--no-monitoring"),
        "…naming the flag that cannot wait:\n{}",
        indent(&printed)
    );
    assert!(
        !printed.lines().any(|line| line.starts_with("session ")),
        "…and prints NO coordinates, because coordinates for an unaddressable session are \
         worse than a refusal:\n{}",
        indent(&printed)
    );
    assert!(
        !fixture.any_detached_log(),
        "…and nothing was detached:\n{}",
        indent(&printed)
    );

    // And the same for the refusal whose input is the ENVIRONMENT rather than a
    // flag. The unit cell passes `remote: true` into the rule directly, which
    // pins the rule and says nothing about the reader; mutating the reader to
    // `false` killed nothing, because every other invocation in this suite
    // removes `AH_API_BASE_URL` on purpose. Here one invocation puts it back.
    let remote = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ],
        &[
            ("IN_AGENT_SHELL", "launcher-empty-start"),
            ("AH_API_BASE_URL", "http://127.0.0.1:1"),
        ],
    );
    let printed = combined(&remote);
    assert!(
        !remote.status.success(),
        "an empty start against a REST base URL is refused:\n{}",
        indent(&printed)
    );
    assert!(
        printed.contains("REST base URL"),
        "…in the empty start's own vocabulary, so the caller knows which flag to drop:\n{}",
        indent(&printed)
    );
    assert!(
        !printed.lines().any(|line| line.starts_with("session ")),
        "…and with no coordinates for a session the server was never asked to make:\n{}",
        indent(&printed)
    );
}

/// A **recorded** launch re-execs an argv its own command can parse, for a
/// one-word subcommand and for a two-word one.
///
/// Not in the plan's list, and the cell that makes `ah session new` a tested
/// command rather than a documented one: it is the only one here that drives
/// the recorded path, which is the default and the one that re-execs this
/// process's own argv with `--no-record` inserted.
///
/// The observable is positive and decisive — the fake agent writes a file — so
/// a re-exec clap refuses fails here by that file's absence rather than by a
/// message. Two shapes, each wrong under a different off-by-one:
///
/// * `ah session new` is two argv words, so `--no-record` at a hard-coded
///   position 1 yields `ah session --no-record new …`, which clap refuses on
///   the `session` subcommand;
/// * `ah claude --model <M>` is one word, so `--no-record` at position 2 lands
///   **between the flag and its value**. That is the same shape as the filed
///   `ah --config <path> claude` defect, and it is why the depth is each
///   command's own rather than a constant.
///
/// Mutating either call site's value killed nothing before this cell existed:
/// every other invocation in this suite passes `--no-record`, or has no second
/// argv element to be wrong about.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_a_recorded_launch_re_execs_an_argv_its_own_command_can_parse() {
    let fixture = Fixture::new();

    // Two words: `ah session new`. Prompted, so this cell is about the argv and
    // not about the empty start, and `--agent` because `ah session new` takes
    // its agent from a `default-agents` this fixture deliberately does not set.
    let session_new = fixture.root.path().join("session-new-ran.txt");
    let output = fixture.ah_in_repo(
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "a prompted launch through the recorded path",
        ],
        &[
            ("AH_CLAUDE_BINARY", &fixture.fake_agent(&session_new)),
            ("IN_AGENT_SHELL", ""),
        ],
    );
    assert!(
        session_new.is_file(),
        "`ah session new` re-exec'd an argv it could parse and reached the agent:\n{}",
        indent(&combined(&output))
    );
    assert!(
        !combined(&output).contains("unexpected argument '--no-record'"),
        "…and did not hand `--no-record` to the wrong subcommand:\n{}",
        indent(&combined(&output))
    );

    // One word, with a flag whose value must not be separated from it.
    let claude = fixture.root.path().join("claude-ran.txt");
    let output = fixture.ah_in_repo(
        &[
            "claude",
            "--model",
            "a-model-the-fake-agent-ignores",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "a prompted launch through the recorded path",
        ],
        &[
            ("AH_CLAUDE_BINARY", &fixture.fake_agent(&claude)),
            ("IN_AGENT_SHELL", ""),
        ],
    );
    assert!(
        claude.is_file(),
        "`ah claude --model <M>` re-exec'd an argv it could parse, with the flag and its \
         value still together:\n{}",
        indent(&combined(&output))
    );
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A branch `ah branch create` made, as its JSON reports it.
struct CreatedBranch {
    id: String,
    name: String,
    exec_path: String,
}

/// One empty-start invocation and what it produced.
struct EmptyStart {
    output: Output,
    detached: bool,
    session_id: Option<String>,
}

/// A repository, an isolated `AH_HOME`, and a detached-runs directory per
/// invocation.
/// The loop `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md` teaches,
/// end to end through the real binary: a branch, an **empty** detached session
/// in it, and `ah session prompt <the printed id>` delivering a turn.
///
/// Every step of it was broken
/// (issue `2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on`, fixed in `842444bfe7`),
/// and each failure hid the next, so the cell asserts them in the order a caller
/// meets them:
///
/// 1. the printed id is **the** session — the recorder adopted it rather than
///    minting a second id the caller was never told about;
/// 2. that session is recorded in the branch's working copy, with the branch's
///    provider, not as `in_place` on the checkout it was launched from
///    (issue `2026-10-07-session-show-reports-the-live-checkout-for-a-branch-session`, fixed in `842444bfe7`);
/// 3. a prompt to it is `delivered` — the session's ACP client registered as a
///    prompt subscriber (an empty start is not one turn), the daemon's
///    `task_manager_sock` accepted that registration instead of refusing
///    anything but a recorder, and the session was not swept to `stopped` by a
///    daemon the launch itself started.
///
/// `delivered` is the operation state set when the ACP client acknowledges the
/// turn it dispatched to the agent, so it is the agent receiving the prompt and
/// not merely the server queueing it.
///
/// ## The agent is a scenario-driven stand-in
///
/// `claude-code-acp` resolves through `PATH` to the workspace's `mock-agent`,
/// which speaks real ACP. Justified: no model can be run deterministically in a
/// test, and what is under test is every Agent Harbor hop **between** the caller
/// and the agent — launcher, recorder, ACP client, daemon, delivery — all of
/// which run for real. `--no-sandbox` keeps the cell independent of the host's
/// user-namespace and `slirp4netns` support; the sandbox forwards the same two
/// variables the subscriber needs (`AH_TASK_MANAGER_SOCKET`, `AH_SESSION_ID`),
/// which `crates/ah-cli/src/agent/start.rs` pins.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_the_documented_empty_start_loop_delivers_a_prompt_to_the_printed_id() {
    let fixture = Fixture::new();
    let branch = fixture.create_branch("driven-empty-start");
    let path = fixture.mock_acp_bridge();
    let path = path.to_string_lossy().into_owned();

    let launched = fixture.ah_in_repo(
        &[
            "session",
            "new",
            "--branch",
            &branch.id,
            "--role",
            "implementation",
            "--agent",
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--detach",
        ],
        &[("PATH", &path)],
    );
    let printed = combined(&launched);
    assert!(
        launched.status.success(),
        "the empty start detaches and returns:\n{}",
        indent(&printed)
    );
    let session_id = printed
        .lines()
        .find_map(|line| line.strip_prefix("session "))
        .map(|id| id.trim().to_string())
        .unwrap_or_else(|| panic!("the launch prints its session id:\n{}", indent(&printed)));
    let child = detached_pid(&printed);

    // The ACP client registers its subscriber once the agent has started, which
    // is after the launch returned. Until then a prompt is refused as
    // `structured_prompt_unavailable` — a terminal rejection that does not block
    // the next attempt — so the caller's honest move is to retry.
    let deadline = Instant::now() + Duration::from_secs(90);
    let (prompt, response) = loop {
        let prompt = fixture.ah_in_repo(
            &[
                "--json",
                "session",
                "prompt",
                &session_id,
                "Edit greet.py so greet() returns Hello, <name>!",
            ],
            &[],
        );
        let response = serde_json::from_slice::<serde_json::Value>(&prompt.stdout).ok();
        let delivered =
            response.as_ref().is_some_and(|value| value["deliveryState"] == "delivered");
        if delivered || Instant::now() >= deadline {
            break (prompt, response);
        }
        std::thread::sleep(Duration::from_secs(2));
    };

    let shown = fixture.ah_in_repo(&["--json", "session", "show", &session_id], &[]);
    let listed = fixture.ah_in_repo(&["--json", "session", "list"], &[]);

    // Release what the launch started before asserting, so a failure does not
    // leave an agent or a daemon behind.
    if let Some(pid) = child {
        reap(pid);
    }
    fixture.stop_daemon();

    assert!(
        prompt.status.success(),
        "a prompt to the printed id is delivered, not refused:\n{}",
        indent(&combined(&prompt))
    );
    assert_eq!(
        response.as_ref().map(|value| value["deliveryState"].clone()),
        Some(serde_json::json!("delivered")),
        "…and reaches the agent:\n{}",
        indent(&combined(&prompt))
    );

    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap_or_else(|error| {
        panic!(
            "`ah session show --json` ({error}):\n{}",
            indent(&combined(&shown))
        )
    });
    assert_eq!(
        canonical(Path::new(
            shown["workspace"]["mountPath"].as_str().unwrap_or_default()
        )),
        canonical(Path::new(&branch.exec_path)),
        "the session records the branch's working copy, not the checkout: {shown}"
    );
    assert_eq!(
        shown["workspace"]["snapshotProvider"], "git",
        "…with the branch's provider rather than `in_place`: {shown}"
    );

    let listed: serde_json::Value =
        serde_json::from_slice(&listed.stdout).unwrap_or_else(|error| {
            panic!(
                "`ah session list --json` ({error}):\n{}",
                indent(&combined(&listed))
            )
        });
    let rows = listed
        .get("items")
        .or_else(|| listed.get("sessions"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![session_id.as_str()],
        "one launch is one session, and it is the printed one — not a second id minted by the \
         recorder: {listed}"
    );
}

/// A detached launch whose agent cannot start says **why** in the report a
/// reader is sent to, and in `ah session show`.
///
/// The ACP bridge here is the fixture's `no_acp_bridge`, which exits at once,
/// so the run fails inside its own child. Before, `ah session report` said
/// "failed after 4s" and pointed at a `--detail` that read "(no worker left an
/// account)", while the cause existed only in the detached run's log — whose
/// path the finished report had also dropped from its artifacts
/// (issue `2026-10-07-a-detached-runs-failure-reason-is-only-in-its-log`, fixed in `2466217bd8`).
///
/// What is asserted about the reason is that it is **the run's own error**, not
/// its outer wrapper's: a detached launch is a recorder process around the
/// launch that failed, and the recorder's own error is only that the process it
/// recorded exited non-zero. The first failure recorded wins, so the report
/// carries the inner cause.
///
/// The verdict is `interrupted`, not `failed`: the ACP bridge started and then
/// exited non-zero, which the operator decisions of 2026-11-12 read as a crash
/// (`specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 2). An `interrupted` session keeps its
/// failure reason, so the report and `ah session show` still carry it, and the
/// concise report's next line states it as the end of an execution that can be
/// resumed, not as "it failed" (`SessionReport::next_action`). It used to say
/// "nothing beyond the exit status was recorded" and leave the reason to the
/// log.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_a_failed_detached_launch_reports_its_own_failure_reason() {
    let fixture = Fixture::new();
    let path = fixture.no_acp_bridge();
    let launched = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ],
        &[
            ("IN_AGENT_SHELL", "launcher-empty-start"),
            ("PATH", &path.to_string_lossy()),
        ],
    );
    let printed = combined(&launched);
    let session_id = printed
        .lines()
        .find_map(|line| line.strip_prefix("session "))
        .map(|id| id.trim().to_string())
        .unwrap_or_else(|| panic!("the launch prints its session id:\n{}", indent(&printed)));

    // The child fails on its own; wait for the report to say it has finished.
    let deadline = Instant::now() + Duration::from_secs(90);
    let report = loop {
        let report = fixture.ah_in_repo(&["--json", "session", "report", &session_id], &[]);
        let parsed = serde_json::from_slice::<serde_json::Value>(&report.stdout).ok();
        let finished = parsed.as_ref().is_some_and(|value| value["state"] == "finished");
        if finished || Instant::now() >= deadline {
            break parsed.unwrap_or_else(|| {
                panic!(
                    "`ah session report --json`:\n{}",
                    indent(&combined(&report))
                )
            });
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    let text = fixture.ah_in_repo(&["session", "report", &session_id], &[]);
    let shown = fixture.ah_in_repo(&["session", "show", &session_id], &[]);
    if let Some(pid) = detached_pid(&printed) {
        reap(pid);
    }
    fixture.stop_daemon();

    assert_eq!(report["state"], "finished", "the run finished: {report}");
    // Decision 2 of 2026-11-12 (see the doc comment): a non-zero exit with no
    // signal and no stop is `interrupted`.
    assert_eq!(
        report["outcome"], "interrupted",
        "…and was interrupted by its agent's non-zero exit: {report}"
    );
    let failure = report["failure"]
        .as_str()
        .unwrap_or_else(|| panic!("the report records why the run ended: {report}"));
    assert!(
        !failure.trim().is_empty() && !failure.starts_with("Process exited with non-zero status"),
        "the reason is the launch's own error, not its recorder's \"the process exited\": \
         {failure:?}"
    );
    let text = combined(&text);
    assert!(
        text.contains(&format!("claude {session_id} interrupted"))
            && text.contains("next: it was interrupted and can be resumed; ")
            && text.contains(&format!("{failure:?}"))
            && text.contains(&format!(
                "ah session report {session_id} --artifacts has the run's full log"
            ))
            && !text.contains("nothing beyond the exit status")
            && !text.contains("--detail"),
        "the concise report leads with the verdict, states the recorded reason as an \
         interruption rather than a failure, and sends the reader to the run's log instead of \
         a --detail with nothing in it:\n{}",
        indent(&text)
    );
    let artifacts = report["artifacts"].as_array().cloned().unwrap_or_default();
    assert!(
        artifacts.iter().any(|artifact| artifact["label"] == "detached log"),
        "the finished report keeps the run's log as an artifact: {report}"
    );
    assert!(
        combined(&shown).contains(&format!("Failure:   {failure}")),
        "`ah session show` says why as well:\n{}",
        indent(&combined(&shown))
    );
}

/// `ah session stop` stops the process tree of a session launched from the CLI,
/// and the session stays `stopped`.
///
/// Such a session is owned by its launch's detached child, not by the daemon
/// that receives the stop, so `stop` used to mark the row and leave the
/// launcher, the recorder, the ACP client and the agent all running
/// (issue `2026-10-07-session-stop-leaves-a-cli-launched-sessions-processes-running`, fixed in `2466217bd8`).
/// The agent here is the scenario-driven stand-in, which stays alive waiting for
/// a prompt — so a tree that survives the stop is observable, rather than one
/// that would have exited anyway.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_session_stop_ends_a_cli_launched_sessions_process_tree() {
    let fixture = Fixture::new();
    let path = fixture.mock_acp_bridge();
    let launched = fixture.ah_in_repo(
        &[
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ],
        &[
            ("IN_AGENT_SHELL", "launcher-empty-start"),
            ("PATH", &path.to_string_lossy()),
        ],
    );
    let printed = combined(&launched);
    let session_id = printed
        .lines()
        .find_map(|line| line.strip_prefix("session "))
        .map(|id| id.trim().to_string())
        .unwrap_or_else(|| panic!("the launch prints its session id:\n{}", indent(&printed)));
    let leader = detached_pid(&printed)
        .unwrap_or_else(|| panic!("the launch reports its detached pid:\n{}", indent(&printed)));

    // Let the tree come up: the agent registers once it is running.
    std::thread::sleep(Duration::from_secs(5));
    let group_alive = |pgid: u32| {
        // SAFETY: signal 0 only probes the process group.
        unsafe { libc::kill(-(pgid as libc::pid_t), 0) == 0 }
    };
    assert!(group_alive(leader), "premise: the launch's tree is running");

    let stopped = fixture.ah_in_repo(&["session", "stop", &session_id], &[]);

    let deadline = Instant::now() + Duration::from_secs(30);
    while group_alive(leader) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let survived = group_alive(leader);
    // Settling happens as the tree exits; give it a moment before reading.
    std::thread::sleep(Duration::from_secs(2));
    let shown = fixture.ah_in_repo(&["--json", "session", "show", &session_id], &[]);
    if survived {
        // SAFETY: cleanup of this cell's own launch.
        unsafe {
            libc::kill(-(leader as libc::pid_t), libc::SIGKILL);
        }
    }
    fixture.stop_daemon();

    assert!(
        stopped.status.success(),
        "`ah session stop` succeeds:\n{}",
        indent(&combined(&stopped))
    );
    assert!(
        !survived,
        "`ah session stop` ends the session's process tree (group {leader}) instead of only \
         marking its row"
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap_or_else(|error| {
        panic!(
            "`ah session show --json` ({error}):\n{}",
            indent(&combined(&shown))
        )
    });
    assert_eq!(
        shown["status"], "stopped",
        "the session stays `stopped`: the tree it stopped must not settle it as `failed`: {shown}"
    );
}

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    database: PathBuf,
    /// This fixture's own socket directory, so a daemon it observes is its own.
    socket_dir: PathBuf,
    /// A fresh detached-runs directory per invocation, so one invocation's log
    /// cannot be read as another's — the defect a fixture-wide directory has,
    /// and the reason `launcher_detach.rs` does the same.
    detached_runs: std::cell::RefCell<PathBuf>,
    invocations: std::cell::Cell<usize>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "the subject\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        let database = ah_home.join("daemon.sqlite");
        let socket_dir = root.path().join("sockets");
        std::fs::create_dir_all(&socket_dir).expect("create the socket dir");
        let detached_runs = std::cell::RefCell::new(root.path().join("detached-runs-0"));
        Self {
            root,
            repo,
            ah_home,
            database,
            socket_dir,
            detached_runs,
            invocations: std::cell::Cell::new(0),
        }
    }

    /// `ah <argv>` in the fixture repository, with this fixture's isolation.
    ///
    /// An `extra_env` value of `""` **removes** the variable, which is how a
    /// cell says "no agent shell" without depending on the ambient one.
    fn ah_in_repo(&self, argv: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let index = self.invocations.get();
        self.invocations.set(index + 1);
        let detached_runs = self.root.path().join(format!("detached-runs-{index}"));
        *self.detached_runs.borrow_mut() = detached_runs.clone();

        let mut invocation = Command::new(resolve_ah_bin());
        invocation
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            // The daemon this fixture's `ah session show` may observe has to be
            // THIS fixture's. Without these, the local-daemon resolution finds
            // whichever daemon is already listening at the default location —
            // another test binary's, with another database — and answers 404 for
            // a session this fixture really did register. Measured: the cell
            // passed alone and failed beside `launcher_detach`, which is the
            // same package.
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("control.sock"))
            .env("AH_SOCKET_DIR", &self.socket_dir)
            .env("AH_DETACHED_RUNS_DIR", &detached_runs)
            // The Git worktree `ah branch create --working-copy worktree`
            // materializes goes under `<AH_CACHE_HOME>/ah/git-worktrees`
            // (`crates/ah-fs-snapshots/src/git.rs`), so it lies in this
            // fixture's directory and goes with it, on every exit path, together
            // with the repository that registers it. Without it the worktree
            // landed in the run's shared `XDG_CACHE_HOME`, which
            // `scripts/check-real-git-worktrees.sh` fails the run for.
            .env("AH_CACHE_HOME", self.root.path().join("ah-cache"))
            // No managed layer from the host (`/etc/agent-harbor/users/…`), so
            // a host whose file declares a server does not have this
            // fixture's `ah` and daemon dial it
            // (`private_daemon::no_managed_config` says why the file must not
            // exist).
            .env(
                private_daemon::MANAGED_CONFIG_ENV,
                private_daemon::absent_managed_config(&self.ah_home),
            )
            // A credential for the fake `claude`, which makes no model
            // request. These are `--non-interactive` launches, and
            // `ClaudeAgent` refuses one before it spawns the agent when it
            // finds no Claude authentication (`crates/ah-agents/src/claude.rs`,
            // "Authentication preflight"), so without it the attachment
            // cells observe nothing. The placeholder is what the other
            // launcher fixtures give a fake `claude` (`launcher_basic.rs`,
            // `launcher_foreground_report.rs`).
            .env("ANTHROPIC_API_KEY", "placeholder-not-a-key")
            // And never the developer's own: on macOS that preflight falls
            // back to the login Keychain's `Claude Code-credentials` item,
            // which a fresh HOME does not isolate. Until 2026-11-18 the
            // attachment cells passed on a Mac with a Claude login only
            // because they read it, and failed on Linux, which has no such
            // fallback.
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            // The daemon logs inside AH_HOME, never in a caller's log override.
            .env_remove("AH_LOG_FILE")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            // A REST target would make every launch here a remote task
            // creation, which an empty start refuses by design.
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .args(argv);
        for (key, value) in extra_env {
            if value.is_empty() {
                invocation.env_remove(key);
            } else {
                invocation.env(key, value);
            }
        }
        run_within_budget(invocation)
    }

    /// `ah branch create --name <name> --working-copy worktree --json`.
    ///
    /// `worktree` rather than `cow-overlay`: the portable mode, which needs no
    /// ZFS/Btrfs dataset and no mount namespace, so the cell is about
    /// attachment rather than about the host's filesystem.
    fn create_branch(&self, name: &str) -> CreatedBranch {
        let output = self.ah_in_repo(
            &[
                "branch",
                "create",
                "--name",
                name,
                "--working-copy",
                "worktree",
                "--json",
            ],
            &[],
        );
        assert!(
            output.status.success(),
            "`ah branch create` is the command the launcher attaches to:\n{}",
            indent(&combined(&output))
        );
        let payload = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .find(|value| value.get("branch_id").is_some())
            .unwrap_or_else(|| {
                panic!(
                    "`ah branch create --json` prints the branch:\n{}",
                    indent(&combined(&output))
                )
            });
        CreatedBranch {
            id: payload["branch_id"].as_str().expect("branch_id").to_string(),
            name: name.to_string(),
            exec_path: payload["exec_path"].as_str().expect("exec_path").to_string(),
        }
    }

    /// A `PATH` whose `claude-code-acp` exits at once.
    ///
    /// An empty start is an **ACP** launch, because the reverse prompt channel
    /// `ah session prompt` is delivered over is the ACP session's. The bridge
    /// binary is resolved by name through `PATH`, so this is where a cell says
    /// "no model runs here". It is a *fixture* property and not a product one:
    /// without it the foreground case starts a real agent and waits for a human
    /// for ever, which is the correct behaviour and an unusable test.
    ///
    /// Deliberately **not** `AH_CLAUDE_BINARY`: that override names the `claude`
    /// CLI, and an ACP launch does not run it.
    fn no_acp_bridge(&self) -> std::ffi::OsString {
        let bin = self.root.path().join("no-acp-bridge");
        let shim = bin.join("claude-code-acp");
        if !shim.is_file() {
            std::fs::create_dir_all(&bin).expect("create the shim dir");
            std::fs::write(
                &shim,
                "#!/bin/sh\necho 'no ACP bridge in this fixture' >&2\nexit 1\n",
            )
            .expect("write the ACP shim");
            let mut permissions = std::fs::metadata(&shim).expect("stat").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&shim, permissions).expect("chmod");
        }
        let ambient = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = bin.into_os_string();
        joined.push(":");
        joined.push(ambient);
        joined
    }

    /// A `PATH` whose `claude-code-acp` is the workspace's `mock-agent`, driven
    /// by a scenario that waits for one prompt and answers it.
    ///
    /// The stand-in is justified in
    /// `test_the_documented_empty_start_loop_delivers_a_prompt_to_the_printed_id`.
    /// A missing `mock-agent` fails the cell rather than skipping it: silently
    /// passing without having driven anything is the outcome this cell exists
    /// to rule out.
    fn mock_acp_bridge(&self) -> std::ffi::OsString {
        let mock = ah_test_paths::find_executable("mock-agent").unwrap_or_else(|| {
            panic!(
                "this cell drives a real ACP session through the workspace's `mock-agent`; \
                 build it first (`cargo build -p mock-agent`)"
            )
        });
        let scenario = self.root.path().join("answer-one-prompt.yaml");
        std::fs::write(
            &scenario,
            "name: answer_one_prompt\n\
             timeline:\n\
             \x20 - userInputs:\n\
             \x20     - relativeTime: 0\n\
             \x20       input: 'Edit greet.py so greet() returns Hello, <name>!'\n\
             \x20 - llmResponse:\n\
             \x20     - assistant:\n\
             \x20         - content: Done\n\
             \x20           relativeTime: 10\n",
        )
        .expect("write the scenario");
        let bin = self.root.path().join("mock-acp-bridge");
        std::fs::create_dir_all(&bin).expect("create the shim dir");
        let shim = bin.join("claude-code-acp");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nexec {} --scenario {} \"$@\"\n",
                shell_quote(&mock.to_string_lossy()),
                shell_quote(&scenario.to_string_lossy())
            ),
        )
        .expect("write the ACP shim");
        let mut permissions = std::fs::metadata(&shim).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&shim, permissions).expect("chmod");
        let ambient = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = bin.into_os_string();
        joined.push(":");
        joined.push(ambient);
        joined
    }

    /// A `claude` that answers `--version` and records where it ran.
    ///
    /// The production `AH_CLAUDE_BINARY` override, which is how Agent Harbor
    /// resolves the Claude CLI (`ah_core::agent_binary`). `--version` has to
    /// answer plausibly or the agent is dropped from the catalog before it is
    /// ever launched.
    fn fake_agent(&self, observed: &Path) -> String {
        let bin = self.root.path().join("fake-bin");
        std::fs::create_dir_all(&bin).expect("create the fake bin dir");
        let script = bin.join(format!(
            "claude-{}",
            observed.file_name().expect("a name").to_string_lossy()
        ));
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 printf '%s\\n%s\\n' \"$PWD\" \"$AH_BRANCH_ID\" > {}\n\
                 exit 0\n",
                shell_quote(&observed.to_string_lossy())
            ),
        )
        .expect("write the fake agent");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        script.to_string_lossy().into_owned()
    }

    /// One empty start in an agent shell: `--non-interactive`, no prompt.
    ///
    /// Deliberately **recorded** (no `--no-record`), because that is the
    /// supported shape — the recorder is what allocates the task-manager socket
    /// the session will later wait on. The child is a real launch that fails on
    /// its own inside this fixture and is reaped from the pid the launch prints;
    /// nothing asserted here depends on how it ends, because the launcher
    /// registers the session, stores its report and creates the child's log
    /// before it spawns anything.
    fn detached_empty_start(&self, extra: &[&str]) -> EmptyStart {
        let mut argv = vec!["claude", "--non-interactive", "--no-sandbox"];
        if !extra.contains(&"--branch") {
            // Without a branch the launch provisions its own workspace; keep it
            // in place so the cell is about the prompt and not the provider.
            argv.extend(["--working-copy", "in-place"]);
        }
        argv.extend(extra.iter().copied());
        let path = self.no_acp_bridge();
        let output = self.ah_in_repo(
            &argv,
            &[
                ("IN_AGENT_SHELL", "launcher-empty-start"),
                ("PATH", &path.to_string_lossy()),
            ],
        );
        self.observe(output)
    }

    /// The same empty start with **no** agent shell.
    fn empty_start_without_an_agent_shell(&self) -> EmptyStart {
        let path = self.no_acp_bridge();
        let output = self.ah_in_repo(
            &[
                "claude",
                "--non-interactive",
                "--no-sandbox",
                "--working-copy",
                "in-place",
            ],
            &[("IN_AGENT_SHELL", ""), ("PATH", &path.to_string_lossy())],
        );
        self.observe(output)
    }

    /// Read the launch's own bookkeeping, and reap any child it left.
    fn observe(&self, output: Output) -> EmptyStart {
        let printed = combined(&output);
        let session_id = printed
            .lines()
            .find_map(|line| line.strip_prefix("session "))
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        let detached = self.any_detached_log();
        if let Some(pid) = detached_pid(&printed) {
            reap(pid);
        }
        EmptyStart {
            output,
            detached,
            session_id,
        }
    }

    /// Whether any detached run under this fixture wrote its child's log.
    ///
    /// The uniform discriminator every detach cell in this repository uses: the
    /// shared launch creates it for the child's output before it spawns
    /// anything, so the observation is not a race.
    /// Only the **most recent** invocation's directory is read: a fixture-wide
    /// one would report the agent-caller case's log for the person case that
    /// ran after it, which is the false positive this cell exists to rule out.
    fn any_detached_log(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(self.detached_runs.borrow().as_path()) else {
            return false;
        };
        entries.flatten().any(|entry| entry.path().join(DETACHED_LOG_NAME).is_file())
    }

    /// Stop the local daemon this fixture's launches started, by the pid it
    /// published in the fixture's own pid file. (`ah` has no `daemon stop`;
    /// the command these cells used to run was refused, and the daemon leaked.)
    fn stop_daemon(&self) {
        private_daemon::stop_private_daemon(&self.ah_home);
    }
}

impl Drop for Fixture {
    /// A failing cell leaves no daemon behind either.
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The pid a detached launch reported, if it reported one.
fn detached_pid(printed: &str) -> Option<u32> {
    printed
        .lines()
        .find_map(|line| line.strip_prefix("detached: pid "))
        .and_then(|rest| rest.split(',').next())
        .and_then(|pid| pid.trim().parse().ok())
}

/// Stop a detached child, if it is still running.
fn reap(pid: u32) {
    // SAFETY: a signal to one pid; a dead pid is a no-op the caller ignores.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        // SAFETY: signal 0 only probes.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run `invocation`, killing its whole process group if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + INVOCATION_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
