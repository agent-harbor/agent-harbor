# Cursor Launcher

Status: RESEARCH — verified findings from a live inspection on macOS
against Cursor 3.11.13 and cursor-agent (nix, unstable-2026-04-08),
2026-07-13. Implementation is planned in
[Cursor-Launcher.milestones.org](Cursor-Launcher.milestones.org).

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

Backend: requests go to Cursor's proprietary backend
`https://api2.cursor.sh` (hardcoded in the bundled JS; a
`api2direct.cursor.sh` rewrite exists for the cloud surface). **No
environment/config override of the backend URL was found** — an
important constraint for proxy-based testing (below).

### On-disk state

`~/.cursor/` holds `agents/`, `projects/` (per-window workspace
state), `extensions/`, `plugins/`, `skills-cursor/` (bundled skills —
relevant to Extras), and `cli-config.json` (cursor-agent permissions
allowlist, `approvalMode`, `sandbox.mode`, network settings). MCP
config locations per Cursor's docs: `~/.cursor/mcp.json` (global) and
`.cursor/mcp.json` (per-project); neither exists until configured
(absent on this machine), and `cursor --add-mcp` writes the
user-profile equivalent.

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

## Open questions

1. **`workspace=` routing reliability.** Routing matches by
   **basename** — multiple AH branch workspaces can share a basename
   (same repo, different branches), and no-match falls back to the
   current window silently. Can windows be disambiguated (full path?
   `deeplink.routeToWorkspaceName` semantics), or must AH always rely
   on focus-verification + fresh-window ordering?
2. **`--user-data-dir` instances vs deeplinks.** OS-level `cursor://`
   opens route to the default registered instance. Does passing the
   deeplink URL as a CLI argument (`cursor --user-data-dir <dir>
'cursor://…'`) deliver it to that isolated instance?
3. **`--chat` window semantics.** Which workspace does the standalone
   chat window bind to, and can it serve as the AH session surface?
4. **Headless ↔ GUI session sharing.** Does a `cursor-agent`-created
   chat appear in the GUI's session list on the same machine/account
   (and vice versa — is a GUI chat visible to `cursor-agent ls`)?
   Where are chats stored?
5. **Content-filter false positives.** How should the launcher
   pre-check prompts against the filter (mirror the patterns? always
   read back the composer?) and which fallback is default?
6. **Submit keybinding.** Enter vs Cmd/Ctrl+Enter for the composer
   depends on settings/mode; the automation must resolve it per
   configuration or use the accessibility action instead of a raw
   keystroke.
7. **`api2.cursor.sh` wire.** Protocol (Connect/gRPC-web?) and
   whether a minimal mock is feasible enough to unlock hermetic
   end-to-end tests.
8. **`cursor agent` subcommand parity.** The `cursor` launcher also
   exposes an `agent` subcommand — same engine as the standalone
   `cursor-agent` binary? Which should AH pin?
9. **Windows/Linux.** Launcher paths, deeplink registration, and
   accessibility-tree shape per platform.
10. **cursor-agent sandbox interplay.** How `--sandbox` and
    `cli-config.json` permissions compose with AH's own sandboxing
    (`ah agent sandbox`) without double-wrapping.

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
- [Extras.md](Extras.md) — per-agent MCP/skill translation.
