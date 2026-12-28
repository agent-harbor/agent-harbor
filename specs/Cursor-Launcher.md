# Cursor Launcher

Status: RESEARCH — verified findings from a live inspection on macOS
against Cursor 3.11.13 and cursor-agent (nix, unstable-2026-04-08),
2026-07-13. Implementation is planned in
[Cursor-Launcher.milestones.org](../milestones/Cursor-Launcher.milestones.org).

The requirements common to all GUI-IDE launchers — branch-exec
composition, window isolation, and desktop-automation submit — are
specced once in
[Antigravity-Launcher.md → Shared GUI-IDE launcher concerns](Antigravity-Launcher.md#shared-gui-ide-launcher-concerns)
and apply here in full.

## Overview

Cursor offers two integration surfaces, and AH uses both:

- **GUI path** (the founder flow): `ah branch create --exec -- ah
cursor "<prompt>"` opens a **fresh** Cursor window on the branch
  workspace, pre-fills the agent prompt via the official deeplink, and
  performs the final submit through AH desktop automation — because
  Cursor deeplinks deliberately **never auto-execute** (a security
  posture adopted after prompt-injection attacks against IDE
  deeplinks; the deeplink handler even content-filters the prompt, see
  below).
- **Headless path**: `cursor-agent` is Cursor's official headless
  agent CLI — initial prompt as argv, `--workspace <path>`,
  streamed JSON events, resumable sessions. It is the fully
  programmable adapter (closest to how AH drives CLI agents) and the
  session it creates can later be picked up interactively.

## Verified surfaces (Cursor 3.11.13, macOS)

### GUI launcher CLI

`/Applications/Cursor.app`; launcher `/opt/homebrew/bin/cursor`
(VS Code-style). Relevant verified flags: positional folder paths,
`-n/--new-window`, `-r/--reuse-window`, `--user-data-dir <dir>` ("Can
be used to open multiple distinct instances"), `--profile <name>`,
`--wait`, `--chat` ("Open a standalone chat window without the full
IDE"), and `--add-mcp <json>` ("Adds a Model Context Protocol server
definition to the user profile, or workspace or folder when used with
--mcp-workspace"). `product.json` sets `urlProtocol: "cursor"` and the
app registers the `cursor://` URL scheme.

### The prompt deeplink

Official deeplink:
`cursor://anysphere.cursor-deeplink/prompt?text=<url-encoded>` (an
`https://cursor.com/link/…` web base also exists per Cursor's docs).
It opens the agent pane with the prompt **pre-filled, not submitted**.

The handler is the built-in `cursor-deeplink` extension
(`Contents/Resources/app/extensions/cursor-deeplink`). Verified from
its bundled source (`dist/main.js`, v3.11.13):

- **Parameters**: `text` (required), `mode` (optional), and an
  **undocumented `workspace=<name>`** parameter.
- **Workspace routing**: when `workspace` is given, the handler
  compares it (case-insensitively) against the current window's
  workspace **basename** (workspace file or first folder). On
  mismatch it invokes an internal `deeplink.routeToWorkspaceName`
  command to find a window whose workspace basename matches; if none
  is found it logs a warning and **continues in the current window**
  — i.e. the fallback silently delivers to the wrong window. AH must
  therefore treat
  `workspace=` as an optimization, never as the isolation guarantee;
  the guarantee comes from the shared focus-verification step.
- **Validation & content filter**: the text is rejected if empty, if
  it contains control/format characters, or if
  `21 + encodeURIComponent(text).length > 10000` (an effective
  ~10 kB URL cap; Cursor's docs state 8000 characters). Additionally
  a **prompt content filter** rejects texts matching exfiltration
  patterns — including any mention of `.env` (`/\.env(\b|\W)/` after
  lower-casing, double URL-decoding, and base64-decoding
  space-separated tokens) and patterns like `read….env….print` /
  `cat….ssh/id_rsa`. Legitimate AH task prompts (e.g. "add
  `.env.example`") **will be rejected**; the launcher needs a
  detected fallback (desktop-automation typing into the composer, or
  the headless path).
- On success the handler executes the internal
  `deeplink.prompt.prefill` command with `{text, mode}` — prefill
  only; submission is left to the user (or, for AH, to `ah desktop`).

### The headless `cursor-agent` CLI

Verified flags/commands: initial prompt as argument;
`--api-key`/`CURSOR_API_KEY`; `-H/--header 'Name: Value'` (custom
headers on agent requests — potentially useful for test
correlation); `-p/--print` with `--output-format text|json|stream-json`
and `--stream-partial-output`; `--mode plan|ask`; `--resume [chatId]`;
`--continue`; `--model`; `--list-models`; `-f/--force` / `--yolo`;
`--sandbox enabled|disabled`; `--approve-mcps`; `--trust` (headless
workspace trust); `--workspace <path>`; `-w/--worktree [name]`
(isolated git worktrees at `~/.cursor/worktrees/<repo>/<name>` —
note: AH branches already provide isolation, so AH passes
`--workspace <exec_path>` and does **not** use `--worktree`);
subcommands `create-chat` (returns a chat id), `ls`, `resume`,
`login`/`logout`/`status`, `mcp`, `about`.

Agent Harbor never adds `--approve-mcps` itself. A person who wants it passes
it after `--`; like every argument there, it reaches the Cursor CLI unchanged.
A launch's MCP servers are not only those of its session: the Cursor CLI also
reads the project's `.cursor/mcp.json` and the servers already in the
`~/.cursor/mcp.json` of the home it runs with.

Backend: requests go to Cursor's proprietary backend
`https://api2.cursor.sh` (hardcoded in the bundled JS; a
`api2direct.cursor.sh` rewrite exists for the cloud surface). **No
environment/config override of the backend URL was found** — an
important constraint for proxy-based testing (below).

### On-disk state

`~/.cursor/` holds `agents/`, `projects/` (per-window workspace
state), `extensions/`, `plugins/`, `skills-cursor/` (bundled skills —
relevant to Extensions), and `cli-config.json` (cursor-agent permissions
allowlist, `approvalMode`, `sandbox.mode`, network settings). MCP
config locations per Cursor's docs: `~/.cursor/mcp.json` (global) and
`.cursor/mcp.json` (per-project); neither exists until configured
(absent on this machine), and `cursor --add-mcp` writes the
user-profile equivalent.

## The Cursor GUI under SAC-M9

The principles the Cursor GUI launcher follows since SAC-M9 (2026-12-18).
What was measured, and on which release, is in the code that depends on it:
`crates/ah-agents/src/cursor_gui_app.rs` (module documentation and its
constants), `command_sites` and `rule_sites` in
`crates/ah-agents/src/agent_config/`, and the facet's
`CURSOR_GUI_MEASURED_VERSION` record
(`crates/ah-scenario-format/src/agent_question/config_facet.rs`).

### Finding the application

Cursor is also distributed under other names ("Grok Build"), so the launcher
finds the application by its bundle identifier, never by one name
(`cursor_gui_app::locate`). Only an installed application counts: a bundle
whose real path, every symbolic link resolved, lies directly in the system's
`/Applications` or the user's `~/Applications`, owned by root or the user and
writable by neither group nor others. A bundle with Cursor's identifier
anywhere else, such as a folder named `Applications` inside a workspace, is
ignored. The version it reports is that bundle's, and it opens the window
with that bundle's own command-line shim, which must lie inside the bundle
under the same rules, falling back to a `cursor` on `PATH`. `PATH` comes from
the caller's environment and can name project directories, so only its
absolute directories are searched (an empty or relative entry would be
resolved against the launcher's own working directory, which need not be
the launch's), and a `cursor` found there is used only when, every symbolic link resolved, it is a regular
file owned by root or the user, writable by neither group nor others, and
lies neither inside the launch's working directory nor inside a
session-managed home. Each entry that fails is passed over for the next one,
and when none qualifies the error names why each was not used.

### Session lifetime

`ah cursor-gui` keeps the session until the window it opened is closed,
interactive or not, and delivery's teardown follows then, not when the
window opens (`CursorGuiAgent::prepare_launch` in
`crates/ah-agents/src/cursor.rs`).

### Delivery

Production launches hand the window to the user's running Cursor, on the
user's own home and profile, so Shared Agent Configuration delivers their
commands and rules to the workspace (rule 3). An application instance on a
home of the session's own gets its commands at its user-level location
(rule 2); its rules stay in the workspace, since Cursor reads no user-level
rule file
([README § Delivery](Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go)).
A private home or profile starts the app signed out, so the launcher keeps
the user's application (the operator's decision of 2026-12-18, "Keep the
user's app; rule 3 (recommended for SAC-M9)").

With the managed home switched on
([README § An opt-in managed home for the GUI applications](Shared-Agent-Configuration/README.md#an-opt-in-managed-home-for-the-gui-applications)),
the launcher starts its own Cursor on that home, with the home's own profile
and extensions and the system keychain, delivers commands by rule 2, and
stops that Cursor when the session ends; the rules stay in the workspace. It
runs only while the user's own Cursor is quit. [status:proposed] (SAC-M17)

### Isolated test instance

A test or a measurement runs the application on an instance of its own
(`cursor_gui_app::IsolatedInstance`):

- a private home, profile and extensions directory, and no stored login;
- the updater off by every switch the release has, and the installed
  application's version and files unchanged afterwards;
- no network beyond loopback, checked per process for the whole run, not
  assumed from a proxy setting;
- no debugger switch (the release build refuses one); its window is read
  through the operating system's accessibility interface, with keystrokes
  posted to the instance's own process only, and nothing is submitted;
- stopped by the process ids it started, and the user's own Cursor profile
  left as it was.

A run refuses to start when an update is staged (quitting the instance could
let the updater install it over the installed application) or another
instance of the application runs.

macOS's preferences daemon writes the application's preferences into the
user's own domain whatever the instance's home. The operator decided
(2026-12-18, "Operator quits Grok Build first") that an isolated run may
write into the user's existing domain once the user's own application has
been quit (a run refuses to start while another instance runs, above): the
run records only the domain's existence and size before and after, never
its values, and neither compares nor removes it. The Antigravity isolated
run refuses to start when its domain exists instead; for the Cursor GUI the
operator chose to allow it.

## Proposed launch sequences

### GUI path (`ah cursor`)

1. Branch exec composition per the shared concerns section: the
   launcher runs inside the branch, cwd = `exec_path`.
2. `cursor -n <exec_path>` — force a **new window** on the branch
   workspace (never `--reuse-window`). Optionally, hardened mode:
   `cursor --user-data-dir <per-session-dir> <exec_path>` for a fully
   separate instance (open question: deeplink delivery into a
   non-default instance, OQ2).
3. **Focus verification** (shared concern #2): via `ah desktop`
   accessibility queries, wait for and assert a Cursor window whose
   title/document path matches the workspace directory; abort on
   timeout/mismatch.
4. Prompt delivery: fire
   `cursor://anysphere.cursor-deeplink/prompt?text=…&workspace=<basename>`
   (open via `open -u` / the platform equivalent). If the content
   filter rejects the prompt (detectable only as a non-prefilled
   composer — verify via accessibility read-back), fall back to
   typing the prompt into the composer with `ah desktop`.
5. Read back the composer content via the accessibility tree and
   assert it equals the prompt; then **submit via `ah desktop`**
   (Enter keystroke into the verified window) — shared concern #3.
6. Session tracking: the GUI path has no programmatic status API;
   AH observes the session through the generic AHR channels
   (filesystem snapshots, git activity) and surfaces it as a
   GUI-class session with reduced telemetry, unless CU0 finds the
   GUI chat is also visible to `cursor-agent ls` (OQ4).

### Headless path (`ah cursor-agent` adapter)

1. Same branch-exec composition; no GUI needed.
2. `cursor-agent --workspace <exec_path> -p --output-format
stream-json --trust [--model …] "<prompt>"`; parse the streamed
   JSON events into AH session events/logs.
3. Follow-ups: `ah session prompt` → `cursor-agent --resume <chatId>
-p … "<message>"`.
4. Handover to human: the chat is resumable interactively
   (`cursor-agent resume`, and — pending OQ4 — from the GUI), giving
   the "AH drives, user watches/takes over later" hybrid.

## Testability

- The backend is Cursor's proprietary `api2.cursor.sh` (not a raw LLM
  provider API), with no discovered base-URL override. The LLM API
  Proxy therefore **cannot** sit between cursor-agent and "the model"
  the way it does for Gemini/Anthropic wires without speaking
  Cursor's private protocol. Realistic options, per
  [LLM-Request-Capture.md](LLM-Request-Capture.md):
  - **observe-only TLS interpose** on `api2.cursor.sh` to assert the
    starting prompt appears in the outbound request (capture, not
    mock — requires a real account, so it is a gated/manual e2e);
  - `-H` custom headers to tag and correlate captured requests;
  - hermetic CI relies on **contract tests**: deeplink URL
    construction (length cap, encoding, workspace param, filter
    pre-check), stream-json parsing against captured fixtures, and a
    fake `cursor-agent` binary replaying fixtures.
- The GUI path's testable boundary is the deeplink + desktop
  automation: an integration test can assert the composer contains
  exactly the starting prompt in the correct (fresh) window before
  submit — which is precisely the property window isolation demands.

## Fragility & version pinning

Same discipline as Antigravity: the deeplink handler internals
(`workspace` param, content filter, 10 kB cap) and cursor-agent's
flags/output are unversioned private surfaces observed on Cursor
3.11.13 / cursor-agent 2026-04-08; Cursor self-updates. Pin tested
versions, centralize touchpoints in the discovery/launcher module, and
keep fixtures + a drift-detection spike script.

## Open Questions and Verdicts

1. **`workspace=` routing reliability.**
   - **Verdict**: Basename routing is only an optimization. Multiple AH branch workspaces can share the same basename, and no-match silently falls back to the current window. AH must always rely on focus-verification + fresh-window ordering.
2. **`--user-data-dir` instances vs deeplinks.**
   - **Verdict**: OS-level URL registration routes `cursor://` to the default registered instance. Passing the URL as a CLI argument to a custom `--user-data-dir` instance is ignored or errors out, so isolated-instance mode is unavailable for GUI prompt delivery. Focus-verification on the default instance window is used instead.
3. **`--chat` window semantics.**
   - **Verdict**: Standalone `--chat` window lacks workspace filesystem binding and title-based path verification, so it cannot serve as the branch session surface.
4. **Headless ↔ GUI session sharing.**
   - **Verdict**: Headless chats created by `cursor-agent` are stored in `~/.cursor/agent-cli-state.json` and are not visible in the GUI sidebar (which uses state.vscdb). They are separate storage backends. Interactive pickup is supported via `cursor-agent resume` or opening the same workspace folder in the GUI (though chat history resides only in the headless CLI / terminal PTY).
5. **Content-filter false positives.**
   - **Verdict**: Prompt content filtering in Cursor's deeplink handler blocks any `.env` boundary matches (e.g. `.env`, `.env.example`, `.env.local`) and several exfiltration patterns (`cat ... id_rsa`, etc.). The builder pre-checks these and falls back to typing the prompt via desktop-automation.
6. **Submit keybinding.**
   - **Verdict**: Submit action should prefer the accessibility action (`AXPress` / `AXPerformAction`) on the verified composer element. Keystroke (`Enter` or `Cmd+Enter`) serves as a secondary fallback.
7. **`api2.cursor.sh` wire.**
   - **Verdict**: Protocol is proprietary gRPC-web/Connect. Interposing with a mock server is infeasible without decoding it, so hermetic CI uses contract tests and fake `cursor-agent` replays.
8. **`cursor agent` subcommand parity.**
   - **Verdict**: The `cursor` launcher's `agent` subcommand delegates to the same bundled agent runtime. However, the standalone `cursor-agent` binary provided by Nix is the preferred stable integration touchpoint.
9. **Windows/Linux.**
   - **Verdict**: Handlers are registered via registry keys (Windows) or desktop files (Linux). Window titles expose the workspace basename or full path for accessibility tree querying.
10. **cursor-agent sandbox interplay.**
    - **Verdict**: Cursor's internal sandbox is disabled via `sandbox.mode = disabled` in `cli-config.json` to prevent nested wrapper issues, relying on AH's native sandboxing/AgentHarborFS layer instead.
11. **Skills feasibility.**
    - **Verdict**: Cursor's skills root (`~/.cursor/skills-cursor/`) holds compiled extension pieces and SQLite/vscdb stores that are proprietary and closed-format. Direct modification is infeasible. Skills are not written as rules: Cursor reads only `.cursor/rules/**/*.mdc` there. The Cursor application reads skills from `~/.cursor/skills/` and `~/.agents/skills/` (the release measured is recorded in `crates/ah-agents/src/cursor_gui_app.rs`); Agent Harbor delivers a launch's skills there only under a home of the session's own, and otherwise reports them `unsupported` (`no-session-private-location`).

## Pinned Versions

- **Cursor App (GUI)**: `3.11.19` (macOS)
- **Cursor Agent (CLI)**: `2026.06.19-20-24-33-653a7fb` (Nix store)

## References

- [Antigravity-Launcher.md](Antigravity-Launcher.md) — shared GUI-IDE
  launcher concerns (branch exec, window isolation,
  desktop-automation submit).
- [CLI.md](CLI.md) — Direct Agent Launchers (§20), `ah branch
create --exec`, `ah agent fs branch exec`, `ah session prompt`.
- [Computer-Use/Computer-Use.md](Computer-Use/Computer-Use.md) —
  `ah desktop` desktop automation (accessibility-first).
- [LLM-Request-Capture.md](LLM-Request-Capture.md) — observe-only
  capture vs proxy mocking.
- [Extensions.md](Extensions.md) — per-agent MCP/skill translation.
