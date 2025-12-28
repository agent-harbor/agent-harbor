# Benjamin Anderson “Async Coding Agents ‘From Scratch’” — Implications for Agent Harbor

Source: https://benanderson.work/blog/async-coding-agents/

Related links from the post:
- Thorsten Ball (Amp): “How to Build an Agent” — https://ampcode.com/how-to-build-an-agent
- Destructive Git command guard hooks (Claude Code): https://github.com/Dicklesworthstone/misc_coding_agent_tips_and_scripts/blob/main/DESTRUCTIVE_GIT_COMMAND_CLAUDE_HOOKS_SETUP.md
- CCViewer: https://ccviewer.com

This note summarizes Ben’s post *on its own terms*, then maps it to Agent Harbor (what’s reusable, what’s competitive, what it implies about moats).

## Post-first: what Ben is trying to convey

### Core claim

“Cloud async coding agents” are no longer a durable differentiator because anyone can take best-in-class harnesses (Claude Code / Codex CLI) and wrap them in a simple cloud orchestration layer (Slack trigger + GitHub App token + serverless compute + logs UI). Therefore, “Devin-like” positioning is weaker than it looks unless the product wins on harness quality, models, and workflow UX.

### Why async agents are suddenly more valuable

Ben’s premise is that recent models shift the bottleneck:

- Not “can the agent do the task at all?” (often yes),
- But “how many tasks do I have, and how little time do I have to watch them?” plus
  - task selection and spec quality,
  - context switching without losing intent,
  - regression testing/review.

So lowering the activation energy to spawn background agents matters more now than it did in earlier “may as well try” phases.

### Why existing cloud agents aren’t enough (as framed)

- Hosted web UIs are less hackable/customizable than DIY plumbing.
- Cloud agents often lack correct access to env vars, packages, and bespoke tooling unless carefully set up.
- People still babysit because they don’t trust outcomes; so the value isn’t “cloud”, it’s “workflow + control + observability”.

## The DIY architecture Ben describes (key mechanics)

### Building blocks

- Slack as the trigger (`/agent` command)
- GitHub App for repo access and scoped permissions
- Modal for compute (initially Functions, later Sandboxes)
- Headless Claude Code / Codex (and could extend to Gemini CLI, Amp, OpenCode, etc.)

### Two-tier execution model

1) **Orchestrator container**
- Holds secrets and GitHub access.
- Mints an **ephemeral GitHub token** scoped to *one repo*, with write permissions only if explicitly requested.
- Copies only the necessary model API keys to the runner (avoid cross-provider key leakage).

2) **Agent runner container**
- Either “empty project” (Python `uv`+venv) or cloned repo using the ephemeral token.
- Runs the chosen harness non-interactively.

### What went wrong initially (and what he fixed)

- **No isolated per-agent storage** with Modal Functions → shared volume risk → switched to **Modal Sandboxes**.
- **Command permissions** for Git operations had to be explicitly allowlisted in the harness (Ben shows broad patterns like allowing `git commit/checkout/config/add/push` and relying on token scoping for enforcement).
- Sandbox ergonomics (everything via `.exec(...)`, shell quirks) and the need for `pty=True` to avoid headless Claude Code hanging.

### Observability strategy

- Use harness support for **JSON event streams** instead of raw text.
- Append events to **JSONL** as the agent runs.
- Expose the JSONL via a small HTTP server over an ephemeral tunnel.
- Use **CCViewer** to view Claude Code / Codex traces locally or streamed.

## Implications for Agent Harbor

### Strong alignment (this is basically our thesis)

- **Harness-first, not platform-first**: Ben’s “baseline to beat is Claude Code and Codex” is consistent with AH’s goal of running *multiple* best harnesses in a controlled substrate, instead of reinventing the harness itself.
- **Isolation matters more than ‘cloud’**: per-agent isolated workspaces and careful credential scoping are central to AH (and Ben hit the same wall when volumes were shared).
- **Observability is part of the product**: he built a viewer because “what’s the agent doing?” is essential for trust. AH’s session recording + timeline + time-travel model is a deeper, more general version of the same need.

### What we can directly reuse (product hypotheses)

1) **“Async agent” is an orchestration layer problem**
- A thin “remote trigger” surface (Slack/HTTP) that starts a task and returns a stable “session link” aligns with AH’s Access Point + WebUI/TUI remote mode direction.

2) **Permissioning as layered defense**
- Ben’s approach: (a) GitHub token scoping + (b) harness command allowlists.
- AH can mirror this as: (a) repo/credential scope + (b) sandbox policy + (c) mechanical guards for destructive commands (similar to the linked Claude Code git safety hook).

3) **Structured event streams should be first-class**
- Treat JSONL/typed events as the canonical wire format (not just a display choice), enabling richer UIs, filtering, and “seek to moment” semantics.

### Competitive read (“is this competing with us?”)

Not directly: it’s a DIY pattern, not a product in these materials. The competitive signal is the *moat argument*:

- “Runs in the cloud + Slack + sandbox” is not a differentiator by itself.
- The differentiation must come from:
  - safer isolation and secret handling,
  - better UX for monitoring/intervention,
  - reproducibility/time-travel,
  - integration breadth (agents, tools, MCP, multi-OS),
  - and/or model/harness improvements.

This is supportive of AH’s direction: our core value is **system-level control, safety, and reproducibility**, not merely “hosting an agent”.

## What to do with this in our “agent usage posts” project

This post is a good exemplar of the “App-layer orchestration” category:

- It’s less about prompting tricks and more about *systems*: tokens/permissions/isolation/observability.
- When we process similar posts/tweets, we should tag them as:
  - `orchestration`, `permissions`, `secrets`, `isolation`, `observability`, `async`.

