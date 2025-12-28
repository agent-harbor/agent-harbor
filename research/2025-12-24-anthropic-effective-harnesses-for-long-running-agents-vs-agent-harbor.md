# Anthropic “Effective harnesses for long-running agents” — Implications for Agent Harbor

Source: https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents

This note summarizes Anthropic’s proposed harness pattern for agents that run across many context windows (hours/days) and maps it to Agent Harbor’s product direction (sandboxed execution, time-travel, auditability, multi-agent orchestration).

## What the post says (post-first)

Anthropic frames long-running agents as a “shift change” problem: each session starts with effectively no memory, so agents must leave **durable artifacts** that let the next session re-orient quickly and avoid regressions.

They argue **compaction alone isn’t sufficient**, even with frontier models: without a harness, the agent either (a) tries to one-shot too much and runs out of context mid-implementation, or (b) later declares victory too early after seeing some progress.

Their solution is a **two-prompt harness**:

1) **Initializer agent (first session only)** sets up the environment:

- `init.sh` to (re)start the project and run a baseline smoke test.
- A progress file (`claude-progress.txt`) logging what agents did.
- An initial git commit capturing scaffolding and added files.
- A comprehensive **feature list** expanding the user’s high-level prompt into many end-to-end requirements (they cite 200+ features for a claude.ai clone).

2) **Coding agent (all subsequent sessions)** is instructed to:

- Work **incrementally** (one feature at a time).
- Leave the environment “clean” at session end (merge-ready, orderly, documented).
- Commit changes with descriptive messages and update the progress file.
- Update the feature list only by flipping a boolean (e.g., `passes: false → true`) after verification.

### The feature list file (structured acceptance spec)

They implement the feature list as **JSON**, with each feature described by category/description/test steps and a `passes` boolean. They explicitly instruct coding agents to edit only `passes` and not to remove/reshape features, using strong language (“unacceptable to remove or edit tests…”).

They note an empirical choice: **JSON over Markdown** because the model is less likely to accidentally rewrite/overwrite JSON compared to Markdown.

### Verification: end-to-end testing, not just unit checks

They saw a common failure mode where Claude would mark features done without proper end-to-end testing. For web apps, prompting the agent to use **browser automation tools** (Puppeteer MCP) improved performance by catching bugs not obvious from code alone.

They also call out limitations: e.g., Claude can’t see browser-native alert modals via Puppeteer MCP, so modal-dependent features can be buggier.

### “Getting up to speed” session ritual

They recommend a consistent “start-of-session” ritual that saves tokens and reduces flailing:

1. Run `pwd` (know the editable scope).
2. Read progress file + git log.
3. Read feature list; pick the highest-priority failing feature.
4. Run `init.sh` and a baseline E2E smoke test to ensure the app isn’t already broken; if broken, fix first, *then* proceed.

They include a table mapping four failure modes to harness behaviors:

- Premature victory → feature list file + read it at session start + pick one feature.
- Messy/buggy state → git commits + progress notes + baseline tests at start + commit/update at end.
- Marking done prematurely → self-verify; only flip to passing after careful testing.
- Wasted time figuring out how to run app → `init.sh` and read/run it.

Finally, they flag open questions: whether a single general coding agent is best across contexts vs a multi-agent setup (tester/QA/cleanup specialists).

## Mapping to Agent Harbor

Agent Harbor already targets long-horizon autonomy (“secure YOLO mode for hours”) and recovery (“time-travel” via recordings + snapshots). Anthropic’s post describes the **task-level harness layer** that sits on top of those infrastructure primitives.

### Strong alignment

- **Artifacts as continuity:** Agent Harbor’s specs already emphasize progress artifacts (`*.status.md`, structured JSON) and session recording. Anthropic’s harness shows a simple, high-leverage bundle: feature checklist + progress log + git commits + reproducible start script.
- **Avoiding jagged long-loop failures:** Their two failure modes (“one-shot then run out of context”, “declare victory”) are exactly what AH’s time-travel is meant to mitigate, but the harness reduces the frequency of needing time-travel by constraining sessions to incremental, verifiable work.
- **Verification-first:** “Don’t mark complete without E2E verification” matches AH’s tests-as-spec framing; their Puppeteer MCP example is a concrete pattern for pushing verification to the boundary (how a user experiences the app).

### How this composes with AH’s differentiators

- **Sandbox + init scripts:** `init.sh` fits naturally into an AH workspace. With sandbox isolation, the harness can safely run servers/tests without requiring user approvals for each command.
- **Time-travel + git commits as complementary checkpoints:** Anthropic uses git commits to revert bad changes. AH can keep that (it’s cheap and informative) while also offering finer-grained restore points via FS snapshots + timeline seeking. Git is a semantic history; time-travel is a deterministic replay + state restore mechanism.
- **Multi-agent architecture:** Anthropic explicitly raises the question; AH can operationalize it by running specialist agents in parallel in isolated workspaces (e.g., “tester agent” only verifies + files bugs; “cleanup agent” formats/docs; “implementer agent” codes), then merge via diffs/verifiers.

## Competitive read

This is not a competing product so much as a **reference harness pattern** for long-running agent workflows. Anthropic’s Agent SDK provides the agent loop + compaction; Agent Harbor provides the execution substrate + isolation + reproducibility + session time-travel. The harness elements described here are additive and portable: they can be templated and offered as defaults in AH for any supported agent runner/provider.

## Actionable takeaways for Agent Harbor

- Provide an optional **“initializer harness step”** for new tasks that generates:
  - `init.sh` (start services + baseline smoke test),
  - a structured progress file,
  - an acceptance checklist (feature list) that starts fully failing,
  - and an initial commit / checkpoint.
- Prefer **structured checklists (JSON)** for “what’s left” because agents are less likely to corrupt them; only allow toggling pass/fail status.
- Enforce a **session ritual**: re-orient (git log + progress) → run baseline smoke test → fix regressions → implement exactly one feature → verify E2E → commit + update artifacts.
- Treat “verification tools” (browser automation, integration harnesses, replayable scripts) as first-class: they’re often the difference between “looks right” and “works”.
- Consider productizing **specialist multi-agent roles** (implementer/tester/cleanup) and connecting them with AH’s isolation + diff/trace/time-travel surfaces.

