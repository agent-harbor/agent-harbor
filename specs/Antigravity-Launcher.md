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
   GUI and uses the application's **own project for exactly the
   workspace directory**. The launcher writes nothing in the
   user's own `~/.gemini`; it reads the application's project registry
   and never registers a project there. A folder the application has no
   project for is refused, naming the remedy (add the folder to
   Antigravity as a project).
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

### The Antigravity GUI under SAC-M9

The principles the Antigravity GUI launcher follows since SAC-M9
(2026-12-18). What was measured, and on which release, is in the code that
depends on it: `crates/ah-agents/src/antigravity_gui.rs`
(`language_server_handshake`, `IsolatedInstance`, `LanguageServerClient`,
`session_command`), `command_sites` and `rule_sites` in
`crates/ah-agents/src/agent_config/`, and the facet's
`ANTIGRAVITY_GUI_MEASURED_VERSION` records
(`crates/ah-scenario-format/src/agent_question/config_facet.rs`).

- **Discovery** reads the language server's token wherever the release puts
  it (`language_server_handshake`).
- **Delivery.** `ah antigravity` reaches the user's own application, on the
  user's own home and profile, so Shared Agent Configuration delivers its
  commands and rules to the workspace (rule 3); an application instance on a
  home of the session's own gets them at its user-level locations (rule 2)
  ([README § Delivery](Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go)).
  A private home or profile starts the app signed out, so the launcher keeps
  the user's application (the operator's decision of 2026-12-18, "Keep the
  user's app; rule 3 (recommended for SAC-M9)"). With the managed home
  switched on
  ([README § An opt-in managed home for the GUI applications](Shared-Agent-Configuration/README.md#an-opt-in-managed-home-for-the-gui-applications)),
  the launcher starts its own instance on that home, with the system
  keychain, delivers by rule 2, and stops the instance when the session
  ends; it runs only while the user's own instance is quit. A folder with no project may get one created in the
  managed home's own registry, never in the user's `~/.gemini`.
  [status:proposed] (SAC-M17)
- **Session lifetime.** `ah antigravity` stays in the foreground after it
  creates the conversation, until the application's language server exits
  or the launch is stopped; the session, and delivery's teardown, follow
  then, not the conversation's creation.
- **Isolated test instance** (`IsolatedInstance`): a private home and
  profile; the updater off by the application's own switch, and the
  installed application's version and files unchanged afterwards; no network
  beyond loopback for Chromium and its helpers, checked per process for the
  whole run. The language server's own network is not contained (a known
  gap: it does not use the proxy the instance is given), so any connection
  of it fails the run. macOS's preferences daemon writes
  the application's preferences into the user's own domain whatever the
  home: the run refuses to start when that domain exists, and removes it
  when the run created it.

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

All of this is the application's own state in the user's home.
The Antigravity GUI launcher writes nothing in the user's own `~/.gemini`
(neither the project files nor `mcp_config.json`); it only reads the
project registry and the application's logs. Its commands and rules are
delivered by Shared Agent Configuration delivery rule 3 (the workspace,
excluded from git, removed at teardown), and its MCP servers are not
delivered: each is reported `unsupported` with
`no-session-private-location`, so a `required` one fails the launch, and
MCP servers given to the launch itself refuse it
([Shared-Agent-Configuration/README.md § Delivery](Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go)).
With the managed home switched on, what the instance reads from that home
is delivered there by rule 2, and each such piece stays `unverified` until a
release is measured on a managed home ([status:proposed], SAC-M17).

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
2. Find the one project whose resources are exactly one folder, the
   workspace dir, in the application's project registry, read only (how
   the release stores it is in `crates/ah-agents/src/antigravity_gui.rs`).
   Each folder is compared with the workspace path exactly, with no
   symbolic link resolved. A project
   that also names other folders is not used, and when several projects
   name exactly the folder none is chosen; both are refused under either
   policy, naming the remedy (a project of the folder's own, or removing
   the duplicate project). With no project naming the folder at all,
   the launch is refused, naming the remedy (the default), or,
   under the prepared option (b) policy, the application is asked to
   create one; Agent Harbor itself never writes the registry (open
   question 12).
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
2. **Project auto-creation.** (CLOSED - Verified) Externally writing `~/.gemini/config/projects/<uuid>.json` is loaded directly by the language server on startup. No RPC is required. `ah antigravity` no longer does this; it writes nothing in the user's own `~/.gemini` (open question 12).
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
12. **A project for a new folder.** (OPEN - operator decision) The launcher writes nothing in the user's own `~/.gemini`, so it uses only a project the application already has for the workspace folder. Every other route found makes the application write its own registry under `~/.gemini`: the language server's `CreateProject`, opening the folder in the application, or the user adding it. A conversation can also be created without a project (`projectId` is optional in `ConversationService.CreateConversation`), but it then has no workspace folder, so the workspace's delivered skills and rules would not apply. Until this is decided, a folder without a project is refused. Option (b) is prepared but off: a launcher policy chooses between refusing (the default) and asking the application to create the project, and nothing selects the second for the user's own application. A launch on the managed home may select it for that home's own registry ([status:proposed], SAC-M17). Under (b) the launcher sends `CreateProject` to the application's own language server, on the discovered port with its CSRF token; the project in the request has one resource, the launch's workspace folder as a `file://` URL, and no other field is set (no id, name, settings, backend or files). The launcher then reads the new project from the registry and applies only when no project names the folder at all, and refuses the launch unless exactly one project whose one folder is the workspace folder appears. The application, not Agent Harbor, writes its registry. Not yet measured: whether `CreateProject` needs an id or a name, and whether the project file exists before the server answers. A project created this way stays in the application after the session ends.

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
