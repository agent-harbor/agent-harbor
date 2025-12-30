# Imbue Sculptor (containerized parallel coding agents) — Implications for Agent Harbor

<!-- cspell:ignore Codex devcontainer devcontainers GitBook Imbue MCPs packfile prebaked rsync Sentry -->

Fetch date: 2025-12-30

## Sources inspected

Product pages / posts:

- Landing: <https://imbue.com/sculptor/>
- Announcement: <https://imbue.com/sculptor-announce/> (published 2025-09-26)
- Research preview: <https://imbue.com/product/sculptor/> (published 2025-04-08)
- Devcontainer performance write-up: <https://imbue.com/product/containers/> (published 2025-11-17)

Docs:

- Docs home: <https://docs.imbue.com/>
- Agents: <https://docs.imbue.com/features/agents>
- Containers: <https://docs.imbue.com/features/containers>
- Pairing Mode: <https://docs.imbue.com/features/pairing-mode>
- Merge Review UI: <https://docs.imbue.com/features/merge-review-ui>
- Forking: <https://docs.imbue.com/features/forking>
- Suggestions: <https://docs.imbue.com/features/suggestions>
- System prompts: <https://docs.imbue.com/features/system-prompts>
- Claude config sync (slash commands/subagents/MCP/settings): <https://docs.imbue.com/features/synchronizing-claude-configuration>
- Slash command syncing: <https://docs.imbue.com/features/slash-command-syncing>
- Models (Claude + Codex): <https://docs.imbue.com/features/models>
- Docker configuration: <https://docs.imbue.com/docker-configuration>
- Changelog: <https://docs.imbue.com/changelog>

## Essence (post-first)

Sculptor is a desktop “coding agent environment” whose core product claim is: **run multiple coding agents safely in parallel** by giving each agent its own **Docker container + Git branch**, then provide UX primitives to **inspect/test locally** (Pairing Mode), **move work between container and local repo** (Push/Pull + conflict handling), and **branch/fork** without manual worktrees.

The “research preview” (April 2025) pitched Sculptor as “catch and fix issues as you code” via automated suggestions and custom checks. The later rebuild (Sept 2025) re-centers on **parallelism + durable session state + quick local verification**, while keeping “Suggestions” (an LLM-based verifier) as the next/expanding capability.

## Workflow (what Sculptor actually asks users to do)

1. Create a task → Sculptor creates one **agent** (container + branch like `sculptor/<auto-name>`).
2. Let the agent read/edit/run commands and commit inside the container.
3. Inspect/test the result:
   - **Pairing Mode**: temporarily check out the agent branch locally and live-sync files so you can run/debug in your IDE; auto-restores your prior branch (with optional “stash” UX).
   - **Merge Review UI**: **Pull** agent work into local Git, or **Push** local commits back into the container (and resolve conflicts via Pairing Mode / agent assistance).
4. Iterate in the same agent (keeps its chat context) or **Fork** to explore alternatives in parallel.
5. Optionally review **Suggestions** from a “Verifier” that audits code changes + what the agent claimed.
6. Reopen saved sessions later: Sculptor claims to persist plans/chats/tool calls/code changes, so context isn’t lost across sessions.

## Orchestration primitives (high-signal)

- **Task = agent = container = branch**: explicit single unit of work; disposable “feature branch” mental model.
- **Parallel agents via isolation**: concurrency by “many containers”, not by multiple worktrees or shared env.
- **Forking**: create a new agent/branch/container from an existing agent state (managed branching for “try N approaches”).
- **Pairing Mode**: “bridge” primitive between isolated agent state and your local dev loop (IDE-run/debug) without permanently switching workspaces.
- **Merge Review UI (Push/Pull)**: explicit bidirectional sync surface between container Git and local Git, with conflict workflows.
- **Claude Code compatibility layer**: syncs `.claude/commands`, `.claude/agents`, MCP definitions/auth, and `settings.json` into task containers to reproduce local Claude Code behavior inside containers.

## Reliability primitives (high-signal)

- **Isolation as baseline safety**: containers keep the agent from “touching your machine” directly; local repo remains untouched until merge/pair/pull.
- **Verifier-driven review (“Suggestions”)**: an LLM-based reviewer that evaluates code diffs + conversation for inconsistencies/quality issues; can run per turn or manually.
- **Context controls**: supports `/compact` for Claude Code tasks; “save context across sessions” as a first-class promise.
- **Reproducible environments via devcontainers**:
  - Uses a devcontainer spec to build a cached image per repo so each new agent starts “warm” (dependencies installed), dropping startup time “minutes → seconds”.
  - Emphasizes reproducibility (“every agent starts from the same clean state”) and smaller snapshots by baking deps into the base image.
- **Snapshot/GC hardening (changelog signals)**:
  - Explicit work on snapshot size (skipping git packfile updates) and avoiding slowdowns from git garbage collection inside containers.
  - Docker cleanup/garbage collection to avoid orphaned containers/volumes.

## Failure modes / assumptions (from docs + implied by design)

- **Docker is mandatory** and needs careful config (e.g., Docker ≥ 27; disable “containerd for pulling/storing images” to avoid slow `docker commit`).
- **No permission gating via Claude settings**: Sculptor explicitly does **not** respect “permissions defined in settings”, relying on container isolation instead.
- **Devcontainer iteration friction**: if an agent edits devcontainer config, it won’t affect the currently running task; you must launch a new agent for changes to take effect.
- **Codex support is beta/partial**: no MCP/custom Claude configurations/plan-mode, no cross-family swapping mid-session, no OpenAI OAuth.
- **Doc drift risk**: the devcontainer support matrix in docs appears to conflict with changelog claims (e.g., `forwardPorts`).

## Mapping to Agent Harbor (alignment, gaps, adoptable ideas)

### Alignment

- Matches the “operator UX is the moat” pattern: parallel work + easy inspection + controlled merging.
- Treats isolation and reproducibility as foundational primitives rather than optional safety modes.
- Verifier-as-product: “Suggestions” positions review as a parallelizable, structured output rather than a conversational vibe check.

### Differences / gaps vs Agent Harbor thesis

- Sculptor’s sandbox model appears to be **Docker-on-your-machine** (local Linux containers), not multi-OS or VM-grade isolation.
- Time-travel primitives are Git/container-snapshot flavored; AH’s differentiation is stronger snapshot/replay semantics + audit/tracing across commands + multi-OS verification.

### Adoptable ideas for Agent Harbor

- **Pairing Mode as a first-class “bridge”**: treat “bring this run’s state into my normal IDE/dev loop temporarily” as core UX, not a power-user hack.
- **Push/Pull as the default mental model** for syncing autonomous work back to the developer’s branch, with explicit conflict handling + “hand conflict to agent” affordance.
- **Fork-from-state** UX: make branching/forking cheap, explicit, and reversible at meaningful points (message/turn/snapshot).
- **Verifier suggestions**: return structured “issues + fixes” from a reviewer agent that checks both diffs and agent claims (e.g., “tests passed” vs actual results).
- **Warm-start environments**: make “prebaked deps” a first-class performance knob (devcontainer/Nix/OCI images), not an afterthought.

## Open questions to validate next

- What exactly is the persistence boundary for “save context across sessions”: chat only, full tool logs, full diffs, full container snapshots?
- Does Sculptor run any control plane remotely (beyond error/usage telemetry), or is everything local besides model provider calls?
- How does the Verifier/Suggestions feature source model access (uses user key vs bundled key) and what gets sent (diffs, logs, full repo context)?
- What are the concrete network/egress boundaries for containers (default allow-all vs configurable policy)?
