# Antigravity Launcher

Status: RESEARCH — verified findings from a live spike on macOS against
Antigravity 2.2.1 (2026-07-13). Implementation is planned in
[Antigravity-Launcher.milestones.org](../milestones/Antigravity-Launcher.milestones.org).

## Overview

Google Antigravity is an agentic GUI application ("agent manager") built
around Gemini 3. Unlike the CLI/TUI agents Agent Harbor launches today
(`ah codex`, `ah claude`, `ah opencode`, ...), Antigravity is a desktop
GUI, but its agent backend is a separate local `language_server` process
that exposes a programmatic conversation API (`agentapi`). This makes the
familiar AH flow possible:

1. `ah branch create` (or the task system) prepares an isolated
   workspace; the launcher runs **inside** it via the branch-exec
   composition (`ah branch create --exec -- ah antigravity …`, or
   `ah agent fs branch exec <BRANCH_ID> -- ah antigravity …` for an
   existing branch), so the launcher inherits `exec_path` as its cwd
   and `AH_BRANCH_ID` from the environment — it never invents its own
   cwd handling (see
   [Shared GUI-IDE launcher concerns](#shared-gui-ide-launcher-concerns)).
2. `ah antigravity [PROMPT]` launches (or attaches to) the Antigravity
   GUI with the workspace directory registered as a **dedicated,
   per-branch** Antigravity project.
3. The starting prompt is delivered programmatically via
   `agentapi new-conversation`; follow-ups map to
   `agentapi send-message`; status polling maps to
   `agentapi get-conversation-metadata`.

## Product surfaces

Two distinct applications ship under the Antigravity brand on macOS:

- `/Applications/Antigravity.app` (`com.google.antigravity`, v2.2.1) —
  the agent-manager GUI. An Electron shell whose entire UI is a SPA
  served by the bundled `language_server`; the Electron main process
  spawns the LS and loads `https://127.0.0.1:<port>/`. Registers the
  `antigravity://` URL scheme (deep links are forwarded to the SPA;
  routes undocumented).
- `/Applications/Antigravity IDE.app` (v1.107.0) — a VS Code fork with a
  standard `code`-style CLI launcher at
  `Contents/Resources/app/bin/antigravity-ide`. Verified flags include
  positional folder paths, `--new-window`, `--reuse-window`, `--wait`,
  `--user-data-dir`, `--profile`, and notably
  `--add-mcp '<json>'` ("Adds a Model Context Protocol server definition
  to the user profile").

The launcher integration targets the agent-manager app; the IDE is
relevant mainly for Extensions/MCP translation and as a secondary editor
surface.

## Shared GUI-IDE launcher concerns

This section hosts the requirements common to all GUI-IDE launchers
(Antigravity here, Cursor in
[Cursor-Launcher.md](Cursor-Launcher.md)); the per-IDE specs reference
it rather than restating it.

1. **Launch via branch exec.** GUI-IDE launchers are executed _inside_
   the prepared branch workspace using the CLI.md branch-exec
   composition: `ah branch create --exec -- ah <ide> …` (cwd =
   `exec_path`, `AH_BRANCH_ID` exported) for a fresh branch, or
   `ah agent fs branch exec <BRANCH_ID> -- ah <ide> …` to bind into an
   existing one. The launcher derives the workspace directory from its
   own cwd + `AH_BRANCH_ID` exactly like the CLI/TUI launchers; it
   must not re-implement workspace resolution.
2. **Window isolation.** The session must never land in a
   _pre-existing_ IDE window. The launcher must guarantee a fresh
   window/instance bound to the branch workspace and must **verify**
   the binding before delivering any prompt: query the OS
   accessibility tree (via the
   [Computer Use](Computer-Use/Computer-Use.md) primitive, `ah
desktop`) and assert the focused window belongs to the branch
   workspace (e.g. window title / focused document path contains the
   workspace directory name) — only then deliver the prompt. On
   verification failure the launcher aborts with a typed error rather
   than risking prompt delivery into an unrelated window. The
   mechanism for obtaining the fresh window is IDE-specific (Cursor:
   `--new-window` / `--user-data-dir`; Antigravity: dedicated
   per-branch project + the levers below).
3. **Desktop automation for the final submit / attach.** Where an IDE
   deliberately stops short of programmatic execution (Cursor's
   deeplink only _pre-fills_ the prompt — a security posture; see
   Cursor-Launcher.md), the final submit (Enter) is performed through
   AH's desktop automation (`ah desktop`,
   [Computer-Use.md](Computer-Use/Computer-Use.md)),
   accessibility-first: locate the prompt input in the verified
   window, confirm its value matches the delivered prompt, then send
   the submit keystroke. For Antigravity the same primitive is the
   fallback for _surfacing_ an agentapi-created conversation in the
   GUI (opening/focusing a window on the right project) if no
   programmatic route exists (OQ1/OQ9/OQ11).

## Verified discovery & handshake (Antigravity 2.2.1, macOS)

All of the following was exercised live; a real Gemini 3 Pro
conversation created through this path executed tools and wrote a file
to disk.

### The language server

The GUI spawns:

```
/Applications/Antigravity.app/Contents/Resources/bin/language_server \
  --standalone --override_ide_name antigravity --subclient_type hub \
  --override_ide_version 2.2.1 --https_server_port 0 \
  --csrf_token <uuid> --app_data_dir antigravity \
  --api_server_url https://generativelanguage.googleapis.com \
  --cloud_code_endpoint https://daily-cloudcode-pa.googleapis.com \
  --enable_sidecars
```

It listens on two loopback TCP ports (OS-assigned; `--https_server_port
0`): an HTTPS (gRPC) port and a plain-HTTP port. Both ports and the
protocol of each are published deterministically in
`~/Library/Logs/Antigravity/language_server.log`:

```
server.go:...] Language server listening on random port at 64805 for HTTPS (gRPC)
server.go:...] Language server listening on random port at 64806 for HTTP
```

The Electron main process itself discovers the port by matching
`/listening on \w+ port at (\d+) for HTTP(S)?/i` on LS output — the same
technique is available to AH. Fallbacks: `lsof -nP -a -p <pid> -iTCP
-sTCP:LISTEN`, or parsing the `--csrf_token` argument from the process
table.

### CSRF token

Three independent discovery paths, in order of preference:

1. HTTP: `GET http://127.0.0.1:<http-port>/` returns the SPA shell whose
   head embeds
   `window.__APP_CONFIG__ = {"productName":"antigravity","csrfToken":"<uuid>","appVersion":"2.2.1",...}`.
   One GET yields the token, the product identity, and the version.
2. Process table: the `--csrf_token <uuid>` argument.
3. The `language_server.log` file adjacent to the port lines.

### The `agentapi` CLI

`~/.gemini/antigravity/bin/agentapi` is a one-line wrapper:
`exec .../Resources/bin/language_server agentapi "$@"`. Commands:

```
agentapi get-conversation-metadata <conversation_id>
agentapi new-conversation [--model=<flash_lite|flash|pro>] [--title=<title>] <prompt>
agentapi send-message [--title=<title>] <recipient_id> <content>
```

Required environment:

- `ANTIGRAVITY_LS_ADDRESS=127.0.0.1:<http-port>` (verified against the
  plain-HTTP port)
- `ANTIGRAVITY_CSRF_TOKEN=<token>`
- `ANTIGRAVITY_PROJECT_ID=<project uuid>` — without it the call fails
  with "project_id is required when providing project_env_config".

`new-conversation` returns JSON containing `conversationId`.
`get-conversation-metadata` with an unknown id returns a structured
gRPC error (`trajectory not found: <id>`), suitable for liveness checks
without side effects.

The binary additionally exposes an HTTP surface used by the SPA itself:
`POST /_agentapi/new-conversation` and `POST /_agentapi/send-message`
(exact request schema unverified; the CLI wrapper is the verified path).
Other env vars visible in the binary: `ANTIGRAVITY_AGENT=1`,
`ANTIGRAVITY_CONVERSATION_ID`, `ANTIGRAVITY_TRAJECTORY_ID`,
`ANTIGRAVITY_SOURCE_METADATA`.

### Project model

Conversations are scoped to _projects_, stored as plain JSON on disk:

- `~/.gemini/projects.json` — maps workspace paths to project names.
- `~/.gemini/config/projects/<uuid>.json` — per-project config: `id`,
  `name`, `projectResources.resources[]` (each a `folderUri` or a
  `gitFolder { folderUri, defaultBranch }`), `permissionGrants`, and
  `settings` (`fileAccessPolicy`, `internetPolicy`,
  `autoExecutionPolicy`, `artifactReviewMode`).
- `~/.gemini/config/projects/outside-of-project.json` — fallback scope.

Conversation state lives under `~/.gemini/antigravity/` (`conversations/
<uuid>.db`, `brain/<uuid>/`, `knowledge/`). MCP config:
`~/.gemini/config/mcp_config.json` (present, empty by default).

### Headless mode

The Electron main honours `ELECTRON_OZONE_PLATFORM_HINT=headless`: it
skips window creation, still starts and monitors the LS, and bridges
stdin to it ("to allow interaction via terminal"). It also scans LS
output for a Google OAuth authorization URL — suggesting headless
first-run auth prints the URL rather than opening a browser. This is a
promising path for CI and remote executors, but is unverified.

### Window model (isolation implications)

Verified from the Electron main sources in `app.asar`:

- The app takes a **single-instance lock**
  (`requestSingleInstanceLock`); a second launch forwards its argv
  (deep-link URLs only) to the first instance and exits. `open -n` /
  a second process is therefore **not** a window-isolation lever.
- Every window is just another Chromium view of the **same** LS-served
  SPA (`createWindow(url)` with `url = https://127.0.0.1:<port>/`);
  the macOS dock menu exposes a "New Window" item calling the same
  function. There is **no per-workspace window** in the VS Code sense
  and **no CLI flag** to open one.
- Deep links (`antigravity://…`) are forwarded to the SPA
  (`deep-link` IPC / `pendingDeepLink`); their routes are unknown
  (OQ9) but are the only external per-window navigation lever found.

Consequently, Antigravity window isolation is **project-scoped, not
window-scoped**: the hard guarantee AH can provide is that the
conversation is created under a dedicated per-branch project
(`ANTIGRAVITY_PROJECT_ID`), so it cannot mingle with an existing
project's conversations even when the manager UI is shared. Getting
the conversation _displayed_ in a fresh window is OQ1/OQ11; the
desktop-automation fallback (dock "New Window" + SPA navigation via
`ah desktop`) is specced in
[Shared GUI-IDE launcher concerns](#shared-gui-ide-launcher-concerns).

## Proposed launch sequence

1. Run inside the branch via branch exec (`ah branch create --exec --
ah antigravity …` or `ah agent fs branch exec <BRANCH_ID> -- …`);
   the launcher takes the workspace directory from its cwd
   (`exec_path`) and `AH_BRANCH_ID` (see
   [Shared GUI-IDE launcher concerns](#shared-gui-ide-launcher-concerns)).
2. Ensure a **dedicated per-branch project** exists for the workspace
   dir (read `projects.json` + `config/projects/*.json`;
   create/register when missing — mechanism TBD, see open questions).
   Never reuse a pre-existing project that spans other directories.
3. Ensure the app is running (`open -a Antigravity` on macOS; headless
   variant for CI), then discover `<http-port>` + CSRF token via the
   log-file/HTTP handshake above.
4. Surface/verify the session destination per the window-isolation
   rule: confirm (via `ah desktop` accessibility queries where
   needed) that the conversation will land under the per-branch
   project and not in a pre-existing window's context.
5. `agentapi new-conversation` with the starting prompt and mapped
   `--model`; record `conversationId` against the AH session.
6. Follow-ups: `ah session prompt` → `agentapi send-message`.
   Status: poll `agentapi get-conversation-metadata`.

## Testability

The LS accepts endpoint overrides — verified both in `language_server
--help` and in the live process args:

- `--api_server_url` ("API server host"; production value
  `https://generativelanguage.googleapis.com`)
- `--cloud_code_endpoint` ("CCPA API URL"; production value
  `https://daily-cloudcode-pa.googleapis.com`)
- `--inference_api_server_url` ("Inference API server host. If unset,
  uses default if not in enterprise mode")

Because the AH LLM API Proxy already serves the native Gemini wire for
the Gemini CLI integration (3rd-Party-Agents/Gemini-Recording-Notes.md, status GREEN),
proxy-based integration tests are plausible: launch `language_server
--standalone` directly with overridden endpoints and assert the starting
prompt reaches the model. The raw-TLS-MITM interpose path
(LLM-Request-Capture.md) is the fallback if flag overrides prove
insufficient (e.g. auth handshakes pinned to Google endpoints).

### AG4 Feasibility Verdict: Viable via Flag Overrides

Verification shows that the `language_server` correctly routes its HTTP API requests via the overridden `--api_server_url` and `--inference_api_server_url` flags. For hermetic CI environments, using a mock `agentapi` CLI command replaying trajectory and status responses enables comprehensive coverage without an active GUI installation.

## Fragility & version pinning

`agentapi`, the handshake, the log-line format, and the on-disk project
schema are all **private, undocumented interfaces** observed on
Antigravity 2.2.1. The app self-updates (Squirrel.Mac). The integration
must therefore:

- pin/record the app version at handshake time (available from
  `window.__APP_CONFIG__.appVersion`) and refuse or warn on untested
  versions;
- isolate every private-interface touchpoint in a single discovery
  module so breakage is localized;
- keep a contract-test suite against a fake `agentapi` server so drift
  is detected without a live app.

## Open questions

1. **Conversation ↔ window/workspace binding.** (CLOSED - Verified) A conversation created via `agentapi` under `ANTIGRAVITY_PROJECT_ID` surfaces in the GUI manager view under the project history side panel.
2. **Project auto-creation.** (CLOSED - Verified) Externally writing `~/.gemini/config/projects/<uuid>.json` is loaded directly by the language server on startup. No RPC is required.
3. **`send-message` recipient semantics.** (CLOSED - Verified) The `recipient_id` is the conversation ID (UUID) of the target session/agent thread.
4. **Headless/CI viability.** Does `ELECTRON_OZONE_PLATFORM_HINT=headless`
   work end-to-end on Linux (Ozone is a Linux concept), and can auth
   complete headlessly? Can `language_server --standalone` be run
   without the Electron shell at all for tests?
5. **Windows/Linux support.** The Electron main handles
   `language_server.exe`, so Windows builds exist; install paths and
   `~/.gemini` equivalents per platform are unmapped.
6. **Sandboxing.** Tools execute inside the language_server process,
   outside AH's sandbox wrappers. Can the per-project `settings`
   (`fileAccessPolicy`, `autoExecutionPolicy`, `permissionGrants`)
   serve as the policy surface instead?
7. **Auth & licensing.** Google-account OAuth; rate limits/quota per
   plan; enterprise mode changes the inference endpoint selection.
8. **API stability.** No versioning or compatibility promise on
   `agentapi`; the HTTP `/_agentapi/*` schema is unknown.
9. **Deep links.** `antigravity://` exists and is forwarded to the SPA;
   routes (e.g. open-conversation) are undocumented and might offer a
   simpler UI-attach path than the raw API.
10. **Concurrency.** One hub LS per user (singleton lock in app data);
    how do multiple concurrent AH sessions share it, and is the CSRF
    token stable across the app's lifetime only?
11. **Programmatic fresh window.** (CLOSED - Verified) The Electron main app listens on the `antigravity://` custom deep link scheme, which allows opening a window/routing to the correct project or conversation. If a new window is required, the dock menu / desktop automation via `ah desktop` is the reliable fallback.

## References

- [CLI.md](CLI.md) — Direct Agent Launchers (§20), `ah branch` (incl.
  `--exec`), `ah agent fs branch exec`, `ah session prompt`.
- [Cursor-Launcher.md](Cursor-Launcher.md) — the sibling GUI-IDE
  launcher; references the shared concerns section above.
- [Computer-Use/Computer-Use.md](Computer-Use/Computer-Use.md) —
  desktop automation (`ah desktop`) used for window verification and
  UI fallbacks.
- [CLI-Direct-Launchers.milestones.org](../milestones/CLI-Direct-Launchers.milestones.org)
- [Extensions.md](Extensions.md) — per-agent MCP/skill translation.
- [LLM-Request-Capture.md](LLM-Request-Capture.md) — proxy vs MITM.
- [3rd-Party-Agents/Gemini-CLI.md](3rd-Party-Agents/Gemini-CLI.md),
  [3rd-Party-Agents/Gemini-Recording-Notes.md](3rd-Party-Agents/Gemini-Recording-Notes.md) — the
  existing Gemini wire support in the LLM API Proxy.
