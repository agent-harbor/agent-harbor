# Peter Steinberger: “Just Talk To It” (agentic engineering workflow) — Implications for Agent Harbor

<!-- cspell:ignore Steinberger steipete Vercel Ghostty Wispr Tauri Expo ultrathink jscpd -->

Source (fetched 2025-12-29):

- Post: <https://steipete.me/posts/just-talk-to-it>
- “Edit on GitHub” link (post source):
  <https://github.com/steipete/steipete.me/edit/main/src/content/blog/just-talk-to-it.md>

Published: 2025-10-14 (per page metadata).

## Essence

This is a pragmatic “agentic engineering” workflow write-up from a solo developer who claims agents now write ~100% of his code. The central message is: stop building elaborate harness “charades”; instead, run multiple Codex sessions in parallel, keep changes small (“blast radius”), interrupt early when a run drifts, and use lightweight, model-native primitives (files, CLI tools, tmux) rather than heavy frameworks (plan-mode ceremonies, plugins, MCP schema bloat).

## What the post says (post-first)

### Setup + operating model

- Works solo on a large TS/React codebase (~300k LOC) spanning a Chrome extension, CLI, Tauri desktop, and Expo mobile.
- Uses **Codex CLI** as the daily driver; runs **3–8 agents in parallel** in a grid of terminals.
- Often runs most agents in **the same folder** (rather than per-branch/per-worktree), relying on discipline + atomic commits.

### “Blast radius” as the control knob

He frames work as managing the expected size/impact of a change:

- Prefer multiple small changes (“small bombs”) instead of multiple large changes.
- If a task exceeds expected time/complexity, **interrupt** and request a status update, then steer/abort/continue.
- Ask for options (“give me a few options before making changes”) when uncertain about scope.

### Minimal harness / “just talk to it”

Key posture:

- Codex reads more of the repo up front and follows prompts more reliably; so he uses fewer long “plan documents” and more short prompts (“let’s discuss”, “give me options”).
- He’s skeptical that “hooks” or heavy harnessing truly prevents bad outcomes (“models are clever and will route around it”).

### Practical tactics

- **Atomic commits by agents** and strong instruction discipline to keep history clean.
- **Ability to interrupt**: stop models mid-run; file changes are atomic and can be resumed.
- **Message queueing**: queue follow-up tasks; steer by interrupting when needed.
- **Screenshots as context**: frequently attaches images; claims it helps the model locate UI strings/targets quickly.
- **Background tasks**: because Codex lacks first-class background tasks, he uses **tmux** to run long-lived commands.
- **MCP skepticism**: argues many MCPs are marketing checkboxes; prefer CLIs over MCP schemas to avoid “context tax”.
- **Refactoring as a mode**: spends meaningful time on refactors (duplication, dead code, dependency upgrades) and delegates much of that to agents.
- **Spec-driven development**: downplays long, upfront specs; prefers iterative “watch UI update live and steer” loops, sometimes writing a spec only for tricky parts and getting an external review.

## Workflow (what’s reusable as a primitive)

This is a concrete harness pattern (even if the author dislikes the word “harness”):

1. Run multiple agents concurrently, usually sharing the same working directory.
2. For a change, estimate “blast radius” (files touched, time, risk).
3. Start with conversation prompts (“discuss”, “options”) to bound scope.
4. Execute in small increments; keep commits atomic.
5. Interrupt early if scope explodes; request status; steer or abort.
6. Use screenshots for UI context.
7. Use tmux for any long-running/background command.

## Mechanism (why it works)

- **Parallelism without ceremony**: multiple sessions let you pipeline small tasks; the human becomes the scheduler.
- **Early interruption reduces compounding complexity**: “blast radius” is an anti-doom-loop heuristic.
- **Atomic commits make rollback and review cheap**: reduces the cost of “try N options and keep the best”.
- **Model-native tools reduce context bloat**: CLIs and filesystem artifacts avoid embedding huge tool schemas and outputs.
- **UI-first steering**: screenshots + live feedback tighten the loop and reduce “spec debt”.

## Failure modes / assumptions

- **Shared-folder concurrency hazards**: multiple agents in the same working tree can conflict (staging confusion, dev server state, partially-applied refactors). This relies on strong discipline and is harder in teams.
- **Under-specified changes can create drift**: iterative steering can converge, but may also accumulate architectural debt without explicit checkpoints.
- **“No hooks can stop them” is not a safety strategy**: for enterprise/security contexts, you still need sandbox enforcement and policy controls.
- **Model-specific**: this workflow assumes a high-capability model/harness combination that reads context well and can recover from interruptions.

## Mapping to Agent Harbor

### Alignment

- AH’s core thesis (sandboxed long-running agents + time travel) fits the author’s emphasis on:
  - ability to interrupt,
  - cheap rollback,
  - parallel exploration,
  - minimizing “ceremony” while keeping control.

### Tension

- The author favors “many agents in one folder” to share a single dev server; AH defaults to per-agent isolated workspaces.
- This suggests AH needs a clear story for **fast shared feedback loops**:
  - either support a safe “shared workspace” mode,
  - or make switching between isolated workspaces/dev servers so cheap that isolation doesn’t slow iteration.

### Practical product ideas

1. **“Blast radius” surfaced in the UI**
   - Have the agent estimate expected files touched + time + risk before changes.
   - Detect scope creep (files touched diverge from estimate) and trigger a mandatory “status + re-plan” checkpoint.
2. **Interrupt + status as a first-class control**
   - One-click “interrupt and summarize progress” that produces a compact artifact (what changed, what’s pending, next step).
3. **Atomic commit assist**
   - Provide a built-in “commit only what you changed” workflow that is robust under multi-agent work and filesystem snapshots.
4. **Background task / stuck-process mitigation**
   - AH already targets this; this post reinforces it as a real daily-pain driver.
5. **Context-tax accounting**
   - Show token cost of tool schemas / large tool outputs; prefer CLI + file pointers when possible.

## Competitive read

- Not a competitor; it’s a workflow opinionated by one power user.
- Classification: `workflow/harness patterns`.

## Actionable takeaway

Treat “cheap steering” (interrupt, status, rollback, run N variants) as a first-class UX primitive. The post is a reminder that the winning harness often feels like “no harness”: minimal ceremony, fast iteration, strong rollback, and predictable safety rails.
