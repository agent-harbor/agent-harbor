# AH CLI: AI Ask, Research, Spec, and Implementation Workflows

[← Back to CLI Overview](README.md)

---

## 9a) AI Ask & Research (`ah bundle`, `ah ask`, `ah research`, `ah spec`, `ah plan`, `ah implement`)

Top-level commands for querying AI services and driving phase-oriented workflows from the CLI. These are user-facing commands (as opposed to `ah agent ask-expert` which is pipeline-oriented). See [Long-Horizon-Task-Execution.md SS Phase-Oriented CLI Commands](../Long-Horizon-Task-Execution.md#phase-oriented-cli-commands) for how these commands map to execution phases.

**Uniform command shape.** The phase commands `ah research`, `ah spec`, and `ah plan`
share one shape and one knob vocabulary: **`new`** creates the artifact (a rigid/quick
pass), **`refine`** drives an existing artifact to its convergence gate (a first-class
agentic campaign), and `consolidate` / `status` support them. All expose the same knobs —
`--loop {rigid|smart|agentic|program}`, `--until-converged` (default) / `--rounds N`,
`--auto-answer`, the `--deep-research|--deep-think|--instant` modality, reviewers/facets,
and the standard workspace-isolation flags. The **only** legitimate difference between them
is the artifact and its convergence criterion: features → completeness, spec → soundness,
plan → milestone-graph coherence, and (for `ah implement`) code → milestone completion.
`ah task`/`ah implement` share the same `--loop` spectrum and `--auto-answer` boundary.

### ah bundle

```text
ah bundle [OPTIONS] <NAME>
ah bundle --list

SYNOPSIS
  ah bundle commercial-model
  ah bundle commercial-model --out-dir .cache/bundles/
  ah bundle webui --stdout | ah ask "Review this"
  ah bundle --list

DESCRIPTION
  Produce a named context bundle: pack the files declared in the
  [bundles.<name>] config (its `primer` then its `include` set) into a single
  review/context artifact. Bundles are the first-class, config-driven successor
  to the ad-hoc `repomix-*` Justfile targets, and are consumed by
  `ah ask --attach-bundle`, `ah research --attach-bundle`, and `ah spec refine`
  (one bundle per subsystem). The packer backend (repomix or equivalent) is an
  implementation detail; the named bundle is the contract.

  Patterns are relative to the repository of Configuration.md § "Repository
  discovery": `--repo` when given, otherwise the nearest version-control root
  at or above the working directory, never the working directory itself. A
  `--repo` that does not exist is reported as "repository not found". A
  bundle whose `include` or `primer` pattern matches no file is refused, as
  Spec-Writing.md requires: the command exits non-zero naming every such
  pattern, per bundle, and writes nothing. A glob NAME is all-or-nothing:
  every selected bundle is checked before any is packed, so one bad bundle
  leaves no output for the others. `ah ask --attach-bundle` and
  `ah research --attach-bundle` pack exactly as `ah bundle --stdout` does,
  with the same repository and the same refusal.

ARGUMENTS
  NAME                  Bundle name defined under [bundles.<name>] in config

OPTIONS
  --list                List configured bundles (name, include globs, size) and exit
  --out <FILE>          Write the packed bundle to FILE
  --out-dir <DIR>       Write to DIR/<name>.<ext> (default: repo bundle cache dir,
                        <repo>/.ah/bundles/)
  --stdout              Emit the packed bundle to stdout instead of a file
  --format <FMT>        Output style: markdown (default) | xml (overrides config)
  --max-tokens <N>      Single-submission budget (overrides config); warn + split above

CONFIGURATION
  [bundles.commercial-model]
  include    = ["specs/Billing*.md", "crates/ah-billing/**"]
  primer     = ["specs/Glossary.md", "specs/Architecture-Map.md"]
  max-tokens = 120000
```

```bash
# Pack a named bundle into the cache dir
ah bundle commercial-model

# Attach a bundle to a question (equivalent to piping ah bundle --stdout)
ah ask --attach-bundle commercial-model "Review the seat-charge model for contradictions"

# List available bundles
ah bundle --list
```

A proposed amendment adds a provenance header to every pack, splits a bundle
over its budget into parts, caps the primer's share of the budget and adds
sizes to `--list`:
[Planned Changes: Bundle Provenance, Splitting, Primer Cap and Sized Listing](#planned-changes-bundle-provenance-splitting-primer-cap-and-sized-listing)
(Proposed, not approved).

### ah ask

```text
ah ask [OPTIONS] [QUESTION]

SYNOPSIS
  ah ask "What is Rust?"
  ah ask --service claude "Explain monads"
  ah ask --all "Compare Rust and Go"
  ah ask --prompt-file question.md
  cat brief.md | ah ask

DESCRIPTION
  Ask AI a question and get a quick answer. Queries browser-automated chat
  services (ChatGPT, Claude, Gemini, Grok) or local agent CLIs. Supports
  multi-provider fan-out, thinking level control, and JSON output.

  Question input (precedence order, first match wins):
    1. Positional argument: ah ask "What is Rust?"
    2. --prompt-file <FILE>: for longer prepared questions
    3. Stdin (piped): auto-detected when stdin is not a TTY

  Default selection: picks the first service in the configured preference
  list that has an authenticated browser profile.

  Answer format: the answer (stdout, `-o`, and `content` in `--json`) is the
  service's reply as GitHub-flavoured Markdown, keeping headings, lists,
  tables, code fences and formulas (as TeX, once). For ChatGPT it is what
  ChatGPT's own Copy action produces for the answer turn, falling back to a
  conversion of the rendered answer when that action is unavailable;
  citation chips for attached files are omitted and web citations are kept
  as links. With `--session` / `--continue-session`, only the answer to the
  new question is returned, never the conversation's previous answer, and the
  command waits (bounded) for the conversation's composer to become usable
  instead of failing while the thread is still rendering.

  `ah ask` can also trigger the managed login-acquisition workflow.
  `--allow-login` permits selecting a browser-backed service even when its
  profile is not already authenticated. On Linux, if a selected browser service
  fails with an authentication error during the query, AH runs one re-auth
  pass: verify current status, survey installed browsers, attempt a best-effort
  session import into the managed profile, and if that fails closed, surface
  interactive login either on the local desktop or through WebUI
  `/remote-view`, then retry the query once. On macOS M8, the same flow now
  covers status, survey, and best-effort import, but interactive login
  surfacing still waits for M9.

ARGUMENTS
  QUESTION              The question to ask (optional if using --prompt-file or stdin)

OPTIONS
  --service <SERVICE>        Use specific service (chatgpt, claude, gemini, grok)
  --all                      Fan out to ALL online chat services with profiles
  --with-agents              Also query local agents with active credentials
  --only-agents              Only query local agents (no browser services)
  --include <SERVICES>       Restrict to named services/agents (comma-separated)
  --exclude <SERVICES>       Skip named services/agents (comma-separated)
  --allow-login              Allow selecting services without authenticated
                             profiles; on Linux this may surface the managed
                             interactive-login flow, and on macOS M8 it enables
                             survey + best-effort import before failing closed
  --model <MODEL>            Request specific model (service-dependent)
  --attach-bundle <NAMES>    Attach one or more named context bundles (see
                             `ah bundle` and Configuration.md `[bundles.*]`) as
                             question context. Comma-separated; repeatable.
  --browser-profile <NAME>   Browser profile for auth
  --timeout <SECONDS>        Per-service timeout (default: 120)
  --stream                   Enable streaming output
  --no-stream                Disable streaming output
  --json                     JSON output mode

  Research mode:
  --deep-research            Deep research mode (formerly `ah research` behavior).
                             Enables deep_research, longer timeout (600s), auto-selects
                             services that support deep research, and supports batch
                             file output. Adds all output flags from the old ah research
                             command: -o, --output-dir, --topic, --filename-template.

  Thinking level flags (mutually exclusive):
  --instant                  Fast response, no extended thinking (default)
  --think                    Enable thinking / reasoning mode
  --xthink                   Extra thinking: higher reasoning budget
  --deep-think               Maximum reasoning depth

CONFIGURATION
  [ask]
  service-preference = ["chatgpt", "claude", "gemini", "grok"]
  agent-preference = ["claude", "codex", "grok", "copilot", "cursor", "gemini", "amp"]
  timeout = 120
  stream = true
  thinking-level = "instant"
  allow-login = false
```

```bash
# Quick question
ah ask "What is Rust?"

# Use Claude with thinking
ah ask --service claude --think "Prove sqrt(2) is irrational"

# Fan out to all services, JSON output
ah ask --all --json "What is the meaning of life?"

# Pipe from file
cat brief.md | ah ask --service chatgpt

# Deep research (replaces old ah research behavior)
ah ask --deep-research "Latest advances in quantum error correction"

# Deep research with batch output
ah ask --deep-research --all --topic "quantum-ec" --output-dir ./research/
```

### ah research (feature-discovery lifecycle)

`ah research` mirrors `ah spec`: **discovery** is a rigid fan-out, **completeness
refinement** is a first-class agentic campaign. Completeness is the research
analogue of soundness, so refinement follows the same doctrine — see
[Spec-Writing.md §Specification Refinement Methodology](../Spec-Writing.md#specification-refinement-methodology)
and [Long-Horizon-Task-Execution.md Phase 3](../Long-Horizon-Task-Execution.md#phase-3-coherence--completeness-refinement).
It reuses the `ah implement --loop` runtime, named [bundles](#ah-bundle),
and the standard workspace isolation modes (isolation-agnostic — worktree
optional).

```text
ah research new [OPTIONS] <DESCRIPTION>        # rigid — broad multi-facet fan-out
ah research refine [OPTIONS] [<facet-glob>]    # agentic (default) — to the convergence gate
ah research consolidate [OPTIONS] [<glob>]     # smart — dedup/merge/split, resolve contradictions
ah research status                             # render the coverage ledger

SYNOPSIS
  ah research "Build me a clone of product P"        # shortcut for `ah research new`
  ah research refine --facets market,technical,competitive,user
  ah research status

DESCRIPTION
  new          Broad feature discovery (rigid): fan research queries across
               facets and services into a feature catalog of small org-mode
               files (ah-lib/specs/Feature-Catalog.md format) + Feature-Index.org.
               EVERY provider's answer is consolidated into the catalog, not
               just the first: the union of the features found, each carrying
               `:reported_by:`. Cross-provider contradictions and any provider
               that failed are recorded in Feature-Index.org's "Discovery
               Sweep" section, so a three-of-four sweep says which one is
               missing. Defaults to deep-research modality. (Old deep-research
               behavior moved to `ah ask --deep-research`.)
  refine       Drive the catalog to the convergence gate (completeness is the
               research convergence criterion; agentic by default): bundle ->
               >=2 independent isolated facet angles -> completeness critic ->
               apply -> consolidate -> gate. Resumable via a durable coverage
               ledger. Each angle runs in a chosen modality
               (deep-research | deep-think | plain ask).
  consolidate  Dedup/merge/split features and resolve contradictions only.
  status       Render coverage signals from the ledger.

ARGUMENTS
  DESCRIPTION           Project description (new)
  facet-glob            Select facet angles by name (refine/consolidate)

OPTIONS (new)
  --output-dir <DIR>    Feature catalog dir (default: specs/<Project>/features/)
  --service <SERVICE>   Use specific service for research queries
  --all                 Fan out to all online services (default)
  --include <SERVICES>  Restrict to named services (comma-separated)
  --exclude <SERVICES>  Skip named services (comma-separated)
  --deep-research       Deep-research modality (default for new)
  --detach / --no-detach     Start the round in a detached child and print its
                             coordinates, or hold the foreground. The flags, the
                             layers and the `IN_AGENT_SHELL`-only `auto` are
                             `ah implement`'s, resolved by the one helper every
                             launching command shares
                             ([Auto-Daemonization.md](../Auto-Daemonization.md)
                             §"Choosing foreground or detached"). Listed here
                             rather than under SHARED because the `refine` /
                             `consolidate` lifecycle subcommands do not have
                             them yet; the bare form takes them, because bare
                             is `new`.

OPTIONS (refine / consolidate)
  --facets <SPEC>       Independent angles (market,technical,competitive,user
                        and/or personas). Default >=2 distinct; a single-facet
                        completeness claim is refused (correlated blind spots).
  --with-agents / --only-agents  Add / route to local agents (fed the same
                        prompt, told to use web research) as angles
  --deep-research | --deep-think | --instant  Query modality per angle
                        (default: deep-think — it matches the proven manual review flow, and
                        deep research is much slower). Orthogonal to angle identity.
  --attach-bundle <NAMES>   Attach named context bundles as query context
  --loop <MODE>         agentic (default) | rigid (weaker deterministic fallback)
  --until-converged     Run to the convergence (completeness) gate (default)
  --rounds <N>          Cap the number of rounds instead
  --sandbox / --working-copy  Standard workspace isolation (see `ah implement`)
  --delivery <commit|no-commit|branch|pr>  Per-round checkpoint policy; the
                        campaign vocabulary, identical to `ah spec refine`'s
  --delivery-branch-suffix <SUFFIX>  Disambiguate concurrent branch campaigns

SHARED
  --task-executor <ENGINE>  native | agent-harbor (ah) | manager-harness (mh).
                        Default: agent-harbor (so --auto-answer defaults to `all`).
  --auto-answer <CATEGORIES>  Categories AH may answer automatically.

OUTPUT FILES
  specs/<Project>/features/*.org       Individual feature files
  specs/<Project>/Feature-Index.org    Dependency graph summary +
                                              discovery-sweep record (which
                                              providers answered, which did
                                              not and why, what they disputed)
  .feature-discovery/<project>.milestones.org Durable coverage ledger, milestone-file format (refine)

CONFIGURATION
  [research]
  service-preference = ["chatgpt", "gemini", "claude", "grok"]
  timeout = 600
  output-dir = "specs/"
```

```bash
# Discover features for a project idea (shortcut for `ah research new`)
ah research "Build me a clone of product P with features X, Y, Z"

# Drive the catalog to completeness with independent facet angles
ah research refine --facets market,technical,competitive,user

# Inspect coverage signals
ah research status

# For deep research (old ah research behavior), use:
ah ask --deep-research --all --topic "quantum-ec" --output-dir ./research/
```

<a id="ah-spec"></a>

### ah spec (specification lifecycle)

`ah spec` is a lifecycle command: **generation** is a rigid pipeline, **refinement**
is a first-class agentic campaign. See [Spec-Writing.md](../Spec-Writing.md#ah-spec--command-architecture)
for the authoritative architecture, methodology, and convergence gate.

```text
ah spec new [OPTIONS] [DESCRIPTION]        # rigid — generate a document suite
ah spec refine [OPTIONS] [<bundle-glob>]   # agentic (default) — review to convergence
ah spec consolidate [OPTIONS] [<bundle-glob>]  # smart — redundancy/contradiction pass
ah spec status [<bundle-glob>]             # render the refinement ledger
ah spec bootstrap-index [--workspace <path>] [--output <path>]
                                           # deterministic Workspace Index + standing state

SYNOPSIS
  ah spec "Build me a clone of product P"          # shortcut for `ah spec new`
  ah spec new --deep "New billing module"          # deep gen hands off to refine
  ah spec refine commercial-model --reviewers chatgpt,gemini
  ah spec status

DESCRIPTION
  new         Generate a complete specification suite (rigid pipeline). --quick
              (1 iteration, minimal) | --deep (generate, then hand off to refine
              instead of a single coherence pass). Uses an `ah research` feature
              catalog as input if available.
  refine      Run the external-design-review refinement loop to convergence over
              one or more subsystem bundles: bundle -> >=2 independent isolated
              reviewers -> un-primed triage -> design-as-planned apply ->
              consolidate -> gate. Agentic by default, reusing the
              `ah implement --loop agentic` runtime; resumable via a durable
              per-subsystem ledger.
  consolidate Removal/simplification/contradiction-resolution pass only.
  status      Render per-subsystem convergence signals from the ledger.
  bootstrap-index
              Generate or refresh the workspace's deterministic Workspace Index
              (`manager_agent.context.workspace-index-path`, default
              `.ah/workspace-index.md`: `# Part 1 — Workspace & Project Overview`
              and `# Part 2 — Specification Index`) from the root `README*` files
              and the `specs/` and `ah-lib/specs/` Markdown of the workspace root
              and every repository nested beneath it, and create
              `<manager-journal-dir>/standing-state.org` when it is absent (an
              existing one is retained byte for byte). No model, server or
              timestamp is involved. Authoritative definition:
              [Spec Index Agent → ah spec bootstrap-index](../Spec-Index-Agent.md#ah-spec-bootstrap-index).

INTERNAL SUB-TOOLS (hidden from `--help`; not a stable surface)
  The refinement loop body runs in ah-lib and calls back into `ah` for the three
  steps that must have exactly one implementation. They are hidden because they
  are the loop's seam, not an operator's vocabulary, and calling them by hand
  writes campaign state directly:
  bundle       Resolve and write the project's refinement bundles, so a campaign
               started from the CLI and one resumed by a loop refine the same
               units under the same names.
  record-round Append one round to the durable ledger. The ONLY writer of that
               format; it re-derives `:convergence_verdict:` from the gate, so
               what a caller supplies is the round's SIGNALS, never its verdict.
               Each property's meaning is normative in Spec-Writing.md
               "The round record" — notably `:reviewers:`, which is the reviewers
               whose verdicts the round could READ, clean or dirty alike, and
               never the ones that merely agreed. Supplying false signals by hand
               is the same as editing the ledger file by hand, which the format
               has always permitted.
  checkpoint   Commit one round's applied edits per `--delivery`, including the
               `no-commit` sentinel.

ARGUMENTS
  DESCRIPTION                Project description (new; optional if --from-features given)
  bundle-glob                Select subsystem bundles by name (refine/consolidate/status)

OPTIONS (bootstrap-index)
  --workspace <PATH>         Workspace root to scan (default: the effective
                             `--repo`, otherwise the current directory)
  --output <PATH>            Index file; relative paths resolve from the workspace
                             root, and an explicit path may lie outside it
                             (default: `manager_agent.context.workspace-index-path`)

OPTIONS (new)
  --from-features <DIR>      Use existing feature catalog as input
  --quick                    Quick mode: 1 iteration, minimal spec (default)
  --deep                     Deep mode: generate then hand off to `ah spec refine`
  --output-dir <DIR>         Output directory (default: specs/<Project>/)
  --detach / --no-detach     Start the round in a detached child and print its
                             coordinates, or hold the foreground. The flags, the
                             layers and the `IN_AGENT_SHELL`-only `auto` are
                             `ah implement`'s, resolved by the one helper every
                             launching command shares
                             ([Auto-Daemonization.md](../Auto-Daemonization.md)
                             §"Choosing foreground or detached"). Listed here
                             rather than under SHARED because the `refine` /
                             `consolidate` lifecycle subcommands do not have
                             them yet; the bare form takes them, because bare
                             is `new`.

OPTIONS (refine / consolidate)
  --reviewers <SPEC>         Reviewer set: models (chatgpt,gemini) and/or personas
                             (chatgpt:security,chatgpt:sre). Default >=2 distinct;
                             a single-reviewer convergence claim is refused.
  --with-agents / --only-agents  Add / route to local agents (fed the same
                             review prompt, told to use web research) as reviewers
  --deep-research | --deep-think | --instant  Query modality per review
                             (default: deep-think — it matches the proven manual review flow, and
                             deep research is much slower). Orthogonal to reviewer identity.
                             The structuring triage of each review always runs at
                             instant depth: the primed evaluator judges the findings.
  --browser-profile <NAME>   Browser profile the browser reviewers run in
                             (default: `[ask] browser-profile`); it decides which
                             subscription — and so which modalities — a reviewer has
  --timeout <SECONDS>        Per-review timeout (default: `[research] timeout`,
                             else 3600). Always forwarded to the fixed loops: the
                             `ah ask` default of 120s ends every deep-think review
  --loop <MODE>              agentic (default, a supervising agent drives every step,
                             and ends its own turn) | smart (the fixed round, with a
                             mostly-stateless Manager deciding between rounds:
                             continue, rotate lenses, force a consolidation pass, or
                             stop) | rigid (the fixed round on a fixed cadence).
                             In both fixed modes the stop is the mechanical
                             convergence gate, re-read from the durable ledger after
                             each round: a Manager `stop` ends the work and never
                             certifies it.
  --until-converged          Run to the convergence gate (default)
  --rounds <N>               Cap the number of rounds instead
  --sandbox / --working-copy Standard workspace isolation (see `ah implement`);
                             the loop is isolation-agnostic (worktree optional)
  --delivery <commit|no-commit|branch|pr>
                             How each round's applied edits reach you (default:
                             commit). `commit` commits the round on the current
                             branch; `no-commit` leaves the edits uncommitted in
                             the working copy for review and records the
                             `(no-commit)` sentinel as the round's
                             `:checkpoint_commit:`; `branch` commits each round
                             on `spec-refine/<project>`; `pr` does `branch` and
                             then prepares a pull request (best-effort `gh`,
                             degrading to `branch` when `gh` is absent).
                             Orthogonal to `--working-copy`, which governs where
                             the campaign RUNS rather than how its edits arrive.
  --delivery-branch-suffix <SUFFIX>
                             Disambiguate concurrent `--delivery branch|pr`
                             campaigns: the branch becomes
                             `spec-refine/<project>-<suffix>`.

  In the agentic loop the supervisor dispatches the reviews, so the review knobs
  (`--reviewers`, modality, `--browser`, `--browser-profile`, `--timeout`,
  `--rounds`, `--delivery`) reach it as a "Campaign parameters" section of its
  prompt that spells out the exact `--review-only` command to run, including the
  top-level `ah --repo <path>` when the campaign was started with one (bundles
  declared in repository-scope configuration are visible only then).
  `--review-only` and `--apply-findings` are sub-tools and run the same way under
  every `--loop`.

OUTPUT FILES
  specs/<Project>/*.md                 Generated / refined spec suite
  specs/<Project>/Spec-Index.md        Index of all produced spec files
  .spec-refinement/<project>.milestones.org   Durable refinement ledger, milestone-file format (refine)
  .spec-refinement/reviews/<bundle>/round-<n>/ Raw reviewer answers of round n, kept per round
  .spec-refinement/findings/<bundle>.round-<n>.findings.org
                                       Round n's findings; the supervisor records its
                                       verdict and rationale on every finding here

CONFIGURATION
  [spec]
  mode = "quick"
  output-dir = "specs/"
  # Subsystems are named bundles — see [bundles.*] and `ah bundle`.
```

> **This `--delivery` is not [`ah task`'s](task.md#ah-task).**
> The flag names collide; the vocabularies are disjoint and stay that way. A
> refinement campaign's `--delivery` is a **per-round checkpoint policy inside a
> campaign that is still running** — it answers "where do the edits round 3 just
> applied end up?" A task's `--delivery` is a **hand-off policy for a finished
> result** — it answers "how do I receive the work?" Neither value set means
> anything in the other's position: a campaign cannot deliver round 3 as a
> `patch` and then continue, and a task whose whole product is the deliverable
> has nothing to leave `no-commit`. `branch` and `pr` appear in both and mean
> what they say in each, which is why the collision is easy to miss and worth
> stating. `ah plan refine` and `ah research refine` are refinement campaigns and
> take the campaign vocabulary.

```bash
# Generate specs from scratch (shortcut for `ah spec new`)
ah spec "Build me a clone of product P with features X, Y, Z"

# Deep generation, which hands off to the refinement campaign
ah spec new --deep "New billing and subscription module"

# Refine one subsystem bundle to convergence with two independent reviewers
ah spec refine commercial-model --reviewers chatgpt,gemini

# Inspect convergence signals across subsystems
ah spec status

# Generate or refresh the Manager's Workspace Index for the current workspace
ah spec bootstrap-index
```

### ah plan (milestone plan lifecycle)

`ah plan` follows the same lifecycle shape as `ah spec` and `ah research`:
**generation** (`new`) is a rigid/quick pass, **refinement** (`refine`) is a first-class
agentic campaign that drives an existing plan to its convergence gate. The plan's
convergence criterion is milestone-graph coherence (dependencies sound, every deliverable
covered by a verification, ordering respects priorities). `ah plan refine` reuses the
`ah implement --loop agentic` runtime exactly as `ah spec refine` does.

```text
ah plan new [OPTIONS]                       # rigid/quick — generate a milestone plan
ah plan refine [OPTIONS] [<milestone-glob>] # agentic (default) — drive to the coherence gate
ah plan status                              # render the plan-refinement ledger

SYNOPSIS
  ah plan --from-spec specs/figma-clone/ --from-features specs/features/  # == plan new
  ah plan new --milestones 5
  ah plan refine --until-converged

DESCRIPTION
  new          Generate a .milestones.org file from feature catalogs and
               specifications: an AI agent analyzes the feature graph,
               determines implementation order from dependencies/priorities,
               and produces a structured milestone plan.
  refine       Review an existing plan against its specs/features and drive it
               to the coherence gate (agentic by default): re-review for gaps,
               apply fixes, consolidate, gate. Resumable via a durable ledger.
  status       Render coherence signals from the ledger.

OPTIONS (new)
  --from-spec <DIR>          Directory containing spec files
  --from-features <DIR>      Directory containing feature catalog files
  --milestones <N>           Target milestone count (default: auto)
  --output <FILE>            Output file (default: plan.milestones.org)
  --detach / --no-detach     Start the round in a detached child and print its
                             coordinates, or hold the foreground. The flags, the
                             layers and the `IN_AGENT_SHELL`-only `auto` are
                             `ah implement`'s, resolved by the one helper every
                             launching command shares
                             ([Auto-Daemonization.md](../Auto-Daemonization.md)
                             §"Choosing foreground or detached"). Listed here
                             rather than under SHARED because the `refine` /
                             `consolidate` lifecycle subcommands do not have
                             them yet; the bare form takes them, because bare
                             is `new`.

OPTIONS (refine)
  --loop <MODE>              agentic (default) | rigid (weaker deterministic fallback)
  --until-converged          Run to the coherence gate (default)
  --rounds <N>               Cap the number of rounds instead
  --sandbox / --working-copy Standard workspace isolation (see `ah implement`)
  --delivery <commit|no-commit|branch|pr>
                             Per-round checkpoint policy; the campaign
                             vocabulary, identical to `ah spec refine`'s
  --delivery-branch-suffix <SUFFIX>
                             Disambiguate concurrent branch campaigns

  # `--iterations {1|auto|N}` is a backward-compatible shorthand spanning new+refine:
  #   1    == `new` only, no refine pass         (equivalent to `--loop rigid`, draft-only)
  #   auto == generate then refine to the gate   (equivalent to `--loop agentic --until-converged`)
  #   N    == generate then N refine rounds       (equivalent to `--rounds N`)

SHARED
  --task-executor <ENGINE>   native | agent-harbor (ah) | manager-harness (mh).
                             Default: agent-harbor (so --auto-answer defaults to `all`).
  --auto-answer <CATEGORIES> Categories AH may answer automatically (all modes; see note).

OUTPUT FILES
  plan.milestones.org        Milestone plan with deliverables and verification

CONFIGURATION
  [plan]
  default-milestones = 5
```

```bash
# Generate a plan from specs and features (bare `ah plan` == `ah plan new`)
ah plan --from-spec specs/figma-clone/ \
       --from-features specs/figma-clone/features/

# Generate with a specific milestone count
ah plan new --from-spec specs/my-project/ --milestones 8

# Drive an existing plan to its coherence gate
ah plan refine --until-converged
```

Like `ah task`, `ah plan` defaults its execution engine to `agent-harbor` (`--task-executor`)
and therefore defaults `--auto-answer` to `all`. The consent boundary applies to **all**
modes, including the one-shot `ah plan new`: if generation raises a blocking question, the
Manager's context is assembled on demand at that point and the boundary is applied. See the
`ah task` notes above, [Configuration.md](../Configuration.md#manager-section), and
[Agent-Question-Automation.md](../Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).

> Implementation note: the `ah plan` clap surface currently exposes the single-command form;
> the `new`/`refine` split above is the target shape shared with `ah spec`/`ah research`.

### ah implement (milestone execution)

```text
ah implement [OPTIONS] [FILE] [MILESTONE_RANGE] [GUIDANCE]

SYNOPSIS
  ah implement
  ah implement M3
  ah implement M3-M5
  ah implement --dry-run
  ah implement <file>                       # plan file as first positional
  ah implement <file> M3                     # file + single milestone
  ah implement <file> M3 "<guidance>"        # file + milestone + sub-agent brief
  ah implement --loop=agentic <file>         # agentic campaign over <file>

DESCRIPTION
  Run the standard implementation loop for a milestones plan. Orchestrates:
  implementation -> review -> supervisor loop. Supports implementing the
  full plan or specific milestones.

  Review happens at two places, and they are different things. WITHIN an
  iteration, independent reviewer SESSIONS read the working tree through
  distinct lenses and each writes its own findings file for the supervisor.
  AT the milestone boundary, the loop shells out to
  `ah review milestone <ID> <FILE>`, which runs the integrity + completion gate
  and closes the milestone only if every gate passes. All four `--loop` modes
  use that one boundary command; a refusal sends the loop back to the
  implementer and never flips `:status:`.

  The plan path may be an inline `.milestones.org` file, an indexed milestone
  wiki root, or a split-only milestone directory. For wiki inputs,
  `ah implement` extracts the ordered execution list from the authoritative
  `* Milestones` stubs, `* Milestone Index` table, or per-page
  `:milestone_order:` metadata defined in `ah-lib/specs/Milestones-Files.md`,
  then proceeds through that normalized list as if it had come from a single
  inline file.

  Every `--loop` mode runs on the Generalized Workflow Engine: `ah implement`
  normalizes its flags and hands the campaign to `ah exec implement`, whose
  router picks the loop script for the mode (`ah-lib/loops/{rigid,smart,
  agentic,program}/implement.ts`). The loop body — which phases run, in what
  order, from which prompt template — is therefore an ah-lib asset an operator
  can override with `--ah-lib` / `--ah-lib-overlay` rather than a compiled-in
  pipeline. Milestone selection (`M3`, `M3-M5`, bare) is resolved there too, by
  the workflow SDK, so the selector has exactly one implementation.

  Two argument combinations keep the older native `packages/loop-driver` path,
  because each names behaviour the engine has no equivalent for:
  `--milestone-strategy backlog` (Axis B's curated-backlog sub-agent loop,
  including `auto` resolving to it from a `:complexity: large` milestone), and
  `--mode transparent`, whose contract is to copy that driver's source into a
  per-task workspace so it can be edited for the run. `--loop agentic` is never
  affected by either: it launches a supervising agent and never used the loop
  driver.

ARGUMENTS
  FILE                  Optional milestone file (or wiki root / split dir) as
                        the FIRST positional. Recognized when the token is a
                        path or carries a `.org` extension. Equivalent to
                        `-f <FILE>`; the documented agentic inner-spawn form
                        `ah implement <file> <milestone> "<guidance>"` relies on
                        this. When `-f/--file` is given explicitly, the leading
                        positional is treated as MILESTONE_RANGE instead.
  MILESTONE_RANGE       Specific milestone (M3) or range (M3-M5).
                        For wiki roots, ranges are resolved against the
                        extracted ordered milestone list. Omit to run all
                        pending milestones.
  GUIDANCE              Optional trailing sub-agent brief for a single-milestone
                        run (ignored for ranges / whole-plan runs).

OPTIONS
  -f, --file <PATH>     Milestone file or split milestone directory to execute
                        (default: plan.milestones.org)
  --agent <TYPE>        Agent software to use (default: claude)
  --dry-run             Show execution plan without executing

                        NOT IMPLEMENTED — WITHDRAWN: `--parallel` (run independent
                        milestones in parallel). This block used to list it while
                        the binary rejected it with `unexpected argument`.
                        WITHDRAWN by M32 rather than left open: `ah implement`
                        runs every phase of a milestone in ONE working copy, and
                        two milestone IMPLEMENTERS in one tree is the interference
                        case `Task-Orchestration-SDK.md` warns about — a node is
                        not a pure function of its inputs, so the absence of a
                        data dependency is not the absence of interference. Making
                        it safe means a workspace per milestone plus a merge, i.e.
                        routing `ah implement` onto the M16/M18 graph pipeline;
                        that is a port, not a flag. Reason recorded under M32 of
                        `ah-workflow-commands.milestones.org`. This absence is
                        asserted by `ah-cli`'s `cli_doc_flag_parity` test, so the
                        flag cannot reappear in the binary while this note stands.
  --pin-agent           Make `--agent` a HARD restriction rather than a soft
                        default: exports `AH_FORCE_AGENT`, which overrides even an
                        explicit `--agent` on a command the campaign spawns. Use
                        when only one agent is available/authenticated.
  --model <NAME>        Model override passed to the launched agent sessions.
  --mode <MODE>         `opaque` (default) uses the installed loop driver;
                        `transparent` copies that driver's source into a per-task
                        workspace so it can be edited for the run. `transparent` is
                        one of the two argument combinations that keep the native
                        `packages/loop-driver` path (see DESCRIPTION).
  --no-sandbox          Disable the sandbox (enabled by default). Threaded
                        explicitly through to REST task creation so a no-sandbox
                        run is stated by the operator rather than inherited as an
                        accidental default.
  --working-copy <MODE> Filesystem isolation for the campaign's workspace:
                        `auto|cow-overlay|worktree|in-place` (the legacy alias
                        `isolated` decodes to `auto`). Mapped to the loop driver's
                        `--working-copy-mode`. (default: in-place)
  --timeout <MS>        Optional per-session wall-clock deadline in milliseconds
                        (integer 1..2147483647).
                        Omit it for the default unbounded behavior: implementation,
                        coordination, reviewer, supervisor, heartbeat, and
                        program-authoring sessions wait for terminal lifecycle
                        state, cancellation, or process/transport failure, with no
                        deadline timer. An explicit deadline cancels a session that
                        is still active when it expires. Session-based rigid, smart,
                        and program loops support this option; agentic mode rejects
                        it because its live supervisor is governed by process
                        liveness and the relaunch watchdog instead. The retained
                        native loop-driver path also honors an explicit value. In
                        curated-backlog direct-agent mode, expiry terminates the
                        child as an iteration cap so the outer restart can resume
                        from the work already produced.
  --max-retries <N>     Max implement->review iterations per milestone before the
                        loop gives up on it. Threaded to the loop driver's
                        `--max-iterations`. NO CLI DEFAULT: when omitted, the loop
                        driver's own default applies.
  --loop <MODE>         Outer-loop mode (Axis A):
                          rigid   - hardcoded implementation->review->supervisor
                                    loop (deterministic control flow)
                          smart   - the rigid loop plus a mostly-stateless Manager
                                    agent that injects judgment at decision points
                          agentic - a capable agent session drives the whole
                                    process with no fixed loop, deciding each step
                                    live using `ah` commands and spawning sub-agents
                          program - the Manager writes a deterministic loop program
                                    for the task (given the SDK + workflow examples),
                                    which then runs (Transparent-Mode authoring)
                        (default: rigid)
  --milestone-strategy <MODE>
                        Inner per-milestone loop (Axis B). Review is NOT part of
                        the inner loop — the Axis-A outer loop reviews and runs the
                        `ah milestone complete` gate once the inner loop reports the
                        milestone done. Also settable via the REST task-launch API.
                          backlog - the "milestone file is the backlog" engine
                                    driven by the fixed loop driver (deterministic,
                                    cheaper, no live stop judgment beyond the gate)
                          single  - one implementer session per milestone (cheapest;
                                    for trivial milestones)
                          auto    - (default) pick from the milestone's :complexity:
                                    property (`large` -> backlog, otherwise single)
                        (default: auto)

                        NOT ACCEPTED TODAY: `agentic-backlog` — an AGENT driving
                        the milestone and curating the backlog itself. It is the
                        Axis-B strategy `packages/loop-driver` calls CUSTOM, and
                        it is reachable only through the retained native path;
                        `ah implement --milestone-strategy agentic-backlog` is
                        refused by clap. Porting it to ah-lib is recorded as an
                        open item under M10 of `ah-workflow-commands.milestones.org`.

                        NOT IMPLEMENTED: `--task-executor <ENGINE>`. This block
                        used to list it as `native | agent-harbor | manager-harness`
                        with an `agent-harbor` default; the binary answers
                        `unexpected argument '--task-executor'`. It is not merely
                        unwired — `ah implement` IS the orchestrated loop, and
                        `ImplementArgs::effective_engine()` returns the
                        `agent-harbor` engine unconditionally, so `native` and
                        `manager-harness` name shapes this command has no meaning
                        for. Corrected by M32 against the binary. The
                        engine-derived `--auto-answer` default below is what the
                        fixed engine buys you, and it is real.
  --auto-answer <CATEGORIES>  Categories AH may answer automatically (see `ah task`
                        and Configuration.md). Engine-derived default: `all` under
                        the default agent-harbor engine.
  --allow-unverified-program  Run a `--loop program` artifact this campaign did
                        not author. `--loop program` persists the Manager-authored
                        loop to `.ah/program-authoring/task-loop.mjs` and reuses it on
                        a later run,
                        which is what makes an operator's edits to it survive. But
                        that is an ordinary path in the workspace: a program
                        committed to the repository, or left by another campaign,
                        sits there too, and running it hands it this run's
                        task-scoped SDK credential. So an artifact is reused
                        silently only when the loop authored it for THIS plan and
                        milestone selection, and is refused otherwise until this
                        flag accepts it. A hand-edited program is NOT refused —
                        only reported. Whatever runs is printed first; `--dry-run`
                        prints the artifact already present and says whether a real
                        run would reuse or refuse it.
  --detach              Start the campaign in a detached child, print its
                        coordinates and return immediately. The printed id is a
                        session id: `ah session show|report|timeline <id>` and
                        the `logs` / `prompt` / `stop` commands the launch
                        prints all take it verbatim. The flags, the environment
                        variable (`AH_DETACH_AGENTS`) and the configuration key
                        (`agents.detach = auto | always | never`) are
                        [Auto-Daemonization.md](../Auto-Daemonization.md)
                        §"Choosing foreground or detached", resolved by the one
                        helper every launching command shares.
  --no-detach           Hold the foreground until the campaign finishes,
                        whatever the environment and the configured policy say.
                        `auto` for `ah implement` detaches only when
                        `IN_AGENT_SHELL` is set, and deliberately NOT merely
                        because stdout is not a terminal: the exit code is the
                        campaign's outcome, which `just` recipes and CI read
                        through a pipe.

OUTPUT FILES
  Code changes per milestone
  Review JSON files per milestone boundary
  Updated milestone status in .milestones.org. For indexed milestone wiki
  plans, status updates are written to both the root execution index and the
  selected detail page. For split-only directories, updates are written to the
  selected detail page.

CONFIGURATION
  NOT IMPLEMENTED: there is no `[implement]` config section. This block used to
  show one (`agent`, `max-retries`, `parallel`, `loop`, `milestone-strategy`),
  and nothing reads it: no `[implement]` table exists in `ah-config-types`,
  `crates/ah-cli/src/config.rs` or `Configuration.md`, so every key in it was
  silently ignored. Two of the five were also wrong on their own terms —
  `parallel` names a flag that does not exist (see the `--parallel` note above),
  and `milestone-strategy = "agentic-backlog"` named a default the binary does
  not accept as a value at all (the real default is `auto`). Removed by M32
  against the binary; `ah implement` is configured by its flags, plus the
  `AH_AGENT` env fallback behind `--agent`.
```

`ah implement` executes a **single milestone campaign** (all milestones in the
plan, or a selected milestone/range). It is Level 2 of the two execution levels
described in [Long-Horizon Task Execution → Execution Levels and the
Rigid↔Dynamic Spectrum](../Long-Horizon-Task-Execution.md#execution-levels-and-the-rigiddynamic-spectrum);
it is invoked either by the planning workflow's implementation phase or directly
by a user. `--loop` selects a point on the rigid↔dynamic spectrum (Axis A) and
`--milestone-strategy` selects the inner per-milestone strategy (Axis B).
Milestone closure is performed by
[`ah review milestone`](review.md#ah-review-milestone) — which delegates to the same
check-then-close logic as [`ah milestone complete`](milestone.md#ah-milestone-complete) —
not by editing `:status:` directly.

```bash
# Execute all pending milestones
ah implement

# Execute a specific milestone
ah implement M3

# Execute a range
ah implement M3-M5

# Preview what would happen
ah implement --dry-run

# Use a specific agent and plan file
ah implement --agent codex --file specs/MVP.milestones.org
```

### Multi-provider output format

**Single provider**: Stream directly to stdout (same as ask-expert).

**Multiple providers** (`--all`):

```
[ChatGPT] (gpt-4o, 3.2s)
────────────────────────────────────────
<response>

[Claude] (claude-4-sonnet, 2.8s)
────────────────────────────────────────
<response>
```

**JSON mode** (`--json`):

```json
{
  "question": "...",
  "results": [
    {
      "provider": "chatgpt",
      "content": "...",
      "model": "gpt-4o",
      "duration_ms": 3200,
      "error": null
    },
    {
      "provider": "claude",
      "content": "...",
      "model": "claude-4-sonnet",
      "duration_ms": 2800,
      "error": null
    }
  ]
}
```

---

[← Back to CLI Overview](README.md)

## Planned Changes: Milestone Landing Branch at Implementation Start

☐ Before `ah implement` dispatches implementation, resolve the optional
`:landing_branch:` in the milestone file's `* Document` drawer and assign it
if absent. Use the enabled branching practice and explicit task input to
designate a feature or integration branch. Existing assignments are retained;
conflicts require explicit reassignment.

☐ When the active `branching-model` practice's `publish-landing-branch-on-start`
option is enabled, commit
and publish that metadata transition before dispatch through the permitted
landing flow. The default leaves the edit for normal landing. Dry runs and
standalone review do not assign or publish it. See
[Enabled Practices](../Enabled-Practices.md#milestone-landing-branch)
for wiki inheritance, retries, failures, and policy constraints.

## Planned Changes: `ah spec ask`

☐ Add `ah spec ask [QUESTION]`, which prints the specs relevant to a task, one per
line with the reason each applies. `--backend session|semantic-index` (config
`spec.ask.backend`) selects how it is answered: the `session` backend forks a
session — by default `@spec-index` (config `spec.ask.session`) — with
`ah session prompt --btw`; the `semantic-index` backend queries the Semantic Index
without an LLM. It joins the `ah spec` subcommands above and is distinct from
`ah ask`, which questions external AI services. Full definition:
[Spec Index Agent → ah spec ask](../Spec-Index-Agent.md#ah-spec-ask).

## Planned Changes: Custom Graph Loop Mode

☐ Add `--loop=custom` to compatible workflow commands, starting with
`ah implement`. The Manager authors a graph the WebUI can render using the same SDK and
workspace preparation as program mode. Rigid/smart modes use shipped graph
templates; preserve their defaults and behavior. Other commands advertise
support only after their operation adapters and completion gates are ready.
See [Graph Workflows](../Graph-Workflows.md#commands-and-compatibility) for the
command matrix, reusable workflow commands, artifacts, and read-only dry runs.

## Planned Changes: Bundle Provenance, Splitting, Primer Cap and Sized Listing

**Status:** Proposed. Not approved: it needs a named human's approval before it
governs `ah bundle`. Until then the [`ah bundle`](#ah-bundle) section above
stays authoritative, and the sentences this amendment replaces are named at the
end of each part.

**Why.** The spec-review campaign packs specification clusters with `ah bundle`
and sends each pack to reviewers. Running the tool showed four gaps:

1. The packed output records no provenance. A reviewer's finding cannot name
   the revision it was made against, and a clean checkout and one with
   uncommitted edits pack to the same bytes.
2. `max-tokens` only warns. A bundle of 251,830 bytes packed with
   `--max-tokens 20000` was written whole and the command exited 0, although
   this section promises "warn + split above".
3. A primer can outweigh the material under review: primers of 83K and 124K
   estimated tokens were measured against bodies of 66K and 143K.
4. `--list` is documented to show a size ("name, include globs, size") and
   shows none.

### Provenance header

☐ Every pack starts with a provenance header: one comment block, the same in
both formats, written before anything else. It is a `<!-- ... -->` block, which
is a comment in Markdown (HTML) and in XML alike. Every place that packs a
bundle writes it: `ah bundle` to a file or to stdout, each part of a split
bundle, `ah ask --attach-bundle`, `ah research --attach-bundle` and the bundle
step of `ah spec refine`.

The header is deterministic: packing the same files in the same repository
state with the same `ah` binary gives the same bytes. It holds no time of
packing and no host name.

**Line format (version 1).** The block is a sequence of lines separated by
`\n`. The first line is exactly `<!-- ah-bundle-provenance 1` and the last line
is exactly `end ah-bundle-provenance -->`. Every line between them is a record:
a keyword, then fields, each separated by one space (U+0020). A field never
contains a space: each field is written in the encoding below, so a reader
splits a record on spaces and then decodes each field. The records, in this
order:

```text
<!-- ah-bundle-provenance 1
tool ah <version>
bundle <name>
part <i> <n>
repo <path> <name> <commit> <date> <tree>
file <part> <blob> <state> <path>
end ah-bundle-provenance -->
```

- `tool ah <version>`: the version `ah --version` prints first, for example
  `0.1.0` or `0.1.0-dev`. Exactly one.
- `bundle <name>`: the bundle's name, its `[bundles.<name>]` key. Exactly one.
- `part <i> <n>`: this is part `i` of `n`. A bundle that is not split is
  `part 1 1`. Exactly one.
- `repo <path> <name> <commit> <date> <tree>`: one record for each repository
  that holds a packed file, followed by the `file` records of the files it
  holds. A file's repository is the nearest directory at or above it that holds
  a `.git` entry, so a file in a git submodule belongs to the submodule.
  Records are ordered by `<path>`, byte-wise.
  - `<path>`: the repository's top directory relative to the bundle's
    repository (Configuration.md § "Repository discovery"), with `/`
    separators; `.` when they are the same directory.
  - `<name>`: the last path segment of the `remote.origin.url` of that
    repository with any `.git` suffix removed; when it has no `origin` remote,
    the name of its top directory.
  - `<commit>`: the full object id of `HEAD`, in lowercase hex.
  - `<date>`: the committer date of `HEAD` in strict ISO 8601, as
    `git show -s --format=%cI HEAD` prints it.
  - `<tree>`: `clean`, or `dirty` when a tracked file differs from `HEAD` in
    the index or the working tree (`git status --porcelain --untracked-files=no`
    prints anything). Untracked files do not make a tree `dirty`; a packed
    untracked file is reported by its own `file` record as `new`.

  Files in no git repository (a plain directory, or a VCS other than git) are
  listed under one record `repo . - - - -`, where `-` means "not known".

- `file <part> <blob> <state> <path>`: one record for each packed file, primer
  files first in packing order, then the include files in packing order.
  - `<part>`: the number of the part the file is packed in; `*` for a primer
    file, which every part repeats. A bundle that is not split has `1` for every
    include file. Every part's header lists every file of the bundle, so each
    part is also the manifest of the whole split.
  - `<blob>`: the first 12 hex digits of the git blob id of the content that
    was packed, computed as `git hash-object <file>` computes it (the
    repository's attributes and filters apply, so an unchanged file gives the
    blob id `HEAD` holds); `-` outside git.
  - `<state>`: `clean` when that blob id equals the one `HEAD` holds at the
    path, `modified` when `HEAD` holds a different blob there, `new` when
    `HEAD` holds nothing there (an untracked or newly added file), `-` outside
    git.
  - `<path>`: the path the pack's section heading shows, relative to the
    bundle's repository.

**Field encoding.** A field is written as its UTF-8 text with these bytes
replaced by `%` and two uppercase hex digits: `%`, every byte from `0x00` to
`0x20` (so space and newline), `0x7F`, and a `-` that immediately follows a `-`
in the original text (`a--b` is written `a-%2Db`). The last rule keeps `--`
out of the block, which an XML comment may not contain and which could end an
HTML comment. A reader decodes a field by replacing each `%XX` with the byte it
names. A reader ignores a record whose keyword it does not know, so later
versions may add records; a version that changes an existing record changes the
number on the first line.

Example, for a bundle packed from a checkout whose `specs/Billing.md` has an
uncommitted edit:

```text
<!-- ah-bundle-provenance 1
tool ah 0.1.0-dev
bundle commercial-model
part 1 1
repo . agent-harbor 1f6ce30800c0ffee1f6ce30800c0ffee1f6ce308 2026-11-26T09:12:44+02:00 dirty
file * 3b18e512dba7 clean specs/Glossary.md
file 1 9c0d4e7a11f2 modified specs/Billing.md
end ah-bundle-provenance -->
```

### Splitting above `max-tokens`

☐ When the estimated size of a pack exceeds the effective budget (`--max-tokens`,
else `[bundles.<name>] max-tokens`), `ah bundle` writing to a file splits the
bundle into parts and writes each part as its own file:

- Sizes are estimated as bytes divided by 4, over the whole part as written
  (header, primer and body).
- A split happens only between files, never inside one. Include files keep
  their packing order; each part takes the next files while the part stays
  within the budget, so the number of parts is the smallest such an in-order
  split allows.
- Every part repeats the primer, because each part is a separate submission to
  a reader who has not seen the others, and the primer exists to orient such a
  reader.
- A part is named `<name>.part-<i>-of-<n>.<ext>` in the output directory. With
  `--out FILE`, `.part-<i>-of-<n>` goes before the extension of `FILE`, or at
  its end when it has none. A bundle within its budget is written as today,
  `<name>.<ext>`. Earlier outputs of the same bundle are not deleted.
- An include file whose own part (header, primer and that file alone) exceeds
  the budget is packed whole, alone in its part, and named in a warning.
- When the header and the primer alone exceed the budget, splitting cannot
  produce a part within it: the bundle is written whole with a warning saying
  so.
- Splitting does not change the exit status. After writing, `ah bundle` prints
  a summary to stderr: for each part its number, its file count, its estimated
  tokens and its path.
- `--stdout`, `ah ask --attach-bundle` and `ah research --attach-bundle` carry
  one stream and never split; they write the whole pack (header `part 1 1`) and
  warn when it exceeds the budget. `ah ask --attach-bundle <name>` therefore
  stays byte-for-byte the pack `ah bundle <name> --stdout` prints.

This replaces "warn + split above" (`--max-tokens` above) and, in
Configuration.md, "warns (and may split) when a produced pack exceeds it".

### Primer cap

☐ Two optional keys bound the primer's share of the budget:

- `[bundles.<name>] primer-max-share`: a fraction greater than 0 and at most 1.
  When the estimated size of the primer section exceeds
  `primer-max-share × max-tokens`, packing warns, naming the primer's estimate,
  the cap and the share. Unset (the default), there is no cap.
- `[bundles.<name>] primer-strict`: a boolean, default `false`. When `true`, a
  primer over the cap is refused instead: the command exits non-zero and writes
  nothing for any selected bundle, as an unmatched pattern is refused. When
  `true` and `primer-max-share` is set but no budget is (neither `--max-tokens`
  nor `max-tokens`), the bundle is refused too, since the cap cannot be
  enforced; when `false`, that case warns that the cap is ignored.

A value of `primer-max-share` outside (0, 1] is a configuration error naming
the key. The check applies wherever a bundle is packed (the places the
provenance header lists), so `ah ask --attach-bundle` refuses what
`ah bundle --stdout` refuses.

### Sizes in `--list`

☐ `ah bundle --list` prints, for each bundle, the number of files it packs and
its estimated size in tokens, with the estimator stated in the column heading
(`~TOKENS (bytes/4)`), measured on the pack `ah bundle <name> --stdout` would
print. Each include and primer pattern is followed by the number of files it
matches in parentheses. A pattern that matches no file shows `(0)`: `--list`
reports it and does not refuse. When no repository can be discovered, the sizes
show `-` and `--list` says why.

This makes "List configured bundles (name, include globs, size)" true as
written; the sentence stays.
