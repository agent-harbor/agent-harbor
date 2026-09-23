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

  cleanup <RUN_DIR>
      Clean up reviewer workspaces recorded in <RUN_DIR>/parallel-reviewers.json.
      Also closes tmux review windows whose title matches the review run ID.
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
  --account <NAME>        Credential account for the selected agent launcher
  --no-sandbox            Disable the launcher sandbox for review agents
  --allow-network <BOOL>  Allow or deny network access in the launcher sandbox
  --web                   Enable web search for agents that support it
  -j, --jobs <N>          Maximum reviewer sessions to run concurrently.
                           Defaults to all selected reviewers when workspace
                           isolation is used, and to 1 for in-place review.
                           Values above the reviewer count are capped. Values
                           above 1 with --working-copy in-place intentionally
                           launch multiple reviewers in the same checkout.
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
  preferably in `review-agents/fragments/Project-Instructions.md`. When that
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

### ah review milestone

```text
ah review milestone <ID> [FILE] [OPTIONS]

DESCRIPTION
  Review a milestone's changes and, on pass, close it. Runs the integrity +
  completion gate — `ah lint` plus the same checks as `ah milestone check`
  (structural integrity, all deliverables `[x]`, verification criteria
  satisfied), i.e. the `ah milestone complete` check-then-close logic — and ONLY
  if every gate passes flips the milestone's `:status:` to `completed`. On any
  failure it exits non-zero, prints the failing gate, and leaves `:status:`
  unchanged.

  This is the single close step for the agentic outer loop: implement (via
  `ah implement <file> <milestone> "<guidance>"`) → review (via
  `ah review milestone <ID>`). The gate lives in one place — `ah review
  milestone` delegates to the same mechanism as `ah milestone complete` — so the
  loop never hand-edits `:status:`.

  Auto-discovers the milestone file if FILE is omitted.

OPTIONS
  --run-tests           Also run referenced tests before closing.

EXIT CODES
  0   Review passed; milestone status set to `completed`
  1   Review failed; status left unchanged

EXAMPLES
  ah review milestone M2
  ah review milestone M4 milestones/Adaptive-Execution-Loops.milestones.org
```

---

[← Back to CLI Overview](README.md)
