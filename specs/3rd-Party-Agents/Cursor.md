# Cursor GUI — Integration Notes

## Overview

- Website: <https://cursor.sh>
- Version tested: 3.11.19
- Short description: Cursor is an AI-powered code editor fork of VS Code. The GUI launcher (`ah cursor`) opens the editor natively bound to the current branch workspace.

### Task start-up commands

Canonical invocations for starting tasks with the Cursor GUI launcher:

- GUI (opens a new Cursor window on the branch workspace):
  ```bash
  ah cursor-gui "Refactor the database queries"
  ```
- Headless CLI (`cursor-agent`):
  ```bash
  ah cursor "Refactor the database queries"
  ```

`ah cursor` drives the headless **CLI**; the GUI launcher is `ah cursor-gui`.
`ah cursor-cli` is a visible alias of `ah cursor` that the REST task executor
emits.

### Window Isolation and Project Routing

Agent Harbor guarantees workspace isolation for Cursor GUI sessions by:

- Spawning `cursor -n <workspace>` to force a NEW window. A reused window would
  bind the session to whatever workspace that window already had open.
- Waiting for a window that belongs to **this** workspace before delivering
  anything, via `ah desktop windows`. Identity comes from the window's
  `AXDocument` (a `file://` URL), not its title: two branches of one repository
  produce windows with identical basenames, so title matching would silently
  deliver the prompt into the wrong branch.
- Refusing to proceed when several windows match, rather than guessing which
  one owns the session.

### Prompt Handover & Automation

The starting prompt is pre-filled via the official deeplink:
`cursor://anysphere.cursor-deeplink/prompt?text=...&workspace=...`

Two properties of Cursor's handler shape this path:

- **It only pre-fills; it never submits.** That is deliberate — a URL handler
  that could make an agent act would be a remote-code-execution vector — so the
  final submit is performed through desktop automation (`ah desktop key`).
- **It rejects some prompts silently.** Any `.env` mention, several
  exfiltration patterns, and a ~10 kB URL cap cause the handler to do nothing
  at all, with no error. Agent Harbor therefore _pre-checks_ the prompt against
  a mirror of those rules and routes rejected prompts to the typing fallback,
  rather than firing a deeplink that leaves the composer empty.

The `workspace=` parameter is an undocumented routing hint matched on
_basename_, and it falls back to the current window on no-match. It is an
optimization only — never the isolation mechanism.

Focus is re-verified immediately before the submit: focus can move between
delivery and submission, and submitting into whatever then holds focus is
exactly what the verification exists to prevent.

### Extensions Compatibility

- **MCP**: delivered by Shared Agent Configuration delivery. Under a home of
  the session's own, `~/.cursor/mcp.json` is written only when it is not
  there yet (delivery rule 2), and removed at teardown. Otherwise the
  workspace's `.cursor/mcp.json` is created only when it neither exists nor
  is tracked: created exclusively, excluded from git for the session, and
  removed at teardown. An existing file is never rewritten; each server is
  then reported `unsupported` (`location-occupied`).
- **Rules**: Written to the workspace `.cursor/rules/` directory as `.mdc`
  files (see [Rules](#rules)); the Agents Window ignores `.md` files there.
- **Skills**: the Cursor application reads skills only from the home
  (`~/.cursor/skills/<name>/SKILL.md`, `~/.agents/skills/`; the release
  measured is recorded in `crates/ah-agents/src/cursor_gui_app.rs`). They are
  delivered only under a home of the session's own; with the user's own home,
  which is every production launch, each skill is reported
  `unsupported` (`no-session-private-location`) and nothing is written. A
  skill is never written as a rule. (The Agents Window's documentation also
  names `.agents/skills/` and `.cursor/skills/` in the project; see
  [Cursor-CLI.md § Skill Files](Cursor-CLI.md#skill-files).)

### Rules

Cursor is now **Grok Build** (renamed 2026-11-30) and the IDE is the "Agents
Window"; its paths stay `.cursor/` and `~/.cursor/`. Source for this section:
<https://docs.grok.com/build/agents-window/rules>, checked 2026-12-04.

- Project rules live in `.cursor/rules/**/*.mdc` (nested folders allowed).
  The Agents Window **ignores `.md` files** there, so a rule Agent Harbor
  writes must use the `.mdc` extension.
- `.mdc` frontmatter: `description`, `globs` (comma-separated), `alwaysApply`.
  The four rule types follow from it: Always (`alwaysApply: true`), Apply
  Intelligently (`description` only), Specific Files (`globs`), Manual
  (invoked as `@rule-name`).
- `AGENTS.md` at the root and in subdirectories is read too; nested files
  combine and the more specific one wins. The legacy `.cursorrules` is still
  read.
- User Rules live in the settings UI; `~/.cursor/rules/*.mdc` is read only by
  self-hosted workers. Team Rules come from the dashboard.

### Remote LLM proxy

Remote LLM proxy mode refuses a `cursor-gui` launch (decision Q47,
[Remote-LLM-Proxy-Cursor.md § The Cursor GUI](../Remote-LLM-Proxy-Cursor.md#the-cursor-gui-decision-q47)):
`cursor -n` hands the window to the running Cursor application, whose network stack, trust
store and login (its own `state.vscdb`, which it refreshes itself) are not the launch's to
route. List `cursor-gui` in `llm-proxy.direct-agents` to launch it directly; the headless
CLI (`ah cursor`) is served by the proxy.
