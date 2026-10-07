---
name: agentic-development-with-agent-harbor
description: Drive software development through Agent Harbor's CLI — execute high-level phase workflows (research, spec, plan, implement), fork yourself into cheap isolated workspaces to handle side problems without spending your own context, run agents on other machines for cross-platform work, message them across machines, drive sessions a prompt at a time, and get notified instead of polling. Use when the operator asks to "use agent harbor", "use the ah CLI", "run this through agent harbor", "spawn an AH session", "work in a branch", "implement milestone M<N>", "refine spec", or asks for isolated, parallel, or cross-platform agent work.
---

<!-- cspell:words AHR ahr unentitled -->

## Agentic Development with Agent Harbor

This skill is for **driving Agent Harbor from outside** — you are an agent with
your own tooling, and `ah` is a system you launch work into. If you are yourself
running _inside_ an Agent Harbor session, the in-session capabilities (when to fork
yourself, how to message peer sessions) come from your role's system prompt, not
from here.

Three things are not obvious, and they are the reason to use Agent Harbor rather than
your own subagents. Read these first; the rest is mechanics.

### 1. Isolation is cheap, so stop rationing it

An isolated workspace in Agent Harbor is a copy-on-write filesystem branch, not a
copy of a checkout. The difference is not marginal. Measured against a 288 MiB
working tree: **120 snapshots consumed 4.6 MiB in total** — a mean of about 38 KiB
each — and creating plus destroying the branches for a two-session run took
**649 ms across eight filesystem operations.** A `git worktree` of the same
repository is a full checkout: hundreds of megabytes and seconds, every time.

So concurrency is not something to ration here. Where you would normally run one
subagent and serialize, run several sessions in their own workspaces:

- **Try competing approaches at once** rather than picking one and hoping — two
  implementations of the same change, in two branches, compared when both finish.
- **Give each independent piece of work its own workspace**, so a failure in one
  cannot corrupt another and you need not reason about interference.
- **Keep an experiment away from work you care about.** If a change might ruin a
  workspace, do it in a branch that is cheap to discard.

You can also fork a session you are driving, rather than starting a fresh one, when
you want to explore onward from a point it has already reached:

```sh
ah session moment <session-id>                 # mark the point
ah session branch <session-id> --moment <m> \
  --message "Try the alternative approach instead: …"
```

The fork inherits that session's context, so it needs no re-briefing — which makes
exploring an alternative cheap in context as well as on disk.

### 2. Other machines are available

Agent Harbor can run sessions on other machines the operator has made available —
other architectures, other operating systems. This is what makes cross-platform
work real rather than theoretical: you do not need a Windows machine, you need a
session on one.

```sh
# Everything here is through a server: an executor is another machine, so point
# the commands at the Agent Harbor server that knows about it.
export AH_API_BASE_URL=https://harbor.example          # or pass --api-base-url

ah executor list --json                  # what you may use
ah executor show <id> --json             # OS, architecture, providers, entitlement

# A workspace FOR that executor. --json adds "executor_id" so you can see which
# one it was created for. The target is validated before anything is
# provisioned; the bytes still live on the server (see Current gaps).
ah branch create --executor <id> --from-snapshot <snap> --json

# An agent on it. Three things are load-bearing and were measured, not guessed:
#   * a PROMPT is required -- a remote launch creates a task, and the REST
#     contract rejects an empty one, so the empty-start trick does not apply here;
#   * --no-record, because the recorder is for a human at a terminal: without
#     it you either get "Failed to setup terminal: No such device or address",
#     or -- in a shell where headless recording does start -- a few seconds of
#     recorder startup and terminal escape sequences written after the JSON,
#     which breaks any parser you point at stdout;
#   * --no-sandbox, because a remote launch refuses to create a task whose
#     sandbox policy it cannot forward faithfully.
# With those, it returns in well under a second and prints "session_ids".
ah session new "Summarize the token refresh path." \
  --executor <id> --agent claude --no-record --no-sandbox --json
```

`list` gives you rows you can **match against** rather than read. Every field is a
value or a list of values:

```json
{
  "id": "linux-01",
  "capabilities": {
    "os": "linux",
    "arch": "x86_64",
    "snapshotProviders": ["git", "zfs"],
    "sandboxProfiles": ["devcontainer", "disabled", "local"],
    "entitled": true
  }
}
```

That is the shape when the server knows everything. It usually does not, and
the missing keys are the point rather than a flaw in the example — a real
fleet today answers closer to this, with `arch` and `snapshotProviders`
absent or empty because nothing has told the server otherwise:

```json
{
  "id": "linux-01",
  "os": "linux",
  "arch": "x86_64",
  "capabilities": {
    "os": "linux",
    "snapshotProviders": [],
    "sandboxProfiles": ["disabled", "local"],
    "entitled": true
  }
}
```

Note the two `arch` fields: the top-level one is a display string with a
default in it, and `capabilities.arch` — the one to match on — is **absent**,
because the server holds no record of this machine's architecture. Read
capabilities out of `capabilities`, never out of the row beside it.

Three things about that shape are worth knowing, because they are what make it
safe to select a target automatically:

- **An unknown capability is absent, not `"unknown"`.** If `os` is missing the
  server does not know the platform. Do not treat a missing field as a wildcard;
  `--os linux` deliberately skips those machines rather than hoping.
- **`entitled` is per executor.** An executor can be visible and not usable —
  someone else's laptop, or another organization's machine. When it is `false`,
  `entitlementReason` is one of `no-fleet-entitlement`, `other-organization`,
  `owned-by-another-principal`. Filter with `ah executor list --entitled`.
- **`total` is the fleet, `count` is what matched your filters.** So "nothing
  matched" and "nothing is there" are different answers.

Match capabilities before provisioning — asking for `cow-overlay` from an executor
with no suitable provider fails up front and names the unmet requirement, which
beats discovering it when a session is half-built:

```text
executor 'exec-git-only' cannot satisfy 1 requirement(s) of this request, so
nothing was provisioned:
  - cow-overlay needs one of: snapshot.agentharborfs, snapshot.btrfs,
    snapshot.zfs; this executor advertises: snapshot.git
```

And read discovery output carefully: "no executors exist" and "you are not entitled
to see any" are different answers with opposite remedies. The CLI says which:

```sh
# entitled, and the fleet is empty -> enroll a machine
no executors: this fleet has none enrolled. You are entitled to see them, ...
# not entitled -> ask for access; this tells you NOTHING about the fleet's size
you are not entitled to see this fleet's executors: your role 'billing_admin' ...
```

In `--json` the same distinction is a field: `.entitlement.status` is `entitled`
or `not-entitled`, and the latter carries `missingEntitlement`. Branch on the
field, not on an empty list.

One branch per executor, one session per branch, the same prompt to each, then
compare.

### 3. Choose your level: Phase workflows vs raw sessions

Agent Harbor operates at two distinct abstraction levels:

- **High-level phase workflows (`ah implement`, `ah spec`, `ah plan`, `ah research`)**:
  Autonomous multi-agent campaigns that execute entire lifecycle phases. They
  orchestrate workspace isolation, implementer sessions, multi-lens adversarial
  code reviews, supervisor gating, and authoritative verification gates
  automatically.
- **Raw session primitives (`ah branch create`, `ah session new`, `ah session prompt`)**:
  Low-level interactive building blocks. You manage the filesystem branch, spawn
  individual agent sessions, send prompts turn-by-turn, inspect diffs, and clean
  up.

| Need                                | Reach for                             | Why                                                                                         |
| :---------------------------------- | :------------------------------------ | :------------------------------------------------------------------------------------------ |
| Execute a milestone from a plan     | `ah implement M<N>`                   | Built-in implementer + multi-lens review + supervisor gate + automated milestone completion |
| Draft or refine a specification     | `ah spec new` / `refine`              | Multi-reviewer adversarial external design review to the soundness gate                     |
| Discover product or module features | `ah research new` / `refine`          | Multi-provider query fan-out to the completeness gate                                       |
| Break specs into a milestone plan   | `ah plan new` / `refine`              | Dependency analysis and verification mapping to the coherence gate                          |
| Investigate a bug or explore code   | `ah branch create` + `ah session new` | Fast, lightweight, interactive scratchpad without lifecycle ceremony                        |
| Run an ad-hoc custom experiment     | `ah branch create` + `ah session new` | Total control over prompt turns, file inspection, and cleanup                               |

**Do not hand-roll what phase workflows already automate.** If you are asked to
implement milestone M3 from a plan, run `ah implement M3` rather than creating a
branch, prompting an implementer, prompting a reviewer, and wondering how to close
the milestone. Reach for raw sessions when doing ad-hoc exploratory debugging,
one-off experiments, or custom interactive conversations.

---

## High-level phase workflows

The phase commands `ah research`, `ah spec`, `ah plan`, and `ah implement`
share a uniform lifecycle shape: **`new`** creates the artifact, **`refine`**
drives it to an objective convergence gate, and **`status`** inspects progress.

### 1. `ah research` — Feature discovery and completeness

```sh
# Discover features across online services and local agents into specs/<Project>/features/
ah research new "Build an authenticated multi-tenant billing engine"

# Refine catalog to completeness across independent facet angles (market, technical, competitive, user)
ah research refine --facets market,technical,competitive,user

# Check coverage ledger
ah research status
```

- **Artifacts**: Feature catalog (`specs/<Project>/features/*.org`) + `Feature-Index.org`.
- **Convergence Gate**: Completeness across independent angles.
- **Ledger**: `.feature-discovery/<project>.milestones.org`.

### 2. `ah spec` — Specification drafting and soundness

```sh
# Draft specification suite from scratch or from feature catalog
ah spec new --from-features specs/my-project/features/

# Refine subsystem bundle to convergence with independent reviewer models/personas
ah spec refine billing-core --reviewers chatgpt,gemini

# Inspect refinement ledger and convergence signals
ah spec status
```

- **Artifacts**: Specification documents in `specs/<Project>/*.md` + `Spec-Index.md`.
- **Convergence Gate**: Soundness across independent review lenses (external design review).
- **Ledger**: `.spec-refinement/<project>.milestones.org`.

### 3. `ah plan` — Milestone planning and graph coherence

```sh
# Generate milestone plan from specs and feature catalogs
ah plan new --from-spec specs/billing/ --from-features specs/billing/features/

# Refine plan to the milestone-graph coherence gate
ah plan refine --until-converged

# Inspect coherence status
ah plan status
```

- **Artifacts**: Structured milestone file (`plan.milestones.org` or wiki directory).
- **Convergence Gate**: Milestone graph coherence (dependencies sound, every deliverable covered by a verification command, priorities respected).

### 4. `ah implement` — Autonomous milestone execution

```sh
# Execute all pending milestones in the default plan (plan.milestones.org)
ah implement

# Execute a specific milestone with optional supervisor guidance
ah implement M3 "Focus on non-blocking async sockets and integration tests"

# Execute a milestone range from a specific plan file
ah implement specs/billing.milestones.org M1-M3

# Run with an autonomous supervising agent driving the steps
ah implement --loop=agentic M3
```

- **Execution Cycle**:
  1. _Implementer_: Produces code changes and tests in an isolated branch.
  2. _Multi-Lens Reviewers_: Evaluates changes concurrently across distinct lenses
     (`Security-Reviewer`, `Test-Integrity-Reviewer`, `Architecture-Layering-Reviewer`).
  3. _Supervisor_: Triages findings and either requests rework or advances to gate.
  4. _Milestone Gate_: Invokes `ah review milestone <ID> <FILE>`, running real
     verification test commands and integrity checks before closing the milestone.
- **The Outer-Loop Spectrum (`--loop`)**:
  - `rigid`: Hardcoded implementation → review → supervisor pipeline (deterministic control flow, lowest cost).
  - `smart`: Rigid pipeline augmented with a stateless Manager agent injecting tactical decisions between rounds.
  - `agentic` (default for refine): Autonomous supervising agent drives every step live using `ah` CLI tools and subagents.
  - `program`: Scaffolds a runnable TypeScript project in `.ah/program-authoring/` implementing the AI Development Guide as code, allowing inspection or customization before execution.

---

## The core loop (raw session primitives)

```sh
# 1. A workspace of its own — copy-on-write, discardable, not the live checkout.
#    With --json the id comes back as "branch_id".
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .branch_id)

# 2. An agent in it, with no prompt. The session is live and waiting; the launch
#    prints its coordinates and returns, and --json makes the id a field
#    ("session_id") rather than something to parse out of four lines.
#    --detach says "hand me the coordinates" unconditionally: without it the
#    launch returns only in a shell Agent Harbor marked as an agent's, and in
#    any other shell this line holds your turn until the session ends.
#    --agent names the agent; drop it once `default-agents` is configured.
session=$(ah session new --branch "$branch" --role implementation \
            --agent claude --non-interactive --detach --json | jq -r .session_id)

# 3. Talk to it. As many times as you like.
ah session prompt "$session" "Read the auth crate and summarize the token refresh path."
ah session prompt "$session" "Now write a failing test for the expiry boundary."

# 4. Learn when something happens, without polling.
ah agent monitor --session "$session"
```

`--non-interactive` in step 2 is not "one turn and done" — with no prompt it is
how you say _"no terminal of mine is attached"_. It is the flag that
distinguishes you from a person sitting at the same command, and the session it
produces is a conversation, not a single turn.

`--detach` is there because `--non-interactive` alone is not enough to get your
turn back. The launch returns immediately when it can tell it was started by an
agent, which it reads off the shell Agent Harbor marks when _it_ launches you —
and nothing marks the shell you are reading this in. Measured: without
`--detach`, step 2 in an unmarked shell never printed a session id and still
held the foreground 45 seconds later, which is the hour this skill keeps warning
you about. Pass `--detach` and the shell stops mattering.

Your own subagent tools give you a _function call_: brief it completely, wait, get
prose back. This is a _colleague with a workspace_. If you find yourself composing
one enormous prompt and waiting, you are using your own tools with extra steps.

### Choosing the launching command

| Form                                                                                  | Use when                                                                                                        |
| ------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `ah session new`                                                                      | You do not care which agent, or want the project's choice — resolves it from the `default-agents` configuration |
| `ah claude`, `ah codex`, `ah gemini`, `ah goose`, `ah copilot`, `ah amp`, `ah cursor` | You want a specific agent                                                                                       |

Prefer `ah session new`, which leaves the choice with configuration instead of
hard-coding your preference into a script. `--agent TYPE[@VERSION]` overrides it.

### Why each step is the way it is

**`ah branch create` before anything.** The agent inside a branch cannot damage the
live checkout, and the whole thing is reclaimed when you are done. `--working-copy`
picks the isolation: `cow-overlay` for the costs quoted above where the provider
supports it, `worktree` as the portable fallback.

**Starting with no prompt is the point.** A session started without a prompt is live
and has run no turn — what a person gets by typing `claude` with no arguments. It is
a supported state, not an error. Spawn it, look around, then decide what to say.

**`--role` still configures it.** A session with no prompt is not an unconfigured
one. The role selects a system prompt from Agent Harbor's registry —
`implementation`, `planning`, `research`, `reviewer`, `supervisor`, `auditor`,
configurable under `[prompts.roles.*]`. An unknown role fails and lists the known
ones.

**You get an id; a person gets a TUI.** Run by a person the same command attaches an
interactive terminal. Run by you — `--non-interactive`, no prompt, from a shell
Agent Harbor marked as yours — it prints the session id and returns, leaving your
turn free. Never try to attach a TUI — you cannot read it, and holding the
foreground is how you lose an hour. If you want the coordinates whatever the
shell, pass `--detach`; if you want to block whatever the shell, pass
`--no-detach`.

---

## Driving a session

`ah session prompt` is a conversation: small steps, and look at the result before
the next one.

| Want                  | Command                                             |
| --------------------- | --------------------------------------------------- |
| Say something         | `ah session prompt <id> "…"`                        |
| Current state         | `ah session show <id>`                              |
| What it did, in prose | `ah session report <id>`                            |
| Ordered events        | `ah session timeline <id>`                          |
| Raw output            | `ah session logs <id> --tail 50`                    |
| What it changed       | `ah session diff <id>`                              |
| What it spawned       | `ah session children <id>`                          |
| Fork it               | `ah session branch <id> --moment <m> --message "…"` |
| Mark a fork point     | `ah session moment <id>`                            |
| Interrupt it          | `ah session stop <id>`                              |

Prefer `ah session report` over reading logs: the report is written for a reader,
logs for a debugger. Drop to `logs`, `timeline` or the recording when the report
does not answer your question.

Three commands are named `branch` and they act on three different objects:
`ah session branch` forks a _session_, `ah session branches` lists the forks
already taken from a session (the _branch_ DAG), and `ah branch` manages
_filesystem_ branches. None of them answers "what did this session spawn?" —
that is `ah session children`, which reads the _session_ DAG. Reaching for
`ah session branches` and reading its empty output as "nothing was spawned" is
the mistake these names invite.

### Do not poll

This is the mistake with the highest cost, and instinct pushes you toward it. A
session that is working and one that is wedged look identical from outside: process
alive, output present, workspace mounted. Cheap liveness signals report the absence
of teardown, not the presence of progress — so a dead worker looks exactly like a
busy one, indefinitely.

Arm the monitor and let it tell you:

```sh
ah agent monitor --session "$session"   # streams; exits when the session is terminal
```

It delivers a deliberately narrow set of events — a session finished, a session
stopped progressing, a milestone landed, an issue was confirmed — and nothing else.
The narrowness is the feature: each admitted event changes what you do next. This is
also what makes the fork pattern work; you fork and forget, and the channel brings
it back.

If you do check on a session yourself:

- **Check progress, not presence.** Growth in consumed CPU time is progress. A
  living process is not.
- **A phase finishing is not the run finishing.** A fan-out whose children have all
  returned may still be merging. Read the status of the thing you are reporting on.

### Fan-out

A session can spawn sessions. Ask, rather than assuming a depth of one:

```sh
ah session children "$session" --json
ah session tree "$session" --json
```

A child reports `finished` when its work ends and `reclaimed` once its workspace is
released — the first says the answer is ready, the second says the disk is back.

---

## Seeing what a session actually did

**Recordings.** Every session records its terminal stream to an `.ahr` file. When a
report is unhelpful and logs are thin, the recording has what happened keystroke by
keystroke.

```sh
ah session recording <id>        # locate it
ah agent record --replay <path>  # watch it back
```

**Logs at debug level.** Set the level in the environment before launching, because
the environment is inherited by child processes whereas `--log-level` and
`--log-dir` are not forwarded:

```sh
AH_LOG_LEVEL=debug AH_LOG_DIR=<dir> ah session new --branch "$branch" --json
```

Debug level is where the substrate explains itself: which provider was chosen, how
long each snapshot operation took, which queue a notification went to, why a
recipient could not be resolved. Durations appear as `duration_ms`.

The inheritance stops at the sandbox. A sandboxed agent's processes — the ACP
client and the agent under it, which is the default for `ah session new` —
run with an environment rebuilt from an allowlist, so `AH_LOG_*` does not reach
them and they write no log of their own there. What they print still lands in the
run's **detached log**: `ah session report <id> --artifacts` names it, and when the
run failed, `ah session report <id>` already quotes the first error it recorded.

---

## Cleaning up

Cheap is not free. A branch holds real disk, and nothing releases it on its own.
Neither does a session you started empty: it waits for its next prompt
indefinitely and keeps its branch's workspace in use, so stop it before deleting
the branch (a delete refused because the workspace "is busy" means exactly this).

```sh
ah session stop <session>        # end a conversation you are finished with
ah branch list --json            # what you are holding
ah branch delete <branch>        # release one: worktree, clone or subvolume, by id or --name
```

`ah branch rm <branch>` does the same reclaim behind a `[y/N]` confirmation. From
a shell with no terminal on stdin that prompt is answered with nothing, so an
unconfirmed `rm` removes nothing and exits non-zero; pass `--yes`, or use
`delete`, which needs no confirmation because the branch is already named.

A long campaign that forks freely and never releases accumulates workspaces nobody
will reclaim. Fork without hesitation; clean up on the way out.

---

## Current gaps

`ah executor list` and `ah executor show` exist, so nothing in the flow above
is missing any more. Five narrower limits remain worth knowing, because they
are the shape of the thing rather than a missing command:

- **A remote session is not an empty start, and it is not recorded.** The
  three flags in the core loop above are the difference between a command that
  works and one that does not, and all three were measured by running the
  line: without a prompt the REST contract refuses the task
  ("the REST contract rejects an empty prompt"); without `--no-record` the
  recorder either cannot open a terminal or, where headless recording starts,
  appends terminal escape sequences to your JSON; without `--no-sandbox` the
  launch refuses outright ("refusing to create a task with weaker
  protection"), because it cannot forward a sandbox policy it cannot reproduce
  remotely. If the executor's platform is unknown to the server you get the
  capability gate's refusal first instead -- `sandbox=local needs one of:
  sandbox.local` -- which is the same answer with a better explanation. So the incremental "start empty, then `ah session
prompt`" shape in the core loop is a **local** capability, and a remote
  session takes its work up front.
- **What a remote session's workspace is provisioned _on_ is the executor
  gateway's business.** `--executor` is resolved, capability-gated and carried
  to the server as a placement target, and a hosted deployment with BYO
  executors enabled runs the session on that machine. `ah branch create
--executor` validates the target the same way and refuses an unusable one
  before provisioning, but the branch's bytes are still provisioned by the
  server's own filesystem — remote branch provisioning is not built yet.
- **Only a hosted deployment with BYO executors enabled honours
  `--executor`, and one that does not will not tell you.** The placement
  label is read behind a gate that needs multi-tenant mode with the platform
  and BYO executors on. Anywhere else — including a single-user `ah server
start` or `ah webui`, which is what you get if you stand a server up
  yourself — the target is accepted, validated against the real inventory,
  carried to the server, recorded on the task, and then **ignored**: the
  session runs on the server's own machine with no warning. If you need to
  know where a session actually went, read it back (`runtime` and
  `workspace.mountPath` on `GET /api/v1/sessions/{id}`) rather than trusting
  that the flag was honoured. Tracked in the Agent Harbor repository as
  `issues/2026-10-06-executor-placement-label-is-silently-ignored-outside-hosted-byo-deployments.org`.
- **An empty start needs an agent with an ACP flavour** (`codex`, `claude`,
  `opencode`, `goose`, `grok`), because `ah session prompt` is delivered over
  the ACP session's reverse channel. Asking for one with another agent is
  refused up front and tells you so, rather than handing you a session nothing
  can drive.
- **`--role` reaches the model by one of two routes, and for a session started
  empty it is always the second.** Where the agent's own CLI can carry a system
  prompt, the role travels there at launch. An empty session is driven over ACP
  and the ACP bridge has no such flag, so there the role arrives — once —
  prepended to the first thing you say to it. Either way it arrives, and an
  unknown role name is refused with the known ones listed. The practical
  consequence is small but worth knowing: your first prompt to an empty session
  is longer than you wrote it, and your second is not.
