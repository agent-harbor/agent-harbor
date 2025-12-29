# Conductor (`conductor.build`) — Competitor Notes

<!-- cspell:ignore backgrounding bedrock cbh123 claude codex concurrently conductor context7 flyio ghauth glm haiku Holtz imagemagick linear mintlify monorepo monorepos nonconcurrent opus polyrepo posthog postgres sonnet sparse workatastartup worktree worktrees zai -->

Sources inspected (fetched `2025-12-29`):

- Product site: <https://www.conductor.build/>
- Docs: <https://docs.conductor.build/>
  - Install: <https://docs.conductor.build/installation>
  - Your first workspace: <https://docs.conductor.build/first-workspace>
  - Workflow: <https://docs.conductor.build/workflow>
  - Parallel agents: <https://docs.conductor.build/core/parallel-agents>
  - Scripts: <https://docs.conductor.build/core/scripts>
  - `conductor.json`: <https://docs.conductor.build/core/conductor-json>
  - Testing: <https://docs.conductor.build/core/testing>
  - Diff viewer: <https://docs.conductor.build/core/diff-viewer>
  - MCP: <https://docs.conductor.build/core/mcp>
  - Slash commands: <https://docs.conductor.build/core/slash-commands>
  - Checkpoints: <https://docs.conductor.build/core/checkpoints>
  - Spotlight testing (guide): <https://docs.conductor.build/guides/spotlight-testing>
  - Providers (Bedrock/Vertex/GLM/Azure): <https://docs.conductor.build/guides/providers>
  - IDE pairing (Cursor/VSCode): <https://docs.conductor.build/guides/use-with-cursor>
  - Workspaces and branches: <https://docs.conductor.build/tips/workspaces-and-branches>
  - Conductor env vars: <https://docs.conductor.build/tips/conductor-env>
  - Monorepos: <https://docs.conductor.build/tips/using-monorepos>
  - Multiple repos: <https://docs.conductor.build/tips/using-multiple-repos>
  - Nested source dirs / workspace location: <https://docs.conductor.build/tips/nesting-issues>
  - FAQ and known issues: <https://docs.conductor.build/faq>
  - Privacy: <https://docs.conductor.build/account/privacy>
- Changelog: <https://www.conductor.build/changelog>
- Team / credibility: <https://www.workatastartup.com/companies/conductor>
- (Optional deep dive) Conductor team’s setup script example: <https://gist.github.com/cbh123/10b4e522252eb9d900872921fbeb736d>

## What they lead with (product angles)

- **One-liner**: “Run a team of coding agents on your Mac.” (product site)
- **Parallelism as the headline feature**: run **parallel Codex + Claude Code** agents in **isolated workspaces**. (product site)
- **Local-first execution**: Conductor “clones [your repo] and works entirely on your Mac.” (product site)
- **Workspace isolation via Git**: “each Conductor workspace is a new git worktree.” (product site FAQ)
- **Bring-your-own Claude auth**: uses whatever Claude Code login you already have (API key or Claude Pro/Max). (product site FAQ; docs FAQ)
- **PR-centric “ship” loop**: integrated diff review, PR creation, and merge in the app UX. (workflow + diff viewer docs)

## Core workflow primitives (UX + harness)

### Workspaces as the unit of parallelism

- Each workspace is an **isolated copy + branch** of your repo. (first workspace docs)
- Creating workspaces is designed to be fast and frequent (one workspace per feature); can create a workspace from:
  - a branch
  - a GitHub pull request
  - a Linear issue (first workspace + workflow docs)
- Workspaces are strongly tied to branches:
  - new workspaces create new branches; first chat can rename branch to match the task
  - “a branch can only be checked out in one workspace at a time” (Git worktree constraint surfaced as UX) (workspaces and branches docs)

### Review → PR → merge loop inside the app

- **Diff Viewer** (⌘D) shows changes and “recommends each action to take on the way to merging your PR.” (diff viewer docs)
- **Create PR** (⌘⇧P) from inside Conductor; if checks fail, Conductor claims it will help fix them. (workflow docs)
- **Archive** finished workspaces; docs say you can restore later (including chat history). (workflow docs)

### Scripts (`conductor.json`) for reproducible setup and testing

Conductor’s main “automation” primitive is scripts defined in `conductor.json` (scripts + conductor.json docs):

- `setup`: runs on workspace creation
- `run`: runs when clicking the “Run” button
- `archive`: runs when archiving a workspace

Notable details:

- Scripts run in **zsh**. (scripts docs)
- Config scoping options:
  - recommended: check `conductor.json` into git (so it lives in each workspace)
  - alternative: put `conductor.json` in the repo root to apply across all workspaces (conductor.json docs)
- Under the hood, Conductor looks for `conductor.json` in:
  1. the workspace root
  2. the default branch on remote (typically `origin/main`)
  3. the repository root (conductor.json docs)
- Conductor provides stable env vars for scripts:
  - `CONDUCTOR_ROOT_PATH`, `CONDUCTOR_WORKSPACE_PATH`, `CONDUCTOR_WORKSPACE_NAME`
  - `CONDUCTOR_PORT` (first of **10 ports** allocated to a workspace)
  - `CONDUCTOR_DEFAULT_BRANCH` (defaults to `main`) (conductor-env + run scripts guide)
- Run scripts support `runScriptMode: "nonconcurrent"` to kill prior run scripts on start (reduces port/db conflicts). (scripts docs)
- Guidance explicitly warns against backgrounding with `&` because it breaks cleanup; recommends `concurrently` (or similar) so processes share a process group. (multiple processes docs)

### Testing: “Run scripts” vs “Spotlight”

- **Run scripts**: run tests/servers in each workspace, using per-workspace port ranges for concurrency. (testing + run scripts guide)
- **Spotlight testing** (experimental): sync workspace changes back to the repo root so you only run one “expensive-to-start” server/build at a time.
  - turning spotlight off restores the repo root to its original state
  - hot reloading: file watcher → create checkpoint commit → check out in repo root (spotlight testing guide)

### Checkpoints (“turn-by-turn” rollback)

- Checkpoints are automatic, per-turn snapshots of Claude’s changes, with a revert UI affordance on messages. (checkpoints docs)
- Reverting to a checkpoint:
  - **permanently deletes** user+AI messages from that turn onward
  - reverts all code changes made since that user message
  - leaves Claude with “no knowledge” of deleted conversation/changes (checkpoints docs)
- Implementation detail: Conductor configures a **Claude Code hook** to commit the branch state to a **private git ref** before each model response. (checkpoints docs)
- Checkpoints are **Claude Code only**; “exercise caution” if multiple chats run in the same workspace. (checkpoints docs)

### Monorepos + multi-repo linking

- Monorepos: allow selecting “working directories” per workspace; Conductor hides everything else using `git sparse checkout` to reduce agent confusion. (monorepos tips)
- Multiple repos: `/add-dir` links multiple workspaces so an agent in one workspace can access files in others (polyrepo workflows). (multiple repos tips)

### MCP + slash commands piggyback on Claude Code

- Conductor positions MCP as “give Claude Code access to your tools, databases, and APIs.” (MCP docs)
- MCP server setup is via Claude Code CLI (e.g. `claude mcp add …`), not a Conductor-native plugin system. (MCP docs)
- Docs call out Context7 (docs search) and Linear (issue management) as “favorite MCPs”. (MCP docs)
- Custom slash commands are Markdown files in `.claude/commands/` (Claude Code feature surfaced in Conductor). (slash commands docs)

### Changelog-driven UX primitives (not fully documented)

From changelog entries (primarily `0.28.x`):

- **Workspace `.context` directory** for attachments, plans, and notes that are shared across agents but not checked into git.
- **Notes tab** scratchpad; notes can be shared with agents using `<notes>`.
- **Context meter** in the composer indicating when Claude is close to running out of context.
- **“Working directories” selection** UX exposed as a git panel action (maps to sparse-checkout behavior in monorepos docs).

## Execution model / architecture (relevant to Agent Harbor)

- **Desktop app, macOS only** (Windows/Linux “not available yet”). (install docs)
- **No sandboxing**: agents run with the same permissions as your user account and “run directly on your system without sandboxing.” (FAQ)
- **GitHub CLI dependency**: requires `gh auth status` to be logged in (terminal environment). (install docs)
- **Bundled agent binaries**: Conductor ships its own Claude Code and Codex binaries at `~/Library/Application Support/com.conductor.app/bin` and warns not to update or modify them independently. (FAQ)
- **Auth + providers are delegated to the agent CLIs**:
  - uses auth tokens already saved on your machine; can override by setting an API key in Settings → Env (FAQ)
  - supports Claude Code against Bedrock/Vertex/Anthropic-compatible providers (e.g. GLM) by setting Claude Code env vars in Settings → Env (providers guide)
- **Workspace storage locations evolved**:
  - current: workspaces created at `~/conductor/workspaces/` (to avoid nested source dir issues) (nested source dirs docs)
  - legacy (pre-0.25.0): workspaces under `.conductor` inside repo root (nested source dirs + conductor.json docs)

## Privacy / data handling posture

- Chat history stored locally at `~/Library/Application Support/com.conductor.app`; “none of it is stored on our servers.” (privacy docs)
- Stores account metadata (email, GitHub integration install data) in an encrypted Postgres database on Fly. (privacy docs)
- Uses PostHog for analytics (feature events, errors, crash logs); claims no session recordings. (privacy docs)
- Claims “all network traffic goes straight to your model provider” (Anthropic by default; configurable providers). (privacy docs)

## Pricing / packaging

- Conductor states it’s currently **free** and does not make money yet; plans to charge later for collaboration features. (FAQ)
- No public pricing page found. (site inspection)

## Team / credibility signals

From YC Work at a Startup profile:

- YC batch: **S24**; team size listed as **4**; in-person in San Francisco. (<https://www.workatastartup.com/companies/conductor>)
- Founders: Jackson de Campos; Charlie Holtz (CEO; previously growth at Replicate). (<https://www.workatastartup.com/companies/conductor>)

## Agent Harbor learnings (practical)

- **Git worktrees as a first-class “parallelism primitive”**
  - Worktrees make workspace isolation concrete and inspectable, and they surface constraints (one workspace per branch) in a way that users can reason about.
- **A simple, repo-versioned automation surface** (`conductor.json`)
  - Setup/run/archive scripts + stable env vars is a low-friction adoption path that avoids a heavy plugin ecosystem, while still letting teams standardize workflows.
- **Testing UX needs two modes**
  - Per-workspace testing for “normal” repos, plus a “spotlight” sync mode for expensive builds and singletons (ports/DBs) to reduce friction.
- **Turn-indexed rollback is a strong UX primitive**
  - Conductor’s checkpoint model (private refs + message-linked revert) is a concrete instance of “time travel” that doesn’t require full filesystem snapshots.
- **Reducing agent confusion is an explicit feature**
  - Sparse-checkout directory scoping in monorepos is a pragmatic, low-tech way to constrain search/edit behavior.
- **Polyrepo workflows need explicit linking**
  - `/add-dir` provides a “cross-repo view” that avoids forcing everything into a monorepo.

## Open questions / follow-ups

- What does “Conductor will help you fix [failed] checks” actually do (CI log ingestion, rerun strategy, auto-followup prompt, etc.)?
- Archiving vs deletion: scripts docs say archiving deletes workspace dirs, but workflow docs say you can restore later. What is restored (branch checkout only, plus chat history)?
- Checkpoints: how are private refs named/managed, and what are the retention/GC semantics for large repos?
- Codex integration details: does Codex support the same checkpointing / MCP / slash command surface, or is it “chat-only” with file edits?
- Safety rails: is there any Conductor-specific permission gating beyond Claude Code’s own modes, given the “no sandboxing” stance?
