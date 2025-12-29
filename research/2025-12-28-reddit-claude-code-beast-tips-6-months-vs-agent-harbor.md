# Reddit (r/ClaudeAI): “Claude Code is a Beast — Tips from 6 Months of Hardcore Use” — Implications for Agent Harbor

Sources:

- Post: <https://www.reddit.com/r/ClaudeAI/comments/1oivjvm/claude_code_is_a_beast_tips_from_6_months_of/>
- Companion repo referenced by the author: <https://github.com/diet103/claude-code-infrastructure-showcase>

This note summarizes the author’s “Claude Code at scale” workflow (skills + hooks + docs + reviews), then maps the ideas to Agent Harbor’s harness direction (secure long-horizon autonomy, verification scaffolding, time-travel/forking, and multi-agent orchestration).

## What the post says (post-first)

### Core framing: “don’t vibe-code — plan, review, iterate”

The author positions Claude Code as an extremely capable but fallible junior engineer:

- Output quality varies (randomness + literal prompt interpretation). You often need to **re-prompt/branch** to get a better trajectory.
- If Claude is stuck on something you can fix quickly, **step in and do it** instead of spending 30 minutes “teaching” the model.
- Get best results by **planning → implementing in chunks → reviewing → iterating** (not “one giant prompt then hope”).

### Skills are valuable, but “skills don’t activate” unless you force it

The author invested heavily in “skills” (portable best-practice documents) but found they often weren’t used automatically. Their solution is to use hooks to:

- detect prompt intent and context,
- determine which skill(s) apply,
- inject a structured “use these skills” reminder into the model context _before_ the model starts answering.

They later refactor skills following Anthropic guidance:

- keep the main `SKILL.md` under ~500 lines,
- push deeper detail into smaller resource files (progressive disclosure),
- improve token efficiency and reduce “monolith guidance” failures.

### Separate “how to write code” from “how this project works”

They describe a doc split that prevents one file from becoming a junk drawer:

- **Skills** = reusable coding standards and patterns.
- **CLAUDE.md** = project-specific commands, quirks, and “how this repo works” (kept intentionally small).
- Additional per-repo docs for architecture, troubleshooting, etc.

### Dev docs system: durable per-task artifacts that survive compaction

A main tactic for long-horizon continuity is creating a per-task directory with three files:

- `<task>-plan.md` (accepted plan)
- `<task>-context.md` (key files/decisions, session progress)
- `<task>-tasks.md` (checkbox progress)

They generate these from planning output, keep them updated, and “refresh” them before compaction so a new session can resume with a simple “continue”.

### Hooks pipeline: “no errors left behind” (and a caution about token blow-ups)

They layer multiple hooks to keep the agent honest and reduce “hidden broken state”:

- **Post-tool-use tracker** after each write/edit: record which files were modified and which repo they belong to.
- **Stop hook** after a response: run builds / type checks for affected repos; surface errors immediately; escalate to a dedicated error-fixer subagent if there are many.
- **Error-handling reminder**: detect risky patterns and ask the agent to self-check (e.g., “did you add Sentry capture?”).
- **Auto-formatting**: initially they auto-ran Prettier, but later recommended removing it because formatting edits can trigger large `<system-reminder>` diffs that consume massive context tokens.

### PM2 for multi-service logs: enable autonomous debugging

For a multi-microservice setup, they switched to PM2 so Claude can:

- tail service logs (`pm2 logs ...`),
- restart services (`pm2 restart ...`),
- debug issues without humans copy/pasting logs.

### “Army of specialized agents” + slash commands

The author uses many focused subagents (planning, code review, auth testing, build error resolution, doc generation, web research, etc.) and wraps recurring prompts into **slash commands** (e.g., “create dev docs”, “update dev docs”, “code-review”, “build-and-fix”, “test route”).

The emphasis is on:

- narrowly-scoped roles,
- explicit return format expectations (“what did you change?”),
- repeatable workflows via commands rather than retyping instructions.

## Deep dive from the companion repo (what’s actually implemented)

The referenced repo is a “reference library” with concrete hook and skill patterns:

- Two “essential” hooks the author claims work out of the box:
  - `UserPromptSubmit`: a **skill activation prompt** hook that suggests skills based on the prompt (keyword + regex intent matching) via `skill-rules.json`.
  - `PostToolUse`: a **file edit tracker** that logs edited files and infers which “repo” was touched (monorepo-friendly).
- Example “Stop” hook: `stop-build-check-enhanced.sh` that:
  - reads the affected repos list,
  - runs `tsc --noEmit` per repo,
  - aggregates errors,
  - emits a structured error report (and suggests a specialized resolver agent if errors are large).
- `skill-rules.json` shows a useful “harness primitive”:
  - configurable trigger rules (keywords + intent regex + file path/content patterns),
  - priorities (“high/medium/low”),
  - a notion of enforcement levels (suggest/block/warn) even if not fully implemented in the hook code.

This is effectively a lightweight policy + routing layer sitting “next to” the agent: detect situation → inject guidance → run checks → escalate to a specialist agent.

## Mapping to Agent Harbor

### Strong alignment: the post is “harness thinking”

Most of the author’s practices are not “model tricks”, they’re **workflow/harness primitives**:

- **Durable memory artifacts** (dev docs) to defeat context resets.
- **Policy routing** (skill triggers) to keep the agent in the right mode.
- **Continuous verification** (build/typecheck gates) to prevent silent drift.
- **Specialist routing** (reviewer/error-fixer/tester) instead of one agent doing everything.

This overlaps heavily with Agent Harbor’s stated direction:

- secure long-horizon “YOLO mode” with stuck-process mitigation,
- time-travel/forking to recover from wrong turns,
- auditability and orchestration for many agents.

### Product opportunities for AH (concrete)

- **First-class “session memory packets”**: auto-generate and require per-task artifacts (plan/context/tasks) similar to dev docs, but integrated with AH’s `.status.md` and run history.
- **Hook-like quality gates without vendor lock-in**: run “Stop-style” checks in the harness based on observed file writes/commands (AgentFS + tracing can supply the “edited files” list).
- **Token-economical feedback channels**: prefer structured summaries + external logs over dumping large diffs into agent context (mirrors the Prettier/system-reminder warning).
- **Policy/routing engine**: a general “rules” layer (prompt intent + file patterns + command patterns) that selects:
  - which guidance to inject,
  - which verifier to run,
  - which specialist agent to dispatch.

### Where it doesn’t map cleanly

- Claude Code hooks run _inside_ Claude Code’s own tool protocol; AH may need equivalent signals from command tracing + filesystem overlay rather than Edit/Write tool events.
- Some optimizations are specific to TypeScript monorepos (PM2 + `tsc` checks) and should be templated, not hard-coded.

## Competitive read

- Not a competitor. It’s a high-signal “power user” workflow writeup + a public reference library.
- Classification: `workflow/harness patterns` (valuable for AH product and prompt/harness design).

## Actionable takeaways for Agent Harbor

- Treat **auto-verification and escalation** (“no errors left behind” + dispatch to a specialist) as a core harness primitive.
- Make **durable, structured task memory** mandatory for long runs (plan/context/tasks), and integrate it tightly with time-travel/forking.
- Provide a **rules-based router** for “what guidance/checks/agents to use next,” fed by observed edits/commands, not just user prompts.
- Avoid “helpful automation” that explodes context (formatting/diff spam); move high-churn operations to out-of-band steps and feed the agent summaries.
