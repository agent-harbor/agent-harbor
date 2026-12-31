# AH CLI: Automated Code Review (ah review)

[← Back to CLI Overview](README.md)

---

## 22) Review (`ah review`)

```text
ah review <COMMAND> [OPTIONS]

DESCRIPTION
  Review code changes or the current tracked codebase using automated review
  agents. In-place reviews run sequentially by default so reviewers see fixes
  from earlier reviewers in the same working copy. Reviews that use workspace
  isolation run all selected reviewers concurrently by default, because each
  reviewer receives a separately prepared workspace.

COMMANDS
  changes [COMMIT|BRANCH|RANGE]
      Review a git diff, commit, branch, or revision range. When the target is
      omitted, reviews staged changes first, then unstaged changes, then the
      last commit.

  codebase
      Review the current tracked codebase without assuming a diff. Use --path
      and --focus to narrow the inspected subsystem or process.

  merge <RUN_DIR> [--loop rigid|smart|agentic] [--resolution-check <CMD>]
        [--agent <AGENT>] [--model <MODEL>] [--merge-policy manual|on-pass]
        [--push-policy never|on-pass] [--start-head <COMMIT>] [--json]
      Merge every reviewer branch recorded in <RUN_DIR>/parallel-reviewers.json
      onto `ah-review/<run-id>` from the run's recorded base. This is the
      coordinator merge the review loop runs; `--json` prints the outcome as
      one JSON object on the last line of stdout (what the loop reads) instead
      of failing on a conflict. The completion policies apply only when the
      loop passes them, which it does only when every reviewer passed.

  cleanup <RUN_DIR>
      Clean up reviewer workspaces recorded in <RUN_DIR>/parallel-reviewers.json.
      Every reviewer session the manifest names is cancelled through the daemon
      and waited for (bounded) before ANY workspace of the run is released; a
      session that cannot be confirmed stopped keeps every workspace of the run
      and is named, with `ah session cancel <id>` to retry. Also closes tmux
      review windows whose title matches the review run ID (they are only
      `ah session watch` viewers).
      This is normally automatic after a review run reaches its cleanup phase.
      Use it for interrupted or killed review runs, or after a run kept
      workspaces/windows for debugging with --keep-workspaces.

  cleanup-orphans [--root <DIR>] [--dry-run]
      Sweep abandoned reviewer worktrees and branches left behind by previous
      review runs. Walks every direct child of <DIR> (default:
      <repo-root>/target/ah-review/) looking for parallel-reviewers.json
      manifests and runs the same cleanup path as `ah review cleanup` for
      each. After that, scans `git worktree list` for any worktree whose
      branch starts with `ah-review-` and removes it with
      `git worktree remove --force` followed by `git branch -D`. Use this
      after killed or crashed `ah review` runs leave orphans on disk. Do not
      run while a concurrent `ah review` invocation is in progress.

OPTIONS
  --reviewers <LIST>      Comma-separated reviewer types to run (default: all
                           non-conditional reviewers)

                           Available: goal-adherence, test-integrity, security,
                           security-access-control, security-auth,
                           security-execution-boundaries, security-injection,
                           security-secrets, security-lifecycle,
                           dependency-hygiene, architecture, duplication,
                           performance, concurrency, idioms, compatibility,
                           corner-cases, accessibility
  --focus <TEXT>          Free-form review focus instructions. May be repeated.
  --path <PATH>           Constrain the reviewed diff or tracked-file inventory.
                           May be repeated.
  --security              Run the security reviewer.
  --security-suite        Run the full focused security reviewer suite.
  --security-access-control
                          Run the focused authorization/IDOR reviewer.
  --security-auth         Run the focused auth/session security reviewer.
  --security-execution-boundaries
                          Run the focused execution/extension/sandbox boundary
                          reviewer.
  --security-injection    Run the focused injection/unsafe parsing reviewer.
  --security-secrets      Run the focused secrets/data exposure reviewer.
  --security-lifecycle    Run the focused lifecycle/race reviewer.
  --test-integrity        Run the test-integrity reviewer.
  --goal-adherence        Run the goal-adherence reviewer.
  --dependency-hygiene    Run the dependency-hygiene reviewer.
  --architecture          Run the architecture/layering reviewer.
  --duplication           Run the duplication/DRY reviewer.
  --performance           Run the performance reviewer.
  --concurrency           Run the concurrency reviewer.
  --idioms                Run the idioms/conventions reviewer.
  --compatibility         Run the compatibility-policy reviewer.
  --corner-cases          Run the corner-cases reviewer.
  --accessibility         Run the accessibility reviewer.
  --agent <TYPE>          Agent software for reviews (default: claude)
                           Supported direct launchers include claude, codex,
                           copilot, gemini, opencode, qwen, cursor, antigravity, goose, amp,
                           and supported cloud variants. ACP is not supported.
  --model <MODEL>         Model override
  --account <NAME>        Credential account for the selected agent launcher:
                           its name, or the `<agent>:<name>` label
                           `ah accounts list` prints. A label is checked
                           against every reviewer before the review starts.
  --no-sandbox            Disable the launcher sandbox for review agents
  --allow-network <BOOL>  Allow or deny network access in the launcher sandbox
  --web                   Enable web search for agents that support it
  -j, --jobs <N>          Maximum reviewer sessions to run concurrently.
                           Defaults to all selected reviewers when workspace
                           isolation is used, and to 1 for in-place review.
                           Values above the reviewer count are capped. Values
                           above 1 with --working-copy in-place intentionally
                           launch multiple reviewers in the same checkout.
  --loop <MODE>           Where this review's outer loop sits on the
                           rigid-to-dynamic spectrum (Axis A in
                           Long-Horizon-Task-Execution.md): rigid, smart,
                           agentic. Default: smart.

                           `rigid` stops when two reviewers' fixes conflict and
                           hands the conflict to you, leaving the coordinator
                           branch mid-merge and exiting non-zero. `smart`
                           launches an agent at that one decision point with the
                           conflicting files, both sides' reviewer reports and
                           the reviewers' verdicts, verifies the resolution, and
                           lands it; a resolution that fails verification is
                           discarded and the run falls back to `rigid`'s
                           outcome. `agentic` currently behaves as `smart` at
                           this decision point. `program` is refused with a
                           reason: it means the Manager authors the loop it then
                           runs, and the review fan-out has no authoring step.
                           A project that wants a different loop replaces it
                           (see THE LOOP IS AN AH-LIB WORKFLOW).

                           A clean merge launches nothing in any mode: the cost
                           of `smart` is paid only when a conflict happens.

                           `ah review merge <RUN_DIR>` defaults to `rigid`; the
                           review loop passes the run's mode with
                           `ah review merge --loop`.
  --resolution-check <COMMAND>
                          The command that proves a `--loop smart` conflict
                           resolution is safe to land, replacing the derived
                           one. Run with `sh -c` in the coordinator worktree.

                           Without it the check is derived: `cargo check
                           --workspace --all-targets`, then `cargo test -p` for
                           each package that owns a conflicting file. A project
                           where no check can be derived refuses to land a
                           resolution rather than landing an unverified one, and
                           says so. Set this to the project's own fast gate when
                           the derived one is too slow to be worth enabling.
  --merge-policy <POLICY> What to do with the coordinator branch after all
                           reviewers pass. `manual` keeps the current checkout
                           unchanged and prints the merge command for
                           `ah-review/<run-id>` (default). `on-pass`
                           automatically merges a produced coordinator branch
                           back into the invoking branch. Clean reviews with
                           no reviewer branches are a successful no-op.
                           `on-pass` requires an isolated reviewer working
                           copy.
  --push-policy <POLICY>  What to do after a successful automatic review merge.
                           `never` does not push (default). `on-pass` pushes
                           the invoking branch after `--merge-policy on-pass`
                           lands a coordinator branch, and requires the
                           invoking branch to have an upstream configured.
                           Clean reviews with no reviewer branches do not
                           push.
  --multiplexer <TYPE>    Multiplexer for concurrent panes: auto, tmux, zellij,
                           screen, or ah. When omitted for concurrent review,
                           ah auto-detects the active multiplexer environment
                           and falls back to tmux.
  --working-copy <MODE>   Reviewer working copy mode. Defaults to in-place for
                           normal review.
  --fs-snapshots <TYPE>   Snapshot provider for isolated reviewer workspaces.
  --home-isolation <MODE> Controls whether reviewers use an Agent Harbor
                           managed HOME (`isolated`, default) or the caller's
                           existing HOME (`host`). Use `host` when the selected
                           agent must use an existing local login rather than a
                           configured credential account.
  --keep-workspaces       Leave prepared reviewer workspaces and temporary
                           review branches and multiplexer windows behind for
                           debugging. By default, ah review cleans prepared
                           workspaces and closes review windows after reports
                           are archived. Use `ah review cleanup <RUN_DIR>` to
                           remove them later.
  --output-dir <DIR>      Directory for review prompts and JSON outputs
  --prompt-dir <DIR>      Directory for generated reviewer prompts
  --print-prompts         Print generated reviewer prompts before execution
  --dry-run               Generate prompts and command lines without launching
                           review agents
  --detach                Spawn the run and return its coordinates instead of
                           holding the foreground until it finishes. The run's
                           id is a session id: `ah session report <id>` and
                           `ah session show|timeline|files|logs <id>` all take
                           it. The detached run's own stdout and stderr are
                           appended to `<run-dir>/detached-run.log`.
  --no-detach             Hold the foreground until the run finishes, whatever
                           the environment and the configured policy say. Use
                           it from a supervising agent that wants the review's
                           verdict as this command's exit code.
  --shared-context-fork   ☐ Warm a single base exploration session that reads the
                           diff, governing specs, and key source files once, then
                           fork each selected specialist reviewer (`goal-adherence`,
                           `security`, `architecture`, `test-integrity`, …) from
                           that warm session by a fork mechanism that reproduces
                           its prefix (Persistent-Agents.md § How a fork is made;
                           not `--seed-from`, whose first request is a cache
                           write) so every reviewer gets a 100% prompt-cache hit
                           on the shared context (Variant Sweep, `FM-REQ9`).

THE LOOP IS AN AH-LIB WORKFLOW
  `ah review changes` and `ah review codebase` parse and validate their flags,
  decide foreground or detached (below), and hand the run to the workflow
  engine as `ah exec review`, the way `ah implement`, `ah research`, `ah spec`
  and `ah plan` hand theirs over. The router (`ah-lib/workflows/review.ts`)
  picks the loop and hands it the terminal; the loop is
  `ah-lib/loops/review-fan-out.ts`. Everything that makes a review run what it
  is — how many reviewers run at once and in which working copy, when a
  reviewer's report is nudged and how often, collecting every reviewer's
  commits into your repository before anything can destroy them, how the
  coordinator merge settles a conflict (`--loop`) and whether the result lands
  (`--merge-policy`), what is archived and what is kept for you, and the run's
  outcome — is decided there. There is no second implementation of it in Rust
  (`crates/ah-cli/tests/review_is_a_workflow.rs` keeps it that way).

  The run is a daemon-backed workflow task, exactly as `ah implement`'s is,
  and its loop is an orchestration-SDK consumer
  ([Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md)). What the
  dispatcher (`ah review changes|codebase` itself) does, and nothing more:

  - resolves and validates the invocation (reviewers, the subject, the
    launcher, the trust decision for a project loop below), and prints
    `No changes to review.` for an empty change set;
  - registers the run: the run's own session row, one `<run>.<reviewer>`
    child row per reviewer, and its stored report, so the id it prints
    resolves at once and `ah session children <run>` answers with the whole
    fan-out;
  - declares the operator's launcher flags — sandbox and its type, network,
    containers, VMs, starting point, home isolation, accounts, remote
    collect-output files, `--web` — once, as the task's **launch envelope**
    (`CreateTaskRequest.sub_session_launch`). The daemon stores it on the
    task row and applies it to every session of the task — a reviewer's by
    its launch slot, any other session (the conflict resolver, a nudge) with
    the envelope's task-wide flags — and it survives a daemon restart. The
    loop cannot widen it, and a spawn request's own labels cannot either: the
    `ah.launch.*` / `ah.workspace.*` labels are the server's and a request
    naming one is refused. Each reviewer's environment keeps only its own
    agent's credentials; every other provider key or token the daemon
    inherited is removed, as `ah review` always did for the reviewers it
    launched itself;
  - runs the `review` workflow on the daemon, hands the loop a private run
    plan (the reviewers, the subject, the session rows to parent under), and
    follows the progress and verdicts the loop reports back through a private
    channel the reviewers cannot write, into the run's report, its rows and
    its `session.slow` notification;
  - settles the run when the loop exits — every child the loop never reported
    on, then the run itself, then its one `session.finished`.

  The loop does the rest through the SDK and through public commands:

  - every reviewer is a session the daemon launches (`sdk.spawnSession`),
    parented under its `<run>.<reviewer>` row. In place it runs in your
    checkout; otherwise the spawn asks for a workspace of its own
    (`workspace: {workingCopy, fsSnapshots, branch}`) and the daemon provisions
    it through the same `ah branch create` path any task with
    `--working-copy` gets;
  - a schema-gate nudge continues that reviewer's session in the SAME tree
    (`continuesFrom` with `workspace: {sameAs}`);
  - panes are viewers: `ah session watch <session>` per reviewer, and the
    reviewer's console in the foreground is `ah session logs --follow`;
  - the coordinator merge is `ah review merge <run> --json` (whose `--loop
    smart` resolver is itself a session the daemon launches in the coordinator
    worktree), and the teardown is `ah review cleanup <run>`.

  There is no review-specific plumbing command: a former hidden
  `ah review step <op>` surface that prepared workspaces, launched reviewers
  in its own process groups and ran a private recording daemon is gone, and
  the guard refuses it coming back.

  What an operator observes as a result: reviewer sessions are ordinary
  daemon sessions, so they appear in `ah session list` and outlive a
  dispatcher that crashes until they end or are cancelled (an interrupt of
  the dispatcher cancels them through the SDK; `ah review cleanup` cancels any
  still running before it releases their workspaces). A reviewer's account
  credential is projected by its launcher into the daemon's managed agent home,
  exactly as for `ah <agent> --account`, and never into the run directory or
  the reviewed repository. A reviewer's prompt reaches it as the session's
  prompt (an owner-only prompt file when it exceeds 64 KiB) and is no longer
  written into its workspace.

  A project changes how the fan-out behaves, not only what reviewers are told,
  with its own `loops/review-fan-out.mjs` (or `.js`) in an ah-lib overlay. Its
  default export is called with the invocation's arguments and the shipped
  loop's building blocks, and returns the run's exit status:

    // .ah/ah-lib-overlay/loops/review-fan-out.mjs
    export default (argv, loop) =>
      loop.runReviewFanOut(argv, {
        policy: {
          // one reviewer at a time, whatever --working-copy says
          resolveExecution: (...a) => ({
            ...loop.defaultReviewFanOutPolicy.resolveExecution(...a),
            concurrency: 1,
          }),
          // every reviewer conflict is handed to a human
          conflictLoopMode: () => 'rigid',
        },
      });

  The policy hooks are `resolveExecution`, `nudgeBudget`, `conflictLoopMode`
  and `keepWorkspaces`; a project loop may also ignore the shipped loop and
  drive the SDK and the public commands itself. A project loop that runs is announced
  (`Review loop: <path> (project override)`), and one that exports no function
  is refused before anything runs.

  A project loop is code, and it runs on this host outside any sandbox, while
  the repository under review is untrusted input
  ([Configuration.md](../Configuration.md) § "Security-critical keys and the
  monotonic policy floor") — reviewing a branch someone else pushed is what
  this command is for. So a project loop runs only with the operator's say-so:

  - in the overlay named on the command line (`--ah-lib-overlay DIR`), it is
    the operator's own and runs;
  - in an overlay the operator's own configuration names (`[ah-lib]
    overlay-path` in a layer a repository does not write; see
    [Configuration.md § "`[ah-lib]` Section"](../Configuration.md#ah-lib-section)),
    it runs only when `AH_REVIEW_TRUST_PROJECT_LOOP=1` is set. Without that
    the run is refused before anything else happens, naming the file and both
    ways to run it; it is never skipped in silence, which would run the review
    under a policy nobody chose.

  The repository's own `.ah/ah-lib-overlay` is not used unless it is the
  overlay named on the command line (`--ah-lib-overlay .ah/ah-lib-overlay`):
  neither its loop nor its prompts, since the repository under review does not
  choose what its reviewers are told. The run says so on the screen, naming
  the directory and the flag that uses it, and goes on with the overlay the
  operator chose, if any. For the same reason the loop's own
  scripts are never looked up in the reviewed tree: where the engine's other
  workflows prefer `<repo>/ah-lib/dist/…` (so a checkout of Agent Harbor runs
  the loops it just compiled), `ah review` runs the ones from `--ah-lib`, the
  packaged ah-lib, or the checkout the `ah` binary was built from.

  The invocation reaches the loop as one encoded argument, so no flag value —
  a multi-line `--focus`, say — can split the engine's directive line and be
  read as a directive of its own.

  The loop needs Node.js and the compiled ah-lib (`ah-lib/dist`, which
  `just build-loop-driver` produces in a checkout); a packaged installation
  ships both.

FOREGROUND OR DETACHED
  Resolved through the standard chain in
  [Configuration.md](../Configuration.md), highest layer first:
  `--detach` / `--no-detach`, then `AH_DETACH_AGENTS` (truthy detaches, falsy
  forces foreground), then `agents.detach = auto | always | never` in any
  configuration scope. The spelling and the layers are
  [Auto-Daemonization.md](../Auto-Daemonization.md) §"Choosing foreground or
  detached". That section's implementation-gap items 3 and 4 are implemented,
  and the resolver is shared: the flags, the precedence chain and each command's
  `auto` live in `crates/ah-cli/src/common_agent_flags.rs`, and `ah review`
  reaches them like every other launching command rather than keeping a copy.

  `auto`, the default, detaches when `IN_AGENT_SHELL` is set — Agent Harbor
  spawned this shell for an agent, so nobody is holding the foreground — and
  runs in the foreground otherwise.

  Unlike Auto-Daemonization's generic `auto`, `ah review` does **not** detach
  merely because stdout is not a terminal. Its exit code *is* the review
  verdict, and a piped or CI caller relies on that; detaching would silently
  turn that exit code into "the run was started" for callers who never asked.
  `IN_AGENT_SHELL` is the one signal that identifies a caller which has the
  agent notification channel and `ah session report` to read the verdict from
  instead.

  A detached launch prints the run's id, the report command, the child's pid
  and its log, and exits 0 once the child is known to be alive. A child that
  exits before it can start is reported as a failed run — with its log tail in
  the error — rather than as a started one, because a detached run nothing ever
  finishes is worse than a blocking one. Everything else the run owns is
  unchanged: it claims its run directory (so `ah review cleanup` and
  `cleanup-orphans` still refuse to release a live run's workspaces), collects
  reviewer branches, assembles its report, publishes one `session.finished`,
  and tears its workspaces down.

LOOP MODE IS NOT MERGE POLICY
  `--loop` and `--merge-policy` are different decisions and are deliberately
  separate flags.

  `--merge-policy` governs the **landing decision**: whether the coordinator
  branch `ah-review/<run-id>` is merged into the branch you invoked from.
  `--loop` governs **who resolves a conflict between two reviewers** on the way
  to building that coordinator branch. `--merge-policy manual` with `--loop
  smart` is a coherent and useful combination: an agent settles the reviewers'
  disagreement, and you still decide whether the result lands on your branch.

  Conflating the two was the defect that left a passing three-reviewer review
  un-landed on a conflict that
  [Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) expects to
  happen routinely.

HOW A `--loop smart` RESOLUTION IS VERIFIED AND ATTRIBUTED
  Agent Harbor, not the agent, stages and commits the resolution. After the
  resolver stops:

  1. Every conflicting file is checked for leftover conflict markers. A file that
     still holds them refuses the resolution; nothing is staged.
  2. Exactly the conflicting paths are staged, and git is asked again whether any
     unmerged path remains. The resolution may change only the conflicting
     paths: a modified, deleted or untracked file anywhere else in the
     coordinator worktree, or a difference outside those paths between a merge
     the resolver committed itself and the conflicted merge, refuses it. The
     tree step 3 verifies is therefore the tree step 4 commits.
  3. The verification command runs in the coordinator worktree (see
     `--resolution-check`). A non-zero exit refuses the resolution.
  4. Only then is the merge committed, with Agent Harbor's own author and
     committer identity (`Agent Harbor review loop
     <review-loop@agent-harbor.invalid>`), a message naming the mode and the
     files it resolved, and an `Ah-Review-Loop: <mode>` trailer. Each reviewer's
     own commits are the merge's parents and keep their authorship, so `git log`
     distinguishes agent-resolved content from reviewer-authored content.

  A refusal at any step rewinds the coordinator branch to the conflicted merge
  and produces `rigid`'s outcome: preserved reviewer branches, the manual
  resolution instruction, and a non-zero exit. An agent that commits the merge
  itself despite the prompt is not refused for that; its commit passes the same
  steps and is amended to carry Agent Harbor's identity and message.

  The resolver's rendered prompt is written to
  `<run-dir>/conflict-resolution.prompt.md` so a reader can audit what the agent
  was told. The reviewer reports inside it are external content: they quote the
  repository under review, so they are placed beneath the external-content
  banner, indented, and substituted after the prompt has been checked for
  unfilled placeholders — a placeholder appearing in a reviewer's prose is never
  expanded.

  The prompt template is `ah-lib/loops/smart/Review-Merge-Conflict.md` and is
  overridable through `--ah-lib` / `--ah-lib-overlay` like every other prompt.
  The decision to settle a conflict this way is the loop's: it passes its
  conflict mode to `ah review merge --loop`, which runs the resolver only when
  that mode asks for it. The resolver is a session the daemon launches for the
  review's workflow task, through the orchestration SDK, in the coordinator
  worktree (`workspace: {path}`, accepted only for the exact root of a linked
  worktree of the reviewed repository) and with the task's launch envelope — never a
  process `ah review merge` starts itself. Outside a review run's task there is
  no SDK to launch it through, and `--loop smart` is refused.

  The resolved mode is recorded as `loopMode` in
  `<run-dir>/parallel-reviewers.json` and named by `ah session report <run-id>`,
  together with what the loop settled, so an outcome can be attributed to a mode
  after the fact. That is what makes the A/B comparison Axis A exists for
  possible.

SUBMODULE PUBLICATION GUARD
  Reviewers that run in a VM or a devcontainer have private clones of the review
  target's submodules, and those clones disappear with the session. Before the
  coordinator merges reviewer branches, and again before a policy-driven push,
  `ah review` inspects every submodule pointer (gitlink) the candidate commits
  introduce and requires its target commit to exist in that submodule's clone
  and to be reachable from at least one remote-tracking ref there.

  A pointer whose target is missing, local-only, or not verifiable (for example
  an uninitialized submodule) refuses the operation: the coordinator merge is
  refused as a whole before any branch, worktree, or merge commit is created, so
  every reviewer branch stays available for a retry, and `--push-policy on-pass`
  refuses to publish a branch that carries such a pointer. The refusal names the
  submodule, the target commit, the reviewer branch or commit that introduced
  it, and the two ways out: publish the submodule commit and retry, or drop the
  gitlink change so the fix stays inside the superproject. Without the guard a
  merged superproject would point at a submodule commit nobody can fetch, which
  breaks `git submodule update` for every consumer.

PROMPT TEMPLATE AND PROJECT INSTRUCTION RULES
  `ah review` loads its shared harness, role prompts, and optional fragments
  through ah-lib. All review prompt templates are overridable by the global
  `--ah-lib <PATH>` and `--ah-lib-overlay <PATH>` flags, or by config file
  values under `[ah-lib]` (`path` and `overlay-path`).

  Built-in review templates must be project-agnostic. They must not mention
  repository-specific commands, directory names, products, services, or local
  workflow rules. Project-specific review guidance belongs in an ah-lib overlay,
  preferably in `review-agents/fragments/Project-Instructions.md`. A repository
  that keeps one at `.ah/ah-lib-overlay` has it used when the operator names it
  (`--ah-lib-overlay .ah/ah-lib-overlay`, or in their own configuration), as
  described with the project loop above. When that
  fragment exists, `ah review` appends it to each generated reviewer prompt
  after the invocation context and before the reviewer role prompt.

  The generated invocation context includes completion policy fields. Shared
  templates must treat those as coordinator-owned instructions: reviewers still
  confirm findings, apply focused fixes, commit reviewer-workspace changes, and
  write the JSON report. Reviewers must not push. Project fragments may explain
  local branch protection, merge queues, or verification commands, but must not
  override the operator-selected `--merge-policy` or `--push-policy`.

  A project fragment may define local verification commands, environment
  requirements, paths that must be present, and repository process conventions.
  It must not weaken the shared harness requirements: reviewers still need to
  confirm issues, create focused fixes, run automated verification for claimed
  fixes, commit their changes in isolated workspaces, and write the strict JSON
  report.

  WHAT A RUN REPORTS ABOUT ITSELF

  A review run is a session whose id is the run id, and
  `ah session report <RUN_ID>` is the single advertised way to read it
  (Agent-Notification-Channel.md § "The final report"). Four things about a
  review in particular reach that report, and reach `ah session show` from the
  same record:

    * the PHASE the run is in while it is live — reviewers, collection, merge,
      post-completion, archive, disposition — so a reader polling during a
      `--loop smart` conflict resolution is told "reviewers done, resolving
      conflicts" rather than only "running". A run's session and its report
      reach a terminal state only once EVERY phase has resolved, the teardown
      included;
    * which of those phases did not succeed, when the reviewers all passed and
      the run failed anyway. A reviewer that found a defect, fixed it, ran its
      tests and committed honestly reports `pass` even when the nudge that
      reached it could not be delivered, so a run's outcome is the conjunction
      of its reviewers' verdicts AND of its own phases;
    * the RETRIES each reviewer cost against the schema gate's nudge budget
      (`Long-Horizon-Task-Execution.md`, "up to a configured limit"): attempts
      made, nudges delivered, the budget and what is left of it. A reviewer that
      exhausted the budget and a reviewer that was simply slow are otherwise the
      same observation;
    * the run's RESOURCE DISPOSITION — released, kept (`--keep-workspaces`), or
      held, when the teardown could not let a workspace go. A held resource
      leaves the run's session non-terminal on purpose, because the row is the
      only thing that names what a reconciler would have to reach, and the
      report says so rather than leaving it to a `sessions` query.

  A subject checkout that is not a usable Git repository — Git cannot open its
  `.git`, or resolves it to some enclosing repository, or the command runs
  inside a Git directory — is refused before the run exists: before its run
  directory, its session or any reviewer, like any other refused
  configuration. The refusal names the checkout and Git's reason. It is decided
  from the checkout's own `.git` marker, not from `git rev-parse
  --show-toplevel`, which answers with the enclosing repository. Workspace
  preparation likewise checks that each isolated checkout is a working
  repository on its own (Local-Sandboxing-on-Linux.md § "Repository
  boundary") before a reviewer is handed it. Every reviewer stays in the run's
  worker tally whatever ended it: a reviewer's `fail` is reported as that
  reviewer's failure, the peers it cancelled as cancelled, and a reviewer that
  never started as cancelled. None of that is reported as a setup failure or
  as "every worker passed".

EXAMPLES
  # Review current changes
  ah review changes

  # Review last 3 commits with security and test reviewers
  ah review changes HEAD~3..HEAD --reviewers security,test-integrity

  # Review only security across the tracked codebase
  ah review codebase --security

  # Run the focused security reviewer suite
  ah review codebase --security-suite

  # Run the focused security reviewer suite concurrently in isolated workspaces
  ah review codebase \
    --security-suite \
    --working-copy isolated \
    --multiplexer tmux \
    --focus "Authorization-sensitive APIs"

  # Review a focused authorization-sensitive subsystem
  ah review codebase \
    --security \
    --path services/api \
    --focus "Authorization-sensitive APIs: authentication, object ownership, and cross-account isolation"

  # Cap a concurrent isolated review to 3 active reviewer panes
  ah review codebase \
    --security-suite \
    --working-copy isolated \
    --jobs 3 \
    --multiplexer tmux

  # Deliberately run two reviewers in the same checkout
  ah review codebase --security-suite --working-copy in-place --jobs 2

  # Clean up workspaces from an interrupted review run
  ah review cleanup target/ah-review/<RUN_ID>

  # Sweep all abandoned reviewer worktrees and branches under the default root
  ah review cleanup-orphans
  ah review cleanup-orphans --dry-run

  # Inspect generated prompts and launcher commands without running agents
  ah review codebase --security --focus "process execution boundaries" --dry-run --print-prompts
```

`--shared-context-fork` under COMMON REVIEW OPTIONS above names the fork
mechanisms of
[Persistent Agents → How a fork is made](../Persistent-Agents.md#how-a-fork-is-made)
for its cache claim, not `--seed-from`: "Seeding carries knowledge, not the
parent's cache"
([Persistent Agents → Seeding a session](../Persistent-Agents.md#seeding-a-session)),
so a seeded session's first request is a cache write. The same applies to the
option under `ah review milestone` below. Approved 2026-11-29 by the operator
(relayed by fm-mgr; FM2 Spec Changes record 12). Record 12 offered two remedies: name the fork mechanisms for the cache claim,
or drop the claim and keep `--seed-from`. The operator approved the record without
choosing one; this text applies the first, a choice confirmed 2026-11-29 by the
operator (relayed by fm-mgr).

### ah review milestone

```text
ah review milestone <ID> [FILE] [OPTIONS]

DESCRIPTION
  Review a milestone's changes and, on pass, close it. Runs the integrity +
  completion gate — `ah lint` plus the same checks as `ah milestone check`
  (structural integrity, all deliverables `[x]`, verification criteria and
  per-entry specification approval satisfied), i.e. the `ah milestone complete`
  check-then-close logic — and ONLY
  if every gate passes flips the milestone's `:status:` to `completed` and
  records the passed review in the milestone's properties as
  `:review: passed <YYYY-MM-DD> by <who>` (operator decision, 2026-11-24; the
  requirement ledger's `reviewed` stage reads it, Manager-Agent.md FM-REQ42). A
  review of a milestone that is already completed records it too. On any
  failure it exits non-zero, prints the failing gate, and leaves `:status:`
  and `:review:` unchanged. `ah milestone complete` never writes `:review:`.

  This is the single close step for the agentic outer loop: implement (via
  `ah implement <file> <milestone> "<guidance>"`) → review (via
  `ah review milestone <ID>`). The gate lives in one place — `ah review
  milestone` delegates to the same mechanism as `ah milestone complete` — so the
  loop never hand-edits `:status:`.

  Uses the normal layered milestone approval policy, including the explicit
  global `--config` file, and checks the target's per-entry approvals even when
  it is already completed. The approval gate is independent of proposed
  diff-based review-record tracing.

  Auto-discovers the milestone file if FILE is omitted.

OPTIONS
  --run-tests           Rerun the milestone's verification entries at HEAD
                        before closing, as `ah milestone complete --run-tests`
                        does (milestone.md). Every loop passes it (☐).
  --reviewer <WHO>      Who reviewed, as `:review:` records it. Default: the
                        running session's id (`AH_SESSION_ID`), else the
                        operating-system user.

                        NOT IMPLEMENTED: `--diff-base <REV>` (also check the
                        milestone's review record against the diff since REV, the
                        way `ah milestone complete --diff-base` is specified). It
                        is planned (☐): no milestone builds it, and `ah milestone
                        complete` does not accept it either. The binary answers
                        `unexpected argument '--diff-base'`.

                        NOT IMPLEMENTED: `--shared-context-fork` (warm a single
                        base review session that reads the diff, the milestone's
                        Spec Changes / governing specs, and the Key Source Files
                        once, then fork each selected specialist reviewer —
                        `goal-adherence`, `security`, `architecture`,
                        `test-integrity`, … — from that warm session so every
                        reviewer gets a 100% prompt-cache hit on the shared
                        context; Variant Sweep). It is planned (☐) and built by
                        FM11 of `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`
                        together with the same flag of COMMON REVIEW OPTIONS. The
                        binary answers `unexpected argument '--shared-context-fork'`.

EXIT CODES
  0   Review passed; milestone status set to `completed`, `:review:` recorded
  1   Review failed; status left unchanged

EXAMPLES
  ah review milestone M2
  ah review milestone M4 milestones/Adaptive-Execution-Loops.milestones.org
```

The planned `--shared-context-fork` above forks each reviewer by a mechanism of
[Persistent Agents → How a fork is made](../Persistent-Agents.md#how-a-fork-is-made),
not `--seed-from`, as the same flag of COMMON REVIEW OPTIONS does (approved
2026-11-29 by the operator, relayed by fm-mgr; FM2 Spec Changes record 12; the
first of the record's two remedies applies, confirmed 2026-11-29 by the operator,
relayed by fm-mgr, as the note after COMMON REVIEW OPTIONS says).

On pass it also announces the boundary on the agent notification channel: one
`workflow.milestone_landed` into the queue of the session that launched the workflow, with
`ah milestone status <plan>` as its `follow_up`; a refused review publishes nothing (see
[`ah milestone complete`](milestone.md#ah-milestone-complete) and
[Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § "2. Progress from sessions
this agent spawned").

---

[← Back to CLI Overview](README.md)
