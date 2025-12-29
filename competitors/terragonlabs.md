# Terragon Labs (`terragonlabs.com`) — Competitor Notes

<!-- cspell:ignore terragon terragonlabs terry codex opencode browserbase context7 github mcp pwa haiku sonnet opus grok qwen kimi glm bashrc wsl pnpm buildx docker-compose ssh gnupg -->

Sources inspected (fetched `2025-12-29`):

- Product site: <https://www.terragonlabs.com/>
- Docs: <https://docs.terragonlabs.com/>
  - Welcome: <https://docs.terragonlabs.com/docs>
  - Tasks (overview + sub-pages):
    - <https://docs.terragonlabs.com/docs/tasks>
    - <https://docs.terragonlabs.com/docs/tasks/creating-tasks>
    - <https://docs.terragonlabs.com/docs/tasks/task-follow-ups>
    - <https://docs.terragonlabs.com/docs/tasks/slash-commands>
    - <https://docs.terragonlabs.com/docs/tasks/draft-tasks>
    - <https://docs.terragonlabs.com/docs/tasks/scheduled-tasks>
    - <https://docs.terragonlabs.com/docs/tasks/retry>
  - Automations: <https://docs.terragonlabs.com/docs/automations>
  - GitHub integration: <https://docs.terragonlabs.com/docs/integrations/github-integration>
  - Slack integration: <https://docs.terragonlabs.com/docs/integrations/slack-integration>
  - CLI + MCP: <https://docs.terragonlabs.com/docs/integrations/cli>
  - Environment setup:
    - <https://docs.terragonlabs.com/docs/configuration/environment-setup>
    - <https://docs.terragonlabs.com/docs/configuration/environment-setup/sandbox>
    - <https://docs.terragonlabs.com/docs/configuration/environment-setup/setup-scripts>
    - <https://docs.terragonlabs.com/docs/configuration/environment-setup/environment-variables>
  - MCP setup: <https://docs.terragonlabs.com/docs/configuration/mcp-setup>
  - Custom system prompts: <https://docs.terragonlabs.com/docs/configuration/custom-system-prompts>
  - Git checkpointing: <https://docs.terragonlabs.com/docs/configuration/git-checkpointing>
  - Security & permissions: <https://docs.terragonlabs.com/docs/security-permissions>
  - Agent providers:
    - Claude Code: <https://docs.terragonlabs.com/docs/agent-providers/claude-code>
    - OpenAI Codex: <https://docs.terragonlabs.com/docs/agent-providers/codex>
- Policies:
  - Privacy policy: <https://www.terragonlabs.com/privacy>
  - Terms of service: <https://www.terragonlabs.com/terms>

## What they lead with (product angles)

- **One-liner**: run AI coding agents in **cloud sandboxes** and get back **pull requests** ready for review.
- **Async parallelism**: “delegate to AI” and run multiple tasks concurrently (dashboard concept + pricing anchored on “concurrent tasks”).
- **Provider/agent choice**: pick from multiple “agent providers” (Claude Code, OpenAI Codex, OpenCode, Gemini CLI, Amp) and connect either a subscription or API key.
- **PR-centric workflow**: “prompt → agent → PR” is the primary value prop and review loop.
- **Integrations-first delegation**: GitHub `@terragon-labs`, Slack `@Terragon`, and CLI (`terry`).
- **Automation**: event-triggered and scheduled automations that create tasks.
- **Mobile access**: works in mobile browser or PWA so you can queue work from your phone.

## Core workflow primitives (UX + harness)

### Tasks as the unit of work

- A **task** is a conversation with an agent scoped to a specific **GitHub repo + base branch**, running in its own sandbox (`docs/tasks`).
- Tasks expose **status**, **PR state**, and (if PR exists) **CI status** (`docs/tasks/managing-tasks`).
- Task lifecycle includes:
  - **Queued follow-up messages while running**: additional messages queue and execute after the agent completes its active work (`docs/tasks/task-follow-ups`).
  - **Follow-up tasks after completion**: creates sub-tasks for next steps (currently **Claude Code only**) (`docs/tasks/task-follow-ups`).
  - **Retry**: restart a task with improved prompt/context; archives original task (`docs/tasks/retry`).
  - **Draft tasks**: save prompts as drafts and run later (`docs/tasks/draft-tasks`).
  - **Scheduled tasks**: run once at a specific time; distinct from recurring automations (`docs/tasks/scheduled-tasks`).

### Prompt UX: context injection

- **File mentions** with `@` autocomplete and inlined context (`docs/tasks/creating-tasks`).
- **Attachments**: images/PDF/text files up to 10MB each (`docs/tasks/creating-tasks`).
- **Voice input**: dictate prompts (`docs/tasks/creating-tasks`).
- **URLs**: include links as context (`docs/tasks/creating-tasks`).
- **Multi-agent mode**: run multiple agents for the same prompt to compare approaches (`docs/tasks/creating-tasks`).

### Slash commands

- Cross-agent built-ins: `/clear`, `/compact` (`docs/tasks/slash-commands`).
- Custom slash commands: available only when the underlying agent supports them (notably Claude Code) (`docs/tasks/slash-commands`, `docs/agent-providers/claude-code`).

## Git + PR model (how they ship work)

### Git checkpointing

Git checkpointing is a first-class safety harness (`docs/configuration/git-checkpointing`):

- **Default branch protection**: tasks create new branches by default.
- **Automatic commits + PR**: on completion, Terragon commits changes with descriptive messages and opens a PR.
- **Diff tracking**: “captures and stores git diffs to track changes between checkpoints”.
- **Auto-recovery**: on commit/push failure, it can retry by sending a follow-up message to the agent.
- **Disable per task**: UI toggle; if disabled you may commit directly and PRs won’t be automatically created.

### GitHub mentions (`@terragon-labs`)

- Mentioning `@terragon-labs` on GitHub creates tasks (`docs/integrations/github-integration`).
- UX feedback: Terragon reacts with an “eyes” emoji to acknowledge.
- **Default behavior**: single task per PR/issue; repeat mentions become follow-up messages.
- **Alternate behavior**: global setting to “create a new task on every mention”, which creates a new sandbox + timeline each time.

**Model selection from GitHub comments** (`docs/integrations/github-integration`):

- Supports specifying model in comment, e.g. `@terragon-labs [sonnet] ...`.
- Priority includes: explicit in comment → GitHub Mention automation → user default → last model in task.
- Notes that model spec is constrained by agent provider (e.g. a Claude Code task ignores `[gpt-5.1]`).

**PR creation behavior** (`docs/integrations/github-integration`):

- Creates branch + commits, and opens PR with:
  - “comprehensive description”
  - “test plan checklist”
  - co-author attribution to “Terry”
  - links back to Terragon task

**CI-loop affordances** (`docs/integrations/github-integration`):

- When checks fail: “Fix it” button adds a follow-up message to investigate/fix CI.
- When draft PR has passing checks: “Ready for review” button.

## Tech stack angles (execution + operational reality)

### Cloud sandbox execution model

From docs (`docs/security-permissions`, `docs/configuration/environment-setup/sandbox`):

- Each task runs in an **isolated sandbox**.
- Sandboxes are **ephemeral**; inactive sandboxes can be **hibernated** and resumed.
- Sandbox specs (documented baseline): **2 CPU**, **4GB RAM**, **20GB disk**, **Ubuntu 24.04**.
- Pre-installed tooling includes:
  - Languages: Python 3, Node.js 22, PHP, Bun, Rust
  - Package managers: npm, pnpm, bun, pip, Composer, cargo
  - Dev tools: GCC, Docker CE (compose + buildx), GitHub CLI (`gh`), `curl`, `unzip`, `gnupg`
- “Latest version of Claude Code CLI” and “Codex CLI” are included.

### Environment customization

Terragon supports per-repo “environments” that are user-scoped (`docs/configuration/environment-setup`):

- **Setup scripts**:
  - Run on every sandbox start; 15-minute timeout.
  - Agent runs in a Bash shell where `~/.bashrc` is sourced.
  - Two sources:
    - Environment-specific script (private to user)
    - Repository script `terragon-setup.sh` at repo root (versioned, shared)
  - Can skip repository setup via UI toggle (“Skip Repository Setup”).

- **Environment variables**:
  - Global (all repos) + repository-specific (overrides global).
  - Import from `.env` content.
  - Default env vars include `TERRAGON=true` and `GH_TOKEN` for `gh` auth (overridable).

### MCP support

- Supports MCP server configuration via JSON (`docs/configuration/mcp-setup`).
- Supported MCP server types: **command-based**, **HTTP-based**, and **SSE-based**.
- Codex-specific limitation: “Codex agent only supports command-based MCP servers”.
- Playwright MCP note: “not currently supported”; recommends using a hosted browser MCP such as Browserbase.

### CLI (`terry`) + MCP

- CLI is Node-based: requires macOS/Linux/WSL + Node 18+ and npm (`docs/integrations/cli`).
- Install: `npm install -g @terragon-labs/cli`.
- Auth flow: `terry auth` opens browser and stores token in `~/.terry/config.json`.
- `terry create` supports:
  - choosing repo/branch
  - no-new-branch
  - selecting model
  - “plan mode” vs “execution mode” (noted as Claude Code-only)
  - daily limit: 50 tasks per user.
- CLI can also act as an MCP server (“Terry CLI & MCP”), implying local tooling can drive/augment Terragon tasks.

## Security / privacy posture

### Claimed safeguards (docs)

Security page highlights (`docs/security-permissions`):

- “We do not train on your codebase”.
- Repo/code access is “ephemeral and tied to your specific tasks”.
- GitHub scope claims:
  - Can: clone repos you granted, create branches/commits, open PRs, read issues/PR comments.
  - Cannot: access repos without permission, push to protected branches, access code outside task execution.
- Prompt injection posture:
  - execution sandboxing
  - short-lived (24h) API keys for sandbox↔server auth
  - thread isolation
  - user-scoped operations
  - explicit author allowlisting for automations (defaults to triggering only on your own PRs/issues)
- User best practices emphasize: don’t use production keys, restrict who can trigger automations, limit MCP permissions.

### Data collection signals (privacy policy)

Privacy policy summary (`terragonlabs.com/privacy`):

- Collects non-personal/session data including IP (rate limiting), user agent, session tokens, usage metrics.
- Stores device preferences (selected model/repo/branch/timezone/UI state/git checkpointing) via cookies/local storage.
- States “no browser fingerprinting or cross-site tracking pixels”.
- OAuth identity data includes name, email, GitHub account ID, Slack user ID (if enabled).
- Stores encrypted credentials/tokens for integrations and model access.
- Shares data with service providers and integration/OAuth providers (GitHub, Slack, OpenAI, Claude, Gemini, Amp).

## Pricing / packaging

From pricing page (`terragonlabs.com`):

- **Core**: $25/month
  - Hosted sandboxes (2 CPU, 4GB RAM)
  - 3 concurrent tasks
  - 5 automations
  - GitHub + Slack integration
  - Connect ChatGPT or Claude subscription
- **Pro**: $50/month
  - 10 concurrent tasks
  - Unlimited automations
  - “Larger sandboxes” (coming soon)
  - “REST API access” (coming soon)
- **Enterprise** (contact)
  - “Bring Your Own Sandboxes”
  - team automations/environments
  - custom integrations

## Team / credibility signals

- Company: “Terragon Labs Inc.” with Delaware address + phone listed in policy docs (`terragonlabs.com/privacy`, `terragonlabs.com/terms`).
- Product appears to be closed-source; docs emphasize orchestrating third-party agent CLIs rather than building a proprietary agent from scratch.

## Agent Harbor learnings (practical)

- **Treat “PR as the artifact”**: make “prompt → PR” the default path, and attach verification artifacts (tests, logs, traces) to reduce review cost.
- **Checkpointing is a UX primitive**: the “git checkpointing” toggle is a concrete operator safety rail; AH can map this to stronger primitives (snapshots + reversible diffs) while keeping the simple mental model.
- **Single-thread vs per-mention tasks**: their default “one task per PR/issue” keeps context consolidated; the opt-in “new task per mention” supports parallelism at the expense of duplicated work.
- **CI-driven follow-ups**: “Fix it” button for failing CI is a strong loop closure. AH can generalize to “fix failing checks” for any verification gate (unit tests, lints, mutation score, etc.).
- **Environment-as-config**: repo+user scoped env variables + setup scripts + MCP config is a practical pattern for reliable automation.
- **Prompt injection mitigations**: author allowlisting for event triggers is an easy-to-explain baseline safety measure for “agent runs on external inputs”.

## Open questions / follow-ups

- What is the retention model for stored diffs/logs/PR descriptions vs “ephemeral code access” claims?
- What controls exist for network egress from sandboxes (allowlists, proxies, or audit logs)?
- How configurable are:
  - branch naming
  - commit message templates
  - PR description templates (especially the “test plan checklist”)?
- How does “Bring Your Own Sandboxes” work operationally (VPC/VPN, secrets, compliance boundaries)?
- What is the exact scope and UI surface for the “Terry CLI as MCP server” mode (which MCP tools/resources are exposed)?
