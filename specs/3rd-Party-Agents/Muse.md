# Muse Code — Integration Notes

<!-- cspell:words fbcode musecode uuidv unqueue traceparent mitmdump svce lstart -->

> M0 research (2026-10-22) for
> [Muse-Build-Integration.milestones.org](../../milestones/Muse-Build-Integration.milestones.org).
> Everything below was gathered from the installed binary only: `--help` screens,
> the embedded MSP wire schema (`muse schema …`), the file layout of a synthetic
> HOME after offline runs (some against a local capture server), `strings` over
> the binary, and one unauthenticated fetch of the public release channel. No
> prompt was sent to a Meta model and no user account or credential was used.
>
> Evidence tags used throughout:
>
> - **[verified]** — observed directly from the 1.4.8 binary (help text, schema
>   export, or an offline run with the built-in `echo` provider in a synthetic HOME).
> - **[inferred]** — read from binary strings or by analogy; plausible but unconfirmed.
> - **[NEEDS-LIVE]** — can only be settled with a logged-in account or an operator
>   at a terminal; the milestone that settles it is named, with commands and success
>   criteria in [§Open questions and NEEDS-LIVE items](#open-questions-and-needs-live-items).

## Overview

- Website: <https://dev.meta.ai> (developer portal and terms, from binary strings) [inferred]
- Documentation: no public docs found; the binary refers to an in-repo
  `docs/session-export.md` (`muse export --help`) that is not shipped. The
  embedded MSP schema (`muse schema`) is the authoritative protocol reference.
- Source/GitHub: **closed source**. Build paths in the binary point to
  `fbcode/musecode/…`; the protocol crate calls itself `tbh-protocol` and many
  environment variables carry a `TBH_` prefix. No `vendor/` submodule is possible.
- Version tested: `Muse Code 1.4.8 (1.4.8-R6256.1)`, macOS arm64, Nix store path
  `muse-code-1.4.8-R6256.1` (numtide `llm-agents.nix`), MSP schema fingerprint
  `sha256:4e3200c3c9dc0cd7919d11022630d43f9bc1c5cdda375381e90b0183b5665069`.
- Short description: Meta's terminal coding agent. A single native Rust binary
  (~350 MiB, Mach-O arm64 / ELF) with a full-screen TUI, a headless `exec`
  mode with JSONL events, durable per-session event logs, `resume`/fork/rewind,
  skills, plugins and hooks, MCP, subagents and workflows, an OS sandbox with
  an approval system, and **MSP (Muse Session Protocol)** — a JSON-RPC 2.0
  session-host protocol served over stdio by `muse serve`. It has no ACP
  endpoint.

### Packaging and distribution

| Item                  | Status                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `vendor/` submodule   | Not possible (closed source).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Nix package           | `llm-agents.packages.<system>.muse-code` from numtide `llm-agents.nix` (Linux x86_64/aarch64, macOS aarch64). Agent Harbor's `flake.nix` already has the `llm-agents` input.                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Upstream release feed | `https://api.meta.ai/muse-code/channels/muse-stable` (unauthenticated) returns `channel`, `version`, `min_version`, `manifest_url`, `state`, `urgency`, `notification_text`; the manifest has `version`, `checksum_algorithm`, **`msp_schema_fingerprint`** and per-platform `artifacts` (`x86_linux`, `aarch64_linux`, `x86_macos`, `aarch64_macos`, `universal_macos_pkg`, `x86_windows`, `aarch64_windows`), each with `url`, `checksum`, `size` [verified by fetching the channel during M0 review, 2026-10-22, when it served 1.4.11 while 1.4.8 was the tested build]. The URL itself is not in the binary. |
| Binary type           | Native Rust, statically bundles a Bubblewrap helper on Linux ("embedded Bubblewrap" strings) [inferred].                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Windows               | Builds are published (`muse.exe`); `muse sandbox windows check\|setup` exists [verified help].                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

---

## Integration Path Decision: Native TUI + MSP host (no ACP)

**Decision.** Muse is integrated through two native surfaces and does **not**
claim ACP support:

1. **Native TUI under a PTY** (`muse [PROMPT]`, `muse resume …`) for `ah muse`
   and `ah agent start --agent muse`, observed through the session-log watcher
   (`session.jsonl`), the output matcher, and transparent MITM — the same shape
   as Claude Code and Codex native launches.
2. **An MSP host client** (`muse serve`) for everything that needs structured
   control: headless automation, question and approval automation
   (`userInput/request` → `userInput/answer`, `approval/request` →
   `approval/decide`), in-process fork (`session/fork` with a `cutPoint`),
   compaction (`session/compact`), resume with cursor replay, and model listing
   (`model/list`). This mirrors Agent Harbor's existing Codex app-server host
   (`crates/ah-agents/src/agent_fork/codex_app_server.rs`) and can share its
   JSON-RPC layer (`agent_fork/jsonrpc.rs`).

**Rationale.**

- Muse exposes no ACP endpoint (no `acp` subcommand; no ACP strings in the
  binary) [verified]. `AgentSoftware::supports_acp()` must therefore be
  `false`; the ACP matrices would otherwise be lying.
- MSP is closer to the Codex app-server v2 protocol than to ACP: `session/start`
  ↔ `thread/start`, `turn/start`, `item/started|delta|completed`,
  `turn/completed`, `session/fork` with `lastTurnId` ↔ `thread/fork` with
  `lastTurnId`, `session/compact` ↔ `thread/compact/start`, `excludeItems` ↔
  `excludeTurns` [verified schema]. The Codex host is the right template.
- MSP carries what scraping cannot: structured question options, multi-stage
  approval requirements with idempotent `commandId`s, monotonic view cursors,
  and a stable-surface fingerprint for drift detection.
- Joining the ACP matrices is a separate, optional decision (milestone M13):
  an in-tree MSP→ACP translation layer would map `session/new`→`session/start`,
  `session/prompt`→`turn/start`, `session/update`←`item/*`,
  `session/request_permission`←`approval/request`, `session/cancel`→
  `turn/interrupt`, `session/load`→`session/resume`. It is not required for DoD
  ("ACP (if supported)").

---

### Task start-up commands

| Mode                      | Invocation                                                                                                                                                                                                                                                                                                                                | Notes [verified help unless noted]                                                                                                                                                                                                       |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Interactive TUI           | `muse [OPTIONS] [PROMPT]`                                                                                                                                                                                                                                                                                                                 | A prompt starts the session with that message.                                                                                                                                                                                           |
| Headless single prompt    | `muse exec [OPTIONS] [PROMPT]` / `--prompt-file <PATH>`                                                                                                                                                                                                                                                                                   | Exits after the run. Human-readable final text on stdout; status lines on stderr (`muse: workspace root: …`).                                                                                                                            |
| Headless JSONL            | `muse exec --json …`                                                                                                                                                                                                                                                                                                                      | One durable/ephemeral runtime record per line on stdout (see [§Session format](#what-is-the-format-of-the-persistent-chat-sessions)).                                                                                                    |
| Resume (TUI)              | `muse resume --last` / `muse resume <uuid-or-name>`                                                                                                                                                                                                                                                                                       | Without an argument opens the session picker for this workspace.                                                                                                                                                                         |
| Resume (headless)         | `muse exec --session-id <existing-uuid> "<prompt>"`                                                                                                                                                                                                                                                                                       | [verified offline] appends to the existing session and writes a `session.resumed` record; with a new UUID it creates a session with that id.                                                                                             |
| Session host              | `muse serve [--provider …] [--model …] [--no-session-log] [-c K=V]`                                                                                                                                                                                                                                                                       | MSP over stdio; one client per process. Sandbox posture fixed per host; approval mode chosen on the wire.                                                                                                                                |
| Model                     | `--model <id>` (e.g. `muse-spark-1.3` in help), `--reasoning-effort none…ultra` (default `high`)                                                                                                                                                                                                                                          | `muse model-profile show <model> [--effort <tier>]` shows what a model resolves to.                                                                                                                                                      |
| Provider                  | `--provider meta\|echo\|local` (default `meta`; `exec` accepts only `echo\|meta`); `--base-url <URL>` (TUI, `exec`) or `-c 'endpoint_transport.base_url="<URL>"'` (all modes, including `serve`, which has no `--base-url`) overrides the Meta provider base URL                                                                          | `echo` is a deterministic offline provider (`echo: <prompt>`); `local` prepares a local model ("Glimmer") [inferred]. The `-c` form was [verified offline] to redirect the catalog request of both `exec` and `serve` to a local server. |
| Workspace / worktree      | `--workspace <PATH>`, `-w/--worktree off\|create\|existing`, `--worktree-base`, `--worktree-existing`                                                                                                                                                                                                                                     |                                                                                                                                                                                                                                          |
| Safety                    | `--approval-mode untrusted\|on-request\|never` (default `on-request`), `--permission-profile <id>`, `--approval-judge on\|off` (default `on`), `--yolo`, `--trust-workspace`, `--disable-approval`, `--disable-sandbox`, `--sandbox-network restricted\|enabled\|proxy-only` (default `proxy-only`), `--disable-write`, `--disable-shell` | Approval **and** sandbox are on by default.                                                                                                                                                                                              |
| Run bounds (exec only)    | `--max-model-steps <N>`, `--max-tool-output-bytes <N>`, `--output-schema <FILE>`, `--context-compaction-strategy …`, `--context-compaction-{soft,hard}-threshold`                                                                                                                                                                         |                                                                                                                                                                                                                                          |
| Noise control (exec only) | `--disable-reminders`, `--disable-web-tools`, `--no-foreign-personal-context`, `--user-input-auto-resolve`, `--no-session-log`                                                                                                                                                                                                            | Reminder agents spawn child sessions (seen as `reminderChild` items even with `echo`) [verified]; they add model calls a scripted LLM mock must not see.                                                                                 |

Examples:

```bash
# 1. Interactive TUI with an initial prompt (what `ah muse` wraps in a PTY)
muse --approval-mode on-request --approval-judge off "Summarise README.md"

# 2. Headless JSONL, deterministic, no network (offline smoke used during M0)
muse exec --provider echo --json --approval-mode never "say hello"
#   last stdout record: payload_type "run.terminal.completed", text "echo: say hello"

# 3. MSP session host (one JSON-RPC 2.0 message per line on stdin/stdout)
muse serve --provider meta --model <model-id>
```

### Support for custom hooks

Muse has a hook system with a broad event vocabulary. The MSP schema's
`HookEventName` enum is [verified]:

`sessionStart`, `userPromptSubmit`, `preToolUse`, `permissionRequest`,
`postToolUse`, `postToolUseFailure`, `postToolBatch`, `toolUseStart`,
`preCompact`, `postCompact`, `subagentStart`, `subagentStop`, `stop`,
`stopFailure`, `sessionEnd`, `sessionFork`, `notification`, `interrupt`,
`preLLMCall`, `postLLMCall`.

- Hook runs are first-class session items (`ItemKind` `hookRun`, with `event`
  and the durable `hook_key`) and are listable over MSP (`hook/list`) [verified schema].
- Hooks ship inside **plugins**; `muse plugins hook test <plugin-id>:<hook-id> --fixture <path>`
  runs one installed hook against a fixture, and `muse plugins validate <path>`
  validates a bundle offline [verified help]. Bundled examples are named
  `hooks/post_tool_use.py` and `hooks/stop.py` and the binary recognises
  `CLAUDE_PLUGIN_ROOT`/`CLAUDE_PLUGIN_DATA` alongside `MUSE_PLUGIN_ROOT`/`MUSE_PLUGIN_DATA_DIR`,
  suggesting Claude-plugin compatibility [inferred].
- **Native plugin hooks** [verified offline, M5]: a bundle is a directory
  with `.muse-plugin/plugin.json` (`schemaVersion: 1`, `name`, `version`,
  `compat: {source: "native", manifestDir: ".muse-plugin"}`, and
  `capabilities.hooks[]` entries of the shape
  `{id, event: "PostToolUse", command: [argv…], timeoutMs}`); the manifest's
  hook `event` uses PascalCase. `muse plugins validate` refuses a hook
  `matcher` ("a Claude/Codex hook field; TBH plugin hooks key on `event`"),
  so a plugin hook fires for every tool. `muse plugins install <dir> --scope user`
  copies the bundle into
  `$XDG_DATA_HOME/muse/plugins/cache/local/<id>/<sha256>/package` and records
  it in `plugins/installed.json`; reinstalling a changed bundle replaces the
  cached copy. A third-party plugin's hooks stay **inactive until approved**
  ("third-party plugin: hooks require review before activation"):
  `muse plugins approve <id>` records
  `runtime_capabilities["plugin:<id>:hook:<hook-id>"]`
  (`enabled`, `trusted_definition_hash`) in `settings.json`, keeping the
  other keys.
- **Hook environment and payload** [verified offline, M5]: a hook runs with a
  scrubbed environment — `HOME`, `PATH`, `TERM`, `TMPDIR`, `MUSE_SESSION_ID`,
  `MUSE_THREAD_ID`, and for plugins `MUSE_PLUGIN_ID`, `MUSE_PLUGIN_ROOT`,
  `MUSE_PLUGIN_DATA_DIR`, `CLAUDE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_DATA`,
  `PLUGIN_ROOT`, `PLUGIN_DATA` — so a hook cannot read a command from the
  launch environment. Its stdin is a Claude-compatible JSON payload:
  `hook_event_name`, `tool_name`, `tool_input`, `tool_use_id` (the provider
  call id), `tool_response`, `session_id`, `turn_id`, `cwd`, `transcript_path`
  (null), `model`, `permission_mode`, `model_provider`. A failed tool call
  does not fire `PostToolUse` (three scripted calls, one failing, gave two
  runs; the schema's `postToolUseFailure` is the event for it [inferred]).
  Hooks ran outside Muse's own sandbox (a hook wrote outside the workspace
  with the sandbox on).
- **Hooks in `settings.json`: yes (Q9 closed, M5)** [verified offline]:
  Claude-style hooks in `$XDG_CONFIG_HOME/muse/settings.json`, for example
  `{"hooks": {"PostToolUse": [{"matcher": ".*", "hooks": [{"type": "command", "command": "<shell command>"}]}]}}`,
  run **without** an approval step, logged with the hook key
  `<settings path>:post_tool_use:def-<hash>`; the same value passed for one
  process as `-c 'hooks.PostToolUse=[…]'` runs too and writes nothing.

For Agent Time Travel (M5, `crates/ah-agents/src/muse.rs`): a launch with a
snapshot command in an AH-owned (isolated) home writes the **`ah-snapshot`
plugin** (one `PostToolUse` hook, `sh hooks/post-tool-use.sh`, 30 s timeout;
the script drains the payload and runs the snapshot command — recorder socket
included — with its output discarded and its failure ignored) under
`<home>/.ah/muse-plugins/ah-snapshot`, then installs and approves it with the
binary's own `muse plugins install --scope user` and `muse plugins approve`.
The command is written into the script because the hook environment is
scrubbed. A launch in the caller's own home passes the same hook for that
process only, as `-c 'hooks.PostToolUse=[…]'`, so nothing persists in the
operator's Muse configuration. The hook fires after every successful tool
call (plugin hooks have no matcher), as OpenCode's plugin does.
`preCompact`/`postCompact` also give the compaction observer (EP16) a hook
signal in addition to MSP `compaction` items (M7).

### How to skip the initial onboarding screens on first launch of the agent?

What was observed in an empty synthetic HOME [verified offline]:

- `muse exec` and `muse serve` need **no** onboarding: with `--provider echo`
  they ran to completion with an empty HOME and only created
  `$XDG_DATA_HOME/muse/…` (no config files are required).
- An untrusted workspace prints `muse: Agent delegation: auto unavailable:
workspace is untrusted.` and does not load the workspace's skills/rules.
  `--trust-workspace` trusts it for one run without saving; persisted trust
  lives in `$XDG_CONFIG_HOME/muse/trust.json` [inferred file name from strings].
- The TUI records `tui.foreign_context_notice_shown: true` in `settings.json`
  after showing a one-time notice about importing foreign personal context
  (Claude/Codex rules and skills) [key name verified in a TUI-written
  `settings.json`; that it is the only key the first launch needs is inferred
  and checked in M3].

Recommended automated launch recipe (to be confirmed for the TUI in M3, which
needs a PTY and is out of scope for M0):

```bash
HOME=<synthetic-home> \
XDG_CONFIG_HOME=<synthetic-home>/.config XDG_DATA_HOME=<synthetic-home>/.local/share \
TBH_CREDENTIAL_BACKEND=file \
muse --trust-workspace --approval-judge off --disable-sandbox  # AH sandbox outermost
```

plus a pre-seeded `settings.json` (`{"schema_version":1,"tui":{"foreign_context_notice_shown":true}}`)
and a projected credential (see [§Credentials](#credentials)). Unknown
top-level `settings.json` members are reported at startup, so AH must only
write keys the binary knows [verified from `muse config --help` text].

### Checkpointing (point-in-time restore of chat + filesystem)

- **Conversation rewind**: TUI `/rewind` — "Rewind conversation to an earlier
  input"; it requires an idle main conversation [verified strings]. Whether it
  restores files is unknown; nothing in help or strings mentions filesystem
  restore [open, offline: M7 tests it against the LLM mock].
- **Fork**: TUI `/fork` — "Branch this session from the latest message";
  MSP `session/fork` with `cutPoint.lastTurnId` copies history through a
  completed turn (an in-progress or unknown turn fails `forkBoundaryInvalid`,
  -32023) [verified schema].
- **Side chat**: `session/sideChat` and TUI `/side` start a side conversation
  with `sideFrom` provenance [verified schema/strings].
- **Worktrees**: `-w create` gives a session its own git worktree, and
  subagents can request worktree isolation [verified help].

There is no official chat+filesystem checkpoint. Agent Harbor keeps owning
filesystem snapshots (AgentFS / hooks) and uses MSP fork for the chat side.

### Session continuation (conversation resume)

- `muse resume --last` resumes the most recent session **for the current
  workspace**; `muse resume <uuid|name>` resumes a specific one (sessions get an
  allocated, name that can be changed; `/rename`, MSP `session/rename`) [verified help].
- `muse exec --session-id <uuid>` resumes headlessly [verified offline].
- Measured on Muse Code 1.4.14 (2026-11-15, against the scripted mock LLM,
  `llm-api-proxy test-server --agent-type muse` at `--base-url`): `muse exec`
  creates `sessions/<YYYY>/<MM>/<DD>/<session-uuidv7>/`, and the TUI
  `muse --base-url <url> --trust-workspace --disable-sandbox --approval-mode
never resume <uuid>`, given its prompt on the terminal, resumes it: the
  first model request of the typed turn carries the session's earlier turn.
  This is the native-id cell of
  `test_session_supervision_native_resume_history_matrix`, which proves the
  registry entry `muse/native_cli@1.4.14`.
- MSP `session/resume` loads a session, optionally from a client view cursor
  (returns only the suffix), with `history` preferences
  (request preference `auto|inline|snapshot|anchored`; the result reports the
  `HistoryMode` actually served: `anchoredSnapshot|inline|snapshot|none`) and
  `excludeItems` [verified schema].
- Persisted: the full durable event log (messages, tool calls/results,
  approvals, question outcomes, model ids, fork/subagent lineage). Filesystem
  state is not restored by resume.

### Where are chat sessions stored?

All paths below were [verified] on macOS by running offline sessions in a
synthetic HOME; `XDG_DATA_HOME` and `XDG_CONFIG_HOME` were both verified to
relocate the trees. On macOS Muse uses the XDG layout, not
`~/Library/Application Support`, for these trees.

Data root (`museHome` in MSP `initialize`): `${XDG_DATA_HOME:-$HOME/.local/share}/muse/`

| Path                                                                                              | Contents                                                                                                                                                                               |
| ------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sessions/<YYYY>/<MM>/<DD>/<session-uuidv7>/session.jsonl`                                        | Durable session event log (the source of truth; MSP `Session.path`).                                                                                                                   |
| `sessions/<…>/<session-uuidv7>/.session.lock`                                                     | Writer lock.                                                                                                                                                                           |
| `sessions/<…>/<session-uuidv7>/cli-<uuid>.log`                                                    | Per-process tracing log (`INFO tbh.local.* event="…" key=value…`).                                                                                                                     |
| `sessions/<…>/<session-uuidv7>/{cron.db, session.peer-history.sqlite3}`                           | SQLite stores for scheduled jobs and peer messages.                                                                                                                                    |
| `sessions/<…>/<session-uuidv7>/{approval-review/, subagent/}`                                     | Approval-review artefacts and child (subagent / reminder) session logs.                                                                                                                |
| `sessions/.msp-view-v1/<session-uuidv7>/{HEAD.json, index-*.bin, journal-*.bin, snapshot-*.json}` | MSP view projection cache (rebuildable).                                                                                                                                               |
| `sessions/.msp-maintenance-owner.lock`                                                            | Lock held by the process maintaining the MSP view cache.                                                                                                                               |
| `rewind-progress-v2/<uuid>.log`                                                                   | Rewind bookkeeping (written by `serve` even without a rewind; semantics unknown, M7).                                                                                                  |
| `session-index.db`                                                                                | SQLite index used by `session/list`, the picker and `--last`.                                                                                                                          |
| `tui-history.jsonl`                                                                               | TUI prompt history (`MUSE_SKIP_PROMPT_HISTORY` exists [inferred]). TUI only; `exec`/`serve` do not create it.                                                                          |
| `local-tracing/bootstrap/cli-<uuid>.log`                                                          | Startup tracing before a session is bound.                                                                                                                                             |
| `plugins/cache/builtin/…`, `skills/bundled/muse-core/skills/…`                                    | Unpacked built-in plugins and skills (written on first run).                                                                                                                           |
| `runtime/muse/{ms-<hash>.sock, ms-<hash>.sock.lease, sessions/<id>.json}`                         | Local runtime command socket and live-session registry (used by `session-message` and the TUI). Seen on a host where the TUI had run; not created by `exec`/`serve` [layout inferred]. |

Config root: `${XDG_CONFIG_HOME:-$HOME/.config}/muse/` — `settings.json`
(`schema_version: 1`), `auth.json` (file credential backend), `trust.json`
[inferred], lock files `.settings.json.lock` and `.auth.json.lock` [verified names].
Offline `exec`/`serve` runs in an empty synthetic HOME did not create the
config root at all [verified].

Outside HOME-relative XDG paths:

- **Session-name authority** (session-name allocation): the directory
  `session-name-authority/` holds `authority.json` and `session-names.db`
  (SQLite).
  - **macOS:** `Library/Application Support/Muse/session-name-authority/`
    under the **account's home from the password database**, not under
    `$HOME`: the binary imports `getpwuid`/`getpwuid_r`, and with 1.4.15 an
    offline `muse exec --provider echo` in a synthetic HOME, XDG roots and
    `TMPDIR` reaches the real account's `Library/Application Support/Muse`
    every time (a Seatbelt profile that kills the process on any read or
    write there killed it; with a plain deny the run completes and no
    authority appears in the synthetic HOME) [verified, 1.4.15, m4,
    2026-11-17]. The 1.4.15 real-binary test runs created and wrote the real
    authority (the earlier 1.4.8 observation that offline runs created none
    in the synthetic HOME is consistent with this). Nothing relocates
    it: `HOME`, the `XDG_*` roots, `CFFIXED_USER_HOME`,
    `MUSE_EXPERIMENTAL_MACOS_SANDBOX_USER_LOOKUP=0|1`,
    `MUSE_EXPERIMENTAL_SESSION_NAMES_METADATA`,
    `MUSE_EXPERIMENTAL_LOCAL_SESSION_MESSAGING`,
    `MUSE_EXPERIMENTAL_INDEPENDENT_SESSION_ORCHESTRATION=0` and top-level
    `experimental`/`features` members in `settings.json` (refused as
    "unknown top-level member") all left it in place, and no `MUSE_*`
    variable names its directory [verified, 1.4.15]. It is therefore
    **host-global per account**, like the Keychain and the managed
    preferences below: every Muse that AH launches on macOS with a synthetic
    HOME, sandboxed or not, shares the host account's authority, and its
    session names are allocated against the operator's own sessions
    [inferred]. A Seatbelt-sandboxed launch that denies the directory runs
    without it (see Tests below).
  - **Linux:** `~/.local/share/muse/session-name-authority/`, under the XDG
    data root [verified location, 1.4.15, gpu-server-002]. An offline
    `muse exec --provider echo` in a synthetic HOME, XDG roots and `TMPDIR`,
    run under `strace -f -e trace=%file` in a mount namespace with a tmpfs
    over the real `~/.local/share/muse`, made no access at all to the real
    data root and touched no `session-name-authority` path, real or
    synthetic [verified, 1.4.15, gpu-server-002, 2026-11-18], so the Linux
    real-binary tests leave the real authority alone. Whether a run that
    does allocate a name follows `$XDG_DATA_HOME` is not known [inferred].
  - **Tests:** the real-binary tests in `crates/ah-agents` launch `muse` on
    macOS through a wrapper that runs it under `/usr/bin/sandbox-exec` with
    a profile denying reads and writes (`file-read*`, `file-write*`) under
    the `Library/Application Support/Muse` subpath of the password-database
    home
    (`crates/ah-agents/src/test_support/muse_seatbelt.rs`); Muse 1.4.15
    tolerates the denial, including tool use against the scenario LLM mock
    and its own tool sandbox [verified]. Where `sandbox-exec` is missing
    those tests record a tracked skip rather than run Muse unconfined.
- **Enterprise configuration planes** (`muse config status`): a system file and
  **macOS managed preferences**, each with a `defaults` and a `policy` plane
  [verified]. These are machine-wide and are not isolated by a synthetic HOME.
  AH must record the `Generation` hash from `muse config status` in launch
  diagnostics so a managed policy that changes behaviour is visible.
- **macOS Keychain** when the credential backend is `keychain` (see
  [§Credentials](#credentials)) — also not isolated by HOME.

Windows and Linux paths follow the same XDG resolution on Linux [inferred];
Windows paths are unknown [NEEDS-LIVE on a Windows host, M14].

### What is the format of the persistent chat sessions?

`session.jsonl` is JSON Lines with two kinds of line [verified structure;
field values below are invented]:

1. **Transaction frames** wrapping one or more records:

   ```json
   {
     "retained_frame": "session_permission_transaction",
     "frame_schema_version": 1,
     "outer_log_ordinal": 0,
     "transaction_id": "<uuid>",
     "children": [{ "child_index": 0, "record_json": "{…escaped record…}" }],
     "content_sha256": "sha256:<hex>"
   }
   ```

2. **Records** (the same envelope `muse exec --json` streams on stdout):

   ```json
   {
     "schema_version": 1,
     "id": "<uuidv7>",
     "stream": { "kind": "session", "id": "<session-uuid>" },
     "sequence": 5,
     "recorded_at": 1780000000000000,
     "record_type": "event",
     "durability": "durable",
     "causation_id": "<command-uuid>",
     "payload_type": "run.lifecycle.started",
     "payload_schema_version": 1,
     "payload": {
       "kind": "run_started",
       "command_id": "<uuid>",
       "run_stream": { "kind": "run", "id": "<uuid>" },
       "prompt": "<prompt text>"
     }
   }
   ```

   - `stream.kind` ∈ `session | run | task`; `record_type` ∈ `event | status |
reconciliation`; `durability` ∈ `durable | ephemeral`; `recorded_at` is in
     microseconds.
   - `payload_type` values seen in offline runs: `runtime.session.metadata`,
     `runtime.session.route_facts`, `session.workspace_branch.observed`,
     `session.opened.observed` (carries `security_mode`, `credential_backend`,
     `keychain_fallback_reason`, `client_info_name/version`),
     `runtime.session` (`security_mode`, `agent_tree_initialized`),
     `session.startup_phases.observed`, `runtime.command.accepted`,
     `runtime.command_intake.*`, `session.run.linked`, `turn.input.user`
     (ephemeral), `run.lifecycle.started`, `task.stream.linked`,
     `task.lifecycle.{proposed,accepted,scheduled,side_effect_intent,started,completed,failed}`,
     `run.output.delta` (ephemeral), `run.terminal.completed` (`terminal`,
     `text`, `reason`), `session.name.changed`, `session.resumed`, `session.end`
     (`exit_reason`, `uptime_ms`).
   - Tool-call, approval and question records were captured in M5 with the
     M2 LLM mock; compaction was not produced (M7). The full record
     catalogue, the conversation mapping, tool-id correlation and the
     fixtures are in
     [docs/research/Muse-Session-File-Format.md](../../docs/research/Muse-Session-File-Format.md).
     In the log every record is a session-stream projection: the
     conversation is in `runtime.session` records of `payload.kind: "run"`
     (`started` = the prompt, `assistant_message_committed`,
     `assistant_tool_calls_committed` with the provider `call_id`,
     `tool_result_batch_committed`), and the run/task stdout records of
     `exec --json` are not logged.

**Projection.** `muse trace inspect --session-log <session.jsonl> [--all-runs|--run-id …] --format json`
renders the log offline, and `muse export --session <id|path> --out <file> [--redacted]`
writes one self-contained JSON document (`export_schema_version: 1`,
`exporter_version`, `sessions[]` with `session_id`, `trajectory_id`,
`root_session_id`, `turn_count`, `step_count`, `accepted_spawns`,
`session_end`; `events[]` with the raw envelope plus `derived`; `diagnostics`
counters for unparseable lines, unknown kinds, gaps, duplicates) [verified offline].
Export reads only local files.

**Trimming.** Surgical trimming is **not** recommended: frames carry
`content_sha256` and `outer_log_ordinal`, records carry per-stream
`sequence` numbers and causation chains, and a parallel MSP view cache exists.
Agent Time Travel should use MSP `session/fork` with a `cutPoint` (native,
verified in schema) instead of an `AgentSessionWriter` that edits files.
Whether a hand-trimmed log is accepted is an open question for M7.

### Reverse‑engineering policy for session formats

Follow the template policy with one change: fixtures are generated by the
**real binary** in a synthetic HOME, using the built-in `echo` provider for
lifecycle records and the AH LLM mock for tool, approval, question and
compaction records. Checked-in fixtures contain only invented prompt text and
are tagged with the Muse version and MSP schema fingerprint.

### How to run the agent with a set of MCP servers?

- **Global/project config**: `mcpServers` in `settings.json`; `muse mcp
login <server>` authorizes a streamable-HTTP entry with OAuth (`--headless`
  prints the URL and reads the redirect; `--callback-port`) [verified help].
  A file named `mcp.json` is referenced in strings [inferred project scope].
- **Per-session (MSP)**: `session/start` / `session/resume` accept
  `config.mcpServers: { <name>: <server> }` where `<server>` is a closed union
  on `transport`: `{transport: "stdio", command, args?, env?, framing?, mode?}`
  or `{transport: "streamableHttp", url, headers?, mode?}`; `mode` is
  `required` (default) or `optional` [verified schema]. Gating by the
  `sessionMcp` capability (`MUSE_ENABLE_SESSION_MCP` exists) is [inferred].
- **Per-run CLI**: `-c <KEY=VALUE>` sets one setting for a run (JSON values;
  secrets only as whole-value `${VAR}`; unknown keys refuse the run). Verified
  offline: `-c 'mcpServers={…}'` is **refused** ("address one server
  (`mcpServers.<name>`) or field, never the whole map"), while
  `-c 'mcpServers.<name>={"command":"…"}'` is accepted and starts the server
  (a server that exits at once fails the run as a required server). AH's `--mcp`
  flags therefore map to one `-c mcpServers.<name>=…` per server.
- **Settings form of one server** [verified offline, M3, Q9]: the `-c` value
  (and an `mcpServers` entry in `settings.json`) uses the _settings_ spelling,
  which differs from the MSP wire form above. `transport` is `"stdio"` (the
  default; needs `command`, refuses `url`) or `"streamable_http"` (needs
  `url`); the MSP spelling `streamableHttp`, other spellings and a `type` key
  refuse the run. There is no SSE transport. `env` (stdio) and `headers`
  (HTTP) values are _secret leaves_: each must be exactly one `${VAR}` naming a
  variable in Muse's environment, and a literal value refuses the run.
- **AH mapping** (`crates/ah-agents/src/muse.rs`, `mcp_config_overrides`):
  stdio/local servers become `{"transport":"stdio","command",…,"args",…}`,
  HTTP servers `{"transport":"streamable_http","url",…}`; every `env`/`headers`
  value is passed as a generated variable `AH_MUSE_MCP_<server>_<entry>`
  (indices, so names cannot collide) and referenced as `${AH_MUSE_MCP_…}`; an
  SSE server is refused with a configuration error rather than dropped, and a
  server name outside `[A-Za-z0-9_-]` is refused (it would address another
  dotted path). `mode` stays at its default, `required`, so a configured
  server that fails to start fails the run visibly.

**Agent Harbor's Extensions facets** for Muse: MCP servers **supported**
through the per-server `-c mcpServers.<name>=…` overrides above (a launch
argument, so nothing persists in the operator's configuration); skills
**unverified** (Muse reads skills, but Agent Harbor has no Muse skill writer
yet); plugins unverified.

### Skills, instructions and custom agents

Muse has no official public documentation; these facts come from the local
`muse` 1.4.15 (`--help` and strings in the binary), checked 2026-12-04, and
from the survey
[Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md](../../docs/research/Agent-Configuration-Survey-2026-12/Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md).

- **Skills:** `$XDG_CONFIG_HOME/muse/skills/`, project `.agents/skills/`,
  `.claude/skills`, `.codex/skills`, plugin and built-in skills. `muse skills
list|enable|disable|user-only|install|import --from claude|codex|validate`
  manages them. Workspace skills load only in a trusted workspace
  (`--trust-workspace`).
- **Commands:** skills are the user-invocable commands; plugins may ship
  `commands/*.md`. The argument syntax is not documented.
- **Instructions:** `AGENTS.md` (`muse init` writes one) plus rules; Claude
  and Codex rules and skills are imported as "foreign personal context"
  unless `--no-foreign-personal-context` (`exec` only) or the settings
  `context.foreign_personal_rules` and `context.foreign_personal_skills`
  are `false` (every mode).
- **Custom agents:** only the ephemeral `--agents <JSON>` overlay and presets
  (`--preset`); there are no agent definition files.

### Credentials

Facts, measured with Muse Code 1.4.15 (`muse --version`: `1.4.15-R8339.1`) on
Linux on 2026-12-11 (SAC-M15) in session-private homes with dummy values,
`TBH_CREDENTIAL_BACKEND=file`, no network (`unshare -rn`) and local stand-ins
for Meta's endpoints, and from the strings of the unwrapped binary. No
operator credential file, Keychain or Secret Service was read, and `muse
login` was never run.

- `META_API_KEY` in the environment always takes priority over the stored
  credential [verified: with a login file present, `META_API_KEY=x muse usage
  --json` answers `"reason":"api_key"`]. An **empty** `META_API_KEY` is treated
  as unset [verified: an API-key file still answers `api_key`, no file answers
  "not logged in"].
- `muse auth set [--provider meta] --api-key-stdin` stores a Meta API key read
  from stdin only [verified help, and verified writing the file below].
- **Credential backend** (`TBH_CREDENTIAL_BACKEND`): values `file`,
  `keychain`, and an automatic `keychain_fallback_file` (keychain failed, file
  used; `keychain_fallback_reason` e.g. `interaction_not_allowed`), recorded in
  every `session.opened.observed` record [verified field names; values from
  strings]. The default is the Keychain on macOS and the Secret Service on
  Linux; the Nix package's wrapper sets `TBH_CREDENTIAL_BACKEND=file` unless
  the variable is already set [verified in the wrapper script], so on Nix
  hosts the login is in the file below. Whether the file backend avoids every
  Keychain access on macOS is Q3 (NEEDS-LIVE).
- **File backend**: `${XDG_CONFIG_HOME:-$HOME/.config}/muse/auth.json`
  [verified; with `XDG_CONFIG_HOME` unset the file went to
  `$HOME/.config/muse/auth.json`], mode `0600` [verified], beside the lock file
  `.auth.json.lock` (`0644`, empty). Whenever a credential is present Muse
  also writes a non-secret fingerprint file under
  `$XDG_DATA_HOME/muse/model-catalog/` [verified]. The document is
  `{"schema_version": 1, "providers": {"meta": <entry>}}`; `muse logout`
  leaves `{"schema_version": 1, "providers": {}}`, and a `schema_version`
  other than 1 reads as not logged in [verified]. The entry is one of:
  - a **Meta API key**: `{"api_key": "…"}` [verified, written by `muse auth
    set`];
  - a **Meta-account login**: the serde struct `OAuthTokens`, `access_token`,
    `refresh_token`, `expires_at`, `obtained_via`, `api_key`, `api_base_url`,
    `user_full_name`, `user_email`, `user_avatar_url`, `subs_active`, with
    `"mechanism": "oauth"` beside them, flat under `meta` [field names from
    strings; shape verified: Muse recognises a login only with both
    `mechanism: "oauth"` and `obtained_via`; `refresh_token` and `expires_at`
    are optional; a nested `{"oauth": {…}}` is not recognised]. The real
    `obtained_via` value and the unit of `expires_at` are not known (Muse
    accepted invented values).
- **The login is two stages** [verified against stand-ins]: an OIDC device
  grant (`/oidc/device/authorization`, `/oidc/device/token`, base
  `TBH_AUTH_BASE_URL`), then a **key mint**: `POST <TBH_MINT_BASE_URL,
default https://api.meta.ai>/muse-code/key` with `Authorization: Bearer
<access_token>`, `x-api-version: 1.0.0` and body `{"onboard":false}`. Muse
  stores the minted `api_key` and `api_base_url` in the entry (rewriting the
  file, keys sorted, still `0600`) and calls the models with the minted key; a
  later run reuses it without minting again.
- **Muse 1.4.15 never presents the refresh token** [verified]: with
  `expires_at` long past, `usage` and `exec` went straight to the mint with the
  old access token, and on a 401 from the mint Muse made no refresh attempt
  and printed "your saved login is no longer valid. Log in again or use a
  different account." The binary's only `grant_type=refresh_token` strings
  belong to MCP OAuth (`muse mcp login`). The earlier reading of "still
  unauthorized after a token refresh" as a refresh-token grant was wrong: it
  is the 401 lane of the mint.
- **Logged-in check: `muse usage --json`** [verified]; it runs no model turn.
  No credential: "not logged in: run \`muse login\` first", exit 1. An API key
  (stored or `META_API_KEY`):
  `{"allowance":null,"hint":null,"reason":"api_key","schemaVersion":1}`, exit 0,
  fully offline. A login: it calls the mint, so it answers
  `"reason":"no_allowance"` (exit 0) when the mint answers 200, "usage refresh
  failed (transient)" (exit 1) when the mint is unreachable, and "usage
  refresh failed (credential_rejected)" (exit 1) on a 401.
- **Stand-in hooks**: `--base-url <URL>` (models at `<URL>/muse-code/models`),
  `TBH_AUTH_BASE_URL`, `TBH_MINT_BASE_URL`, and after a mint the stored
  `api_base_url` [verified].
- `muse exec --api-key-stdin` reads the provider key from stdin for one run
  [verified help].
- MCP OAuth tokens (`muse mcp login`) are stored separately; location unknown.

How Agent Harbor supplies credentials without touching the operator's
logged-in session (`specs/Credential-Automation.md` CRED-REQ14 and § Muse
Code: an API key and a Meta-account login; SAC-M15):

1. **Accounts.** `ah credentials add muse NAME` stores a Meta API key read
   from stdin (or typed without echo), never an argument. `ah credentials
import muse NAME` reads the file-backend `auth.json` above (or the file
   `--secret-file` names) and stores its `meta` entry verbatim; it never
   writes the source. The API key is a static key sealed for every device of
   the vault. The Meta-account login has a single holder: it stays on the
   device that imported it until it is measured that a mint on one host does
   not revoke the key another host minted (each holder mints its own key from
   the shared access token).
2. **Keychain and Secret Service.** Not read: the item names are unknown
   (Q5). An import that finds no file login is refused with the command that
   signs Muse in once more into a temporary file with
   `TBH_CREDENTIAL_BACKEND=file` and imports that file, leaving the existing
   login untouched.
3. **Launch.** Every AH launch runs Muse with `TBH_CREDENTIAL_BACKEND=file` and
   `XDG_CONFIG_HOME` inside the launch home. With a stored account, `ah agent
start` writes the entry as `<launch home>/.config/muse/auth.json` (mode
   `0600`) before the launch, for both credentials, so the key never reaches
   the environment Muse's tools inherit (Q12), and blanks an inherited
   `META_API_KEY` unless the launch configures a key. A login Muse rewrote
   after a mint is re-imported into the account at the next launch (the
   managed-home freshness rules). Without an account the adapter passes only
   `META_API_KEY`; the operator's own login is never read, copied or
   refreshed. ☐ A launch without a stored account is refused
   (`muse_env_key_untrusted`) under
   a third-party grant or in a repository that the operator hasn't trusted. The
   message asks for a stored account (`ah credentials add muse NAME`), which such a launch
   can use. All code that runs in a session can read the key that the session uses, so
   the page of that command recommends a key with a narrow scope that can be revoked, or
   a placeholder that the proxy replaces. _Design choice, 2026-12-27._
4. `ah credentials mint --provider muse` is refused with pointers to `add
muse` and `import muse`.

```yaml
# ah:credentials
kind: static-key | single-holder-login # Meta API key; Meta-account login (OIDC device grant + per-holder key mint)
native_paths:
  [
    '${XDG_CONFIG_HOME:-~/.config}/muse/auth.json (file backend, 0600)',
    'macOS Keychain (default; item name unknown, Q5)',
    'Linux Secret Service (default off Nix)',
  ]
auth_modes: ['api_key', 'oauth_device_login']
rotation: none-observed # Muse 1.4.15 never presents the refresh token
reuse_detection: unknown # whether a key mint revokes other holders' minted keys (CRED-REQ14 measurement)
headless_token: META_API_KEY
token_lifetime: null # access-token and minted-key lifetimes not measured
subscription_backed: unknown # Meta account plans exist ("/cost Show your subscription plan"); whether META_API_KEY draws on them is unknown
multi_executor: api-key shared; login single-holder until the mint-revocation measurement
```

### Agent Harbor Output Options Mapping

| AH Options                    | Agent Native Option | Notes                                                                  |
| ----------------------------- | ------------------- | ---------------------------------------------------------------------- |
| `--output-format=text`        | (default TUI)       | Full-screen TUI.                                                       |
| `--output-format=basic-text`  | `muse exec`         | Final text on stdout; status on stderr.                                |
| `--output-format=json`        | `muse exec --json`  | JSONL stream; AH keeps the last `run.terminal.*` record as the result. |
| `--output-format=stream-json` | `muse exec --json`  | Same stream, consumed incrementally.                                   |
| `--non-interactive`           | `muse exec`         | Add `--approval-mode never` or AH-owned approval via MSP.              |

| Output Format | Output Flavor | Non-Interactive | Supported | Fallback                                                    |
| ------------- | ------------- | --------------- | --------- | ----------------------------------------------------------- |
| text          | native        | no              | ✓         | -                                                           |
| basic-text    | native        | no              | ~         | `exec` is single-shot; interactive basic-text not available |
| json          | native        | yes             | ✓         | -                                                           |
| stream-json   | native        | yes             | ✓         | -                                                           |
| any           | ah            | any             | ~         | Normalize from MSP items or `exec --json` records (M5/M6)   |

### Known issues and quirks

- The model catalog is fetched before every run. In `exec` a missing or
  malformed catalog is fatal (`failed to fetch model catalog: …`); `serve`
  logs the failure, starts in a "logged-out fallback", accepts sessions, and
  then fails every turn with `modelError` "not logged in" [both verified
  offline]. An MSP client must treat that error as "catalog/credential
  problem", not as a missing login. Any proxy or mock must serve the catalog.
- Reminder agents run as child sessions on every turn, adding model calls and
  `reminderChild` items (some `failed` with the `echo` provider) [verified];
  scripted scenarios must launch with `--disable-reminders` (exec) or account
  for them.
- The approval judge (`--approval-judge on`, default) is an LLM call that may
  decide approvals; AH must pass `--approval-judge off` so approvals are
  deterministic and visible to AH.
- `muse resume --last` and `muse export --last` are scoped to the current
  workspace, and `export` with no `--session` on a TTY opens a picker; AH must
  always pass explicit ids.
- Foreign personal context (Claude/Codex rules and skills) is imported by
  default. AH launches keep `CODEX_HOME`/`CLAUDE_CONFIG_DIR` inside the
  synthetic HOME, and pass no foreign-context switch of their own: the launch
  mode never sets a value (SAC-M11, approval: pending), so
  `agent-config.context.read-other-agents = false` alone turns the import off,
  as `-c context.foreign_personal_rules=false -c
context.foreign_personal_skills=false` in every launch mode; no launch
  mode passes `--no-foreign-personal-context`.
- Nested sandboxing: Muse's own sandbox (Seatbelt / embedded Bubblewrap
  [inferred]) inside AH's sandbox is untested; default to `--disable-sandbox`
  under AH sandboxing, unless `agent-config.agent-sandbox` sets the sandbox
  (its `--sandbox-network`, `--permission-profile` or `--disable-sandbox`
  among the agent-config arguments replaces the launcher's choice; SAC-M11,
  approval: pending).
- `muse` binary is large (~350 MiB); the rolling version window must account
  for disk use on CI hosts.
- `exec --json` writes `session.opened.observed` with
  `"credential_backend":"file"` into `session.jsonl` when
  `TBH_CREDENTIAL_BACKEND=file` is set [verified offline, M3]; AH's
  isolation test checks it to prove the Keychain backend was not selected.
- Muse 1.4.8 inspects a finished hook process with the first `ps` on
  `PATH` (`ps -ww -o ppid=,lstart=,args= -p <pid>` is in the binary). With
  nixpkgs' `procps` (`procps-1003.1-2008`, which Agent Harbor's dev shell
  puts on `PATH`) first, every hook run is reported `timed_out` after its
  full timeout although the hook finished and its command ran [verified,
  M5: bisected to that one `PATH` directory]; a launch from that
  environment stalls each tool call by the hook timeout. The hook test runs
  Muse with that directory removed from `PATH`; production launches inherit
  the caller's `PATH` (fixing the launch environment is an open M14
  deliverable in
  [Muse-Build-Integration.milestones.org](../../milestones/Muse-Build-Integration.milestones.org)).
- Muse 1.4.28 (`Muse Code 1.4.28 (1.4.28-R10562.1)`) writes no hook-run
  record: no `hook_run_*` entry in `session.jsonl`, and none anywhere under
  its home [verified 2026-12-22, Linux x86_64]; Muse 1.5.5 (`Muse Code
1.5.5 (1.5.5-R11585.1)`) writes no `hook_run_*` entry in `session.jsonl`
  either [verified 2026-12-27, Linux x86_64]. A hook's run is then
  observable only through its own effects; the snapshot-hook test counts
  the snapshot command's runs, and checks Muse 1.4.8's `hook_run_terminal`
  record when one is written.
- A headless `exec` with an approval mode that asks (`untrusted`,
  `on-request`) and no client waits indefinitely for an approval [verified,
  M5]; Agent Harbor's `exec` launches pass `--approval-mode never`, and
  approvals belong to the MSP host (M6).
- The adapter's launch recipe (`crates/ah-agents/src/muse.rs`) also sets
  `MUSE_DISABLE_APPROVAL_JUDGE=1`, because `serve` has no `--approval-judge`
  flag; that the variable disables the judge is [inferred from strings] and
  is checked against the LLM mock with MSP approvals in M6.

### Agent-Question Automation & Capability-Model Obligations

Facts that feed `crates/ah-scenario-format/src/agent_question/*`:

- **Genuine question tool**: `request_user_input` [verified offline, M1:
  declared in `agent-requests/muse/1.4.8/tools.json`, inside the `muse`
  namespace tool, under `exec --user-input-auto-resolve` and under `serve`
  with `userInputDialogs: true`; absent otherwise — see
  [§Provider wire shape](#provider-wire-shape-offline-capture-m1)].
  `request_user_input_async` is a binary string (the model is told "Prefer
  `request_user_input_async` when offered") but was not declared in any M1
  launch, so the registry claims only `request_user_input` until a capture
  shows the async variant.
- **Question shape**: per question `id`, `header`, `question`, `options`
  (`label`, `description?`), `selection.mode single|multiple` with
  `maxSelections`; free-text answers allowed [verified schema]. Limits from
  the tool declaration [verified, M1]: 1–3 questions, 2–3 options, header ≤12
  characters, question ≤500, option label ≤80, description ≤240, multi-select
  bounds 1–3 (the tool declaration spells them `min_selections` /
  `max_selections`), `auto_resolution_ms` 60000–240000.
- **Transports (`surfaced_over`)**: MSP `userInput/request` (structured,
  preferred) and the native TUI (`/questions` — "Answer pending questions")
  [verified schema/strings]. Headless `exec` offers the tool only with
  `--user-input-auto-resolve`, which auto-cancels prompts — so `exec` is
  **not** a question transport.
- **Approval gate**: separate from questions (`approval/request`), so Muse is
  **not** `ApprovalGateOnly`.
- **Native-TUI recognizer verdict**: expected **StructuredChoice** (the TUI
  renders a question dialog), but no golden screen exists yet. M8 captures one
  from the real TUI against the LLM mock. No recognizer is written before that
  golden exists, and the verdict is never faked to fill the table.
- **Modes**: no plan _mode_ — `/plan` is a bundled **skill** (`skills/plan/SKILL.md`,
  also `/skill plan`) and must not be modelled as a mode. A **goal** mode exists:
  TUI `/goal <objective>|edit|clear|cancel|stop|pause|resume` (`SlashCommand`)
  and MSP `goal/set` (structured) [verified strings/schema]. Approval behaviour
  is selected per session (`--approval-mode`, MSP `session/setApprovalMode`,
  permission profiles).

How each template obligation is met (all in milestone M8 unless noted):

| #   | Obligation                               | Muse plan                                                                                                                                                                                                                                                                                     |
| --- | ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | `QuestionAgent` variant + `software_key` | `QuestionAgent::Muse` → `AgentSoftware::Muse` (variant added in M3)                                                                                                                                                                                                                           |
| 2   | Version-aware capability descriptor      | `muse >=1.4.8`: tool `request_user_input` (no `_async`: not declared in the M1 capture), single/multiple choice + free text, `plan_mode_only: false`, `surfaced_over: [Msp, NativeTui]`, `request_permission_gate: false`; limits from the M1 fixture (≤3 questions, 2–3 options, header ≤12) |
| 3   | Captured request fixtures                | `agent-requests/muse/1.4.8/{tools.json,request.json,models.json}` — captured in M1 (normalized, invented prompt; redaction test `test_muse_agent_request_fixtures_are_redacted`)                                                                                                              |
| 4   | Native-TUI recognizer verdict            | StructuredChoice once a golden exists; until then the cell is a tracked pending entry                                                                                                                                                                                                         |
| 5   | Golden screen                            | Captured from the real TUI against the scenario mock, at the `ADAPTIVE_SIZES` geometries                                                                                                                                                                                                      |
| 6   | Mode entry                               | `default` (no entry); `goal`: `SlashCommand("/goal <objective>")` in the TUI, MSP `goal/set` on the MSP transport. No `plan` mode row                                                                                                                                                         |
| 7   | Real-agent E2E matrix entry              | `matrix_native_tui.rs` cell (human path + Manager path); an MSP-path cell answering through `userInput/answer`                                                                                                                                                                                |
| 8   | Capability-model upkeep                  | Version detection from `muse --version` + MSP `schema.fingerprint` (M12)                                                                                                                                                                                                                      |

## Agent Harbor Integration Details

Sections beyond the template that the integration milestones depend on.

### Muse Session Protocol (MSP) summary

Wire format [verified by an offline `muse serve --provider echo` session]:
JSON-RPC 2.0, one JSON object per line on stdin/stdout; server notifications
carry an extra top-level `emittedAtMs`. Exported with
`muse schema generate-json-schema --out DIR [--experimental]` and
`muse schema generate-ts --out DIR [--experimental]` (`msp.schema.json`,
`manifest.json` with `fingerprint` and `schemaVersion: 1`, or `msp.d.ts`).

- **Stable surface**: 69 methods, 40 notifications, 2 server→client requests,
  37 error codes. The experimental surface (opt-in with
  `initialize.capabilities.experimentalApi: true`) adds 26 methods (e.g.
  `account/*`, `settings/*`, `permissionProfile/list`,
  `session/setPermissionProfile`, `mcpServer/*`, `log/*`, `projection/*`,
  `worktree/list`, `admission/*`), 8 notifications and `admission/request`.
- **Handshake**: `initialize { clientInfo{name,title?,version}, capabilities{experimentalApi?, requestedCapabilities?, optOutNotificationMethods?, userInputDialogs?} }`
  → `{ serverInfo{name:"muse",version}, userAgent, museHome, platformFamily, platformOs, schema{version,fingerprint}, grantedCapabilities, experimentalApi, sessionDurability: durable|ephemeral, sandboxAvailability }`,
  then the `initialized` notification. Grantable capabilities: `userShell`,
  `sessionMcp`, `sessionListStream`, `feedback`, `computerUseSetup`,
  `computerUseHostSetup`, `sessionRename`.
- **Sessions**: `session/start` (`commandId` UUIDv7 required, `workspaceRoot`/
  `workspaceRoots`, `approvalMode`, `modelId`, `providerId`,
  `permissionProfile`, optional caller-chosen `sessionId`, `config.mcpServers`),
  `session/resume`, `session/fork`, `session/read`, `session/list` (filters,
  paging), `session/rename`, `session/compact`, `session/setModel`,
  `session/setReasoningEffort`, `session/setApprovalMode`, `session/sideChat`,
  `session/userShell`; notifications `session/started|statusChanged|closed|tokenUsage|contextUsage|modelChanged|approvalModeChanged|branchChanged|goalChanged|todoListChanged|nameChanged|listChanged|…`.
- **Turns**: `turn/start` (`input[]` of `text|image|skill|video` parts,
  `ifBusy: queue|steer|replace`, per-turn `reasoningEffort`), `turn/steer`
  (`expectedTurnId` race guard), `turn/interrupt`, `turn/cancel`,
  `turn/unqueue`; notifications `turn/started`, `turn/foregroundCompleted`,
  `turn/completed` (`terminal: completed|failed|cancelled`, `usage`,
  `timeToFirstTokenMs`), `turn/retryScheduled`, `turn/modelRetryScheduled`,
  `turn/retracted`. Mid-turn failures arrive on `turn/completed`, never as
  JSON-RPC errors.
- **Items** (`item/started|delta|updated|completed`, `item/readOutput`): kinds
  `userMessage`, `agentMessage`, `reasoning`, `toolCall` (`toolName`,
  verbatim `args`, provider `callId`, `approvalId`, failure fields),
  `userShell`, `subagent`, `workflow`, `reminderChild`, `compaction`,
  `hookRun`, `sideChat`, `webSearch`, `monitorFeed`. Every event has a
  strictly monotonic `viewCursor`; `view/subscribe {after}` replays without gaps.
- **Approvals**: server request `approval/request { approvalId, availableChoices[{choiceId, decision, label, scope: once|session|localPersistent, acceptsFeedback?, rulePreview?}], currentRequirementId, subject{kind: shell|fileAccess|network|unixSocket|process|tool, command?, path?, host?, port?, …}, toolName, toolCallId, itemId, turnId, judgeEscalated, protectedWrite, rawArgs, subagentOrigin? }`.
  The reply is only a presentation receipt; the decision is the
  `approval/decide { approvalId, choiceId, requirementId, commandId, feedback? }`
  command. Multi-stage approvals re-issue `approval/request` with a new
  requirement (`terminal: false`). `approval/listPending` lists open ones.
  Wire approval modes: `allowAll | promptUnmatched | onRequest | denyUnmatched`.
  Named permission profiles: `:read-only`, `:ask-me`, `:auto-review`,
  `:unrestricted` [verified via experimental `permissionProfile/list`].
- **Questions**: server request `userInput/request { userInputId, questions[{id, header, question, options[{label, description?, preview?}], selection{mode: single|multiple, maxSelections?}}], toolName, toolCallId, itemId, turnId, autoResolutionMs? }`;
  answered with `userInput/answer { userInputId, answers[{questionId, selectedLabel? | selectedLabels? | freeText?, note?}], commandId }`;
  also `userInput/cancel|interrupt|clarify`, notifications
  `userInput/requested|engaged|settled`. A client declaring
  `userInputDialogs: false` is not sent the request.
- **Goals and tasks**: `goal/set|edit|pause|resume|clear` and
  `session/goalChanged`; `task/list|background|stop|stopAll`;
  `subagent/*`; `workflow/*`; `recap/*`; `usage/read`; `model/list`;
  `skill/*`, `plugin/*`, `hook/list`.

### Comparison with ACP

| Concern           | ACP                                         | MSP                                                                                        |
| ----------------- | ------------------------------------------- | ------------------------------------------------------------------------------------------ |
| Transport         | JSON-RPC over stdio                         | JSON-RPC 2.0 over stdio, line-delimited; one client per `muse serve` process               |
| Session creation  | `session/new`, `session/load`               | `session/start`, `session/resume` (cursor replay), `session/fork`, `session/sideChat`      |
| Prompting         | `session/prompt` (blocks until done)        | `turn/start` returns an admission ack; completion is `turn/completed`; queue/steer/replace |
| Streaming         | `session/update` notifications              | `item/*` with monotonic `viewCursor`, `view/subscribe` replay                              |
| Permissions       | `session/request_permission` (one response) | `approval/request` receipt + `approval/decide` command; multi-stage requirements           |
| Questions         | none in core ACP                            | `userInput/request` + `userInput/answer` (structured options)                              |
| Idempotency       | none                                        | client-minted UUIDv7 `commandId` on every mutation                                         |
| Compaction / fork | not in core ACP                             | `session/compact`, `session/fork` (`cutPoint`)                                             |
| Versioning        | protocol version                            | `schemaVersion` + stable-surface `fingerprint`; experimental opt-in                        |

### API endpoints, environment variables and network (monitoring input)

Hosts and paths found in the binary [inferred unless noted]:

| Host / path                                                                                                                                            | Role                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `https://api.meta.ai/v1`                                                                                                                               | Default Meta provider base URL ("Override the Meta provider base URL" = `--base-url`).                                                                                                                                                                                                                                                                                                                                                      |
| `/v1/responses`, `/v1/responses/input_tokens`, `/v1/chat/completions`                                                                                  | **[verified offline, M1]** The `meta` provider sends inference as `POST /v1/responses` (OpenAI Responses API, `stream: true`), under both `exec` and `serve`. `/v1/responses/input_tokens` and `/v1/chat/completions` were not requested in any M1 run. Request shape and the accepted response dialect: [§Provider wire shape](#provider-wire-shape-offline-capture-m1). The real response stream needs one live capture (M9, NEEDS-LIVE). |
| `/muse-code/models`                                                                                                                                    | **[verified]** Model catalog, fetched with `GET` before the first turn: `--base-url http://127.0.0.1:P/v1` made Muse request `GET http://127.0.0.1:P/muse-code/models` (the `/v1` suffix is dropped). A missing or unparseable catalog aborts the run. Schema the binary accepts: [§Provider wire shape](#provider-wire-shape-offline-capture-m1).                                                                                          |
| `/muse-code/config`, `/muse-code/search`, `/muse-code/feedback`, `/muse-code/browser_open`, `/muse-code/telemetry/traces`, `/muse-code/telemetry/logs` | Remote config, hosted search, feedback, and telemetry on the same origin.                                                                                                                                                                                                                                                                                                                                                                   |
| `/muse-code/channels/muse-stable`                                                                                                                      | Release channel (version + manifest). Not in the binary; used by packagers and AH's version window [verified by fetch].                                                                                                                                                                                                                                                                                                                     |
| `https://auth.meta.com`                                                                                                                                | Account login (must be forwarded untouched by MITM).                                                                                                                                                                                                                                                                                                                                                                                        |
| `https://accountscenter.meta.com/muse_code/`, `https://dev.meta.ai`                                                                                    | Plan/billing links and terms (UI links).                                                                                                                                                                                                                                                                                                                                                                                                    |

Request headers seen on the catalog request [verified]: `authorization:
Bearer …`, `x-client-id: tbh:exec`, `user-agent: muse-build/1.4.8
(non-interactive; macos-aarch64; build <sha>)`; under `serve` they are
`x-client-id: tbh:serve` and `user-agent: muse-build/1.4.8 (serve; …)`.
Other header names in the binary: `x-tbh-invocation-kind` [inferred]; the
inference request headers are [verified] in
[§Provider wire shape](#provider-wire-shape-offline-capture-m1).

### Provider wire shape (offline capture, M1)

Everything in this section was [verified offline, M1] by pointing the real
1.4.8 binary at the capture harness `scripts/muse_capture_server.py` with an
invented `META_API_KEY` in a synthetic HOME. The catalog and response formats
are what **the binary accepts**, derived from its parse errors, its catalog
cache and its strings — not recordings of Meta's real responses (that is Q1b,
M9). Fixtures: `agent-requests/muse/1.4.8/{models.json,request.json,tools.json}`.

**Catalog (`GET /muse-code/models`).** An OpenAI-style model list whose rows
carry Muse's own metadata under `metadata["muse-code"]`. Minimal accepted
catalog (`models.json`):

```json
{
  "object": "list",
  "data": [
    {
      "id": "muse-test",
      "object": "model",
      "created": 0,
      "owned_by": "meta",
      "metadata": { "muse-code": { "name": "Muse Test", "release_date": "2026-01-01" } }
    }
  ]
}
```

- `data[]` is required; each row needs a string `id`. `object`, `created`,
  `owned_by` and `metadata` are optional but type-checked (a wrong type makes
  the whole catalog "malformed response data"). Other top-level and row keys
  are ignored.
- A row is **visible** only if `metadata["muse-code"]` is present (an object);
  without it every row is hidden and `exec` fails with `model catalog has no
visible models`. `metadata` itself is a free-form map.
- `metadata["muse-code"]` fields (from the binary's `TbhMetadata`): `name`
  (display label), `family`, `release_date`, `is_hidden`, `attachment`,
  `reasoning`, `tool_call`, `modalities {input[], output[]}`,
  `limit {context, output}`, `options {reasoningEffort, forceReasoning,
include, temperature, top_p}`, `roles` (array of strings), `cost {input,
output, cached, …}`, `variants`, `background_agent_model`. `name`,
  `is_hidden`, `roles` and `options` are type-checked (a wrong type hides the
  row); `release_date` is what makes a row eligible as the **default model**:
  without it and without `--model`/`MUSE_MODEL`, `exec` fails with `no default
model available`. `roles: ["default"]` alone does not make a row the default.
- The binary normalizes the catalog into a cache at
  `$XDG_DATA_HOME/muse/model-catalog/<hex(provider)>__p<hex(profile)>.json`
  (`schema_version: 2`, `provider_id: "meta"`, `profile_id: "tbh"`,
  `source: "provider_catalog"`, `rows[]` with `model_id`, `display_label`,
  `visibility`, `is_default`, `context_limit`, …). Reading that file after a
  run is how the field mapping above was established; a mock author can use it
  the same way.

**Inference request.** `POST /v1/responses` (relative to the base URL's
origin plus `/v1`), `accept: text/event-stream`, `content-type:
application/json`. Headers: `authorization: Bearer <key>`, `x-client-id:
tbh:exec|tbh:serve`, `x-tbh-session-id` and `x-meta-ai-gateway-session-id`
(both the Muse session id), `x-tbh-agent-role` (`main`, or
`reminder:<name>` for reminder children such as `reminder:skill-reminder`),
`traceparent`, and the `user-agent` above (under `serve` the MSP
`clientInfo` is appended, e.g. `… ah_probe/0.0.1`). Body keys: `model`
(catalog id), `instructions` (the ~46 KB system prompt), `input` (a
`developer` message with workspace identity, permission mode, workflow and
skill catalogs, then the `user` message), `tools`, `max_output_tokens`
(128000 for a catalog row without `limit`), `store: false`, `reasoning
{effort, summary: "auto"}` (`exec`; absent from the `serve` main request),
`include: ["reasoning.encrypted_content"]`, `prompt_cache_key
"tbh:main:<session-id>"`, `stream: true`. The developer message embeds the
workspace root, the session log path and the shell-sandbox temp root
(`$TMPDIR`), so a capture must run in a synthetic HOME with `TMPDIR` inside it.

**Tools.** All tools are nested in **one `namespace` tool** named `muse`
(`{"type": "namespace", "name": "muse", "description": "Muse Code tool set.",
"tools": [...]}`), each child a `function` tool with `parameters` and
usually `strict`. Under `exec --user-input-auto-resolve` (the committed
`tools.json`) the 27 children are: `workflow`, `read_file`, `search`,
`write_file`, `edit_file`, `read_memory`, `add_memory`, `edit_memory`,
`work_stop`, `work_list`, `web_fetch`, `web_search`, `bash`, `bash_input`,
`monitor`, `cron_create`, `cron_delete`, `cron_list`, `get_goal`,
`create_goal`, `update_goal`, `report_progress`, `request_user_input`,
`read_skill`, `work_status`, `snooze_reminder`, `write_todos`. Differences by
mode:

| Launch                                                    | `request_user_input` | `work_status` |
| --------------------------------------------------------- | -------------------- | ------------- |
| `exec` (no `--user-input-auto-resolve`)                   | absent               | present       |
| `exec --user-input-auto-resolve`                          | present              | present       |
| `serve`, `initialize.capabilities.userInputDialogs: true` | present              | absent        |
| `serve`, `userInputDialogs: false`                        | absent               | absent        |

`request_user_input_async` was **not declared in any of these launches**
(main agent, untrusted workspace, no plugins); it exists only as a binary
string.

**`request_user_input` declaration** (verbatim in `tools.json`): `questions`
array of 1–3 items, each `{id (≤64), header (≤12 chars, "10 or fewer ASCII"
recommended), question (≤500), options (2–3 items of {label (≤80),
description? (≤240), preview? {format: markdown|html, content (≤2000)} —
single-select only}), selection? ({mode: "single"} | {mode: "multiple",
min_selections, max_selections}, bounds 1–3)}`, plus optional
`auto_resolution_ms` (60000–240000, per question). The description tells the
model not to offer an "Other" option (clients add the escape answer) and to
suffix the recommended option with "(Recommended)".

**Response dialect accepted by the binary.** A standard OpenAI Responses
stream (`text/event-stream`, `event:` + `data:` lines): `response.created`,
`response.in_progress`, `response.output_item.added` (a `message` item),
`response.content_part.added`, `response.output_text.delta`,
`response.output_text.done`, `response.content_part.done`,
`response.output_item.done`, `response.completed` (with `usage`
`input_tokens`/`output_tokens`/`total_tokens` and the `*_details` objects).
`muse exec --json` then ends with `run.terminal.completed` carrying the
streamed text, and `serve` emits `turn/completed` with `terminal:
"completed"`. The harness's `responses_sse` is the reference stream.
Function-call items (`response.function_call_arguments.*`, binary structs
`FunctionCallArgumentsDelta/Done`) dispatch when the call names the child tool
**bare** (`bash`), bare with `namespace: "muse"` (what the existing Responses
converter adds from the declaration), or dotted (`muse.bash`); `muse__bash`
is an unknown tool. Muse replays earlier calls in history as `muse.<name>`
[verified offline against 1.4.8 with a scratch harness, M2 probe]. A 400 with an OpenAI-style
`{"error": {"message", "type"}}` body fails the run with `API error 400:
<message> (<type>)`.

**Extra model calls under `serve`.** `serve` has no `--disable-reminders`:
one user turn produced the main request plus reminder-child requests
(`x-tbh-agent-role: reminder:skill-reminder`, `reminder:goal-reminder`,
`reminder:verify-reminder`), each retried while the mock's reply was not a
valid reminder decision. The scenario mock answers them itself, without
consuming a scripted step, so `serve` scenarios stay deterministic (M2,
`muse_reminder_decision_args` in `crates/llm-api-proxy/src/scenario/mod.rs`).
Each
reminder child's request declares exactly one tool,
`submit_reminder_decision`; the child settles after one call of it with
`{"decision": "none"}`, and any other reply is retried [verified offline, M2
probe].

**No other traffic.** Neither `exec` nor `serve` requested `/muse-code/config`,
`/muse-code/telemetry/*` or anything besides the catalog and `/v1/responses`,
with or without `TBH_DISABLE_TELEMETRY=1`, and nothing reached a tripwire
proxy set in `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` — which Muse does honour
for its provider traffic [verified offline, M2 probe]. Muse **refuses to send
its key to a non-loopback `--base-url`** over plain HTTP, so the scenario mock
and the capture harness must listen on `127.0.0.1` [verified offline, M2
probe].

**Re-capturing.** `python3 scripts/muse_capture_server.py capture --catalog
agent-requests/muse/<v>/models.json --out agent-requests/muse/<v>` runs one
isolated `muse exec` (synthetic HOME/XDG/TMPDIR, invented `META_API_KEY`,
`TBH_CREDENTIAL_BACKEND=file`, `TBH_DISABLE_TELEMETRY=1`, base URL on the
harness) and rewrites `request.json`/`tools.json`; only the synthetic-HOME
path, UUIDs and the session-log date are normalized. Two consecutive captures
of 1.4.8 were byte-identical.

Environment variables found in the binary [inferred unless noted]:

| Variable                                                                                                                                                                                                                                                                                                                  | Meaning                                                                                                                                                                                                                                                                                                                            |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`                                                                                                                                                                                                                                                              | **[verified]** config/data roots.                                                                                                                                                                                                                                                                                                  |
| `META_API_KEY`                                                                                                                                                                                                                                                                                                            | **[verified help]** API key; beats the stored login.                                                                                                                                                                                                                                                                               |
| `TBH_CREDENTIAL_BACKEND`                                                                                                                                                                                                                                                                                                  | `file` / `keychain` (see Credentials).                                                                                                                                                                                                                                                                                             |
| `TBH_CA_CERTIFICATE`, `SSL_CERT_FILE`, `SSL_CERT_DIR`                                                                                                                                                                                                                                                                     | Extra trust anchors; the TLS error text says "check TBH_CA_CERTIFICATE, SSL_CERT_FILE, SSL_CERT_DIR, ca_bundle, and the OS trust store".                                                                                                                                                                                           |
| `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` (and lower-case), `NO_PROXY`                                                                                                                                                                                                                                                       | Outbound proxy; "a proxy and an mTLS identity are mutually exclusive". Endpoint transport settings also have `proxy`, `client_cert`, `client_key`, `ca_bundle`, `http_headers`.                                                                                                                                                    |
| `TBH_AUTH_BASE_URL`, `TBH_MINT_BASE_URL`                                                                                                                                                                                                                                                                                  | Auth / token-mint base URLs (testing hooks for the login flow).                                                                                                                                                                                                                                                                    |
| `TBH_DISABLE_TELEMETRY`, `OTEL_EXPORTER_OTLP_ENDPOINT`                                                                                                                                                                                                                                                                    | Telemetry opt-out / OTLP export.                                                                                                                                                                                                                                                                                                   |
| `CODEX_HOME`, `CLAUDE_CONFIG_DIR`                                                                                                                                                                                                                                                                                         | Where foreign personal context is imported from (`~/.claude/CLAUDE.md`, `$CODEX_HOME/AGENTS.md`, `~/.claude/skills`, `~/.codex/skills`) [verified strings].                                                                                                                                                                        |
| `MUSE_MODEL`, `MUSE_PROJECTS_HOME`, `MUSE_SESSIONS`, `MUSE_CUSTOM_HEADERS`, `MUSE_ENABLE_SESSION_MCP`, `MUSE_ENABLE_WEB_TOOLS`, `MUSE_WEB_SEARCH_MODE`, `MUSE_DISABLE_APPROVAL_JUDGE`, `MUSE_SKIP_PROMPT_HISTORY`, `MUSE_PERMISSION_PROFILE_FAIL_OPEN`, `MUSE_TRANSPORT_TRACE`, `MUSE_DAEMON_TMUX`, `MUSE_EXPERIMENTAL_*` | Behaviour switches (semantics unverified).                                                                                                                                                                                                                                                                                         |
| `MUSE_SESSION_ID`, `MUSE_THREAD_ID`, `MUSE_TOOL_USE_ID`, `MUSE_CURRENT_SESSION_LOG`, `MUSE_BIN`                                                                                                                                                                                                                           | Exported **to** child processes/hooks (useful for AH's command-trace correlation).                                                                                                                                                                                                                                                 |
| `ANTHROPIC_API_KEY`/`_BASE_URL`, `OPENAI_API_KEY`/`_BASE_URL`, `OPENROUTER_API_KEY`/`_BASE_URL`                                                                                                                                                                                                                           | Present next to the provider settings; **no effect in 1.4.8** (Q11: set to unreachable URLs and invented keys, neither `--provider echo` nor `meta` contacted or used them) [verified offline, M3]. AH strips them anyway (prefixes `ANTHROPIC_`, `OPENAI_`, `OPENROUTER_`), because tool subprocesses inherit Muse's environment. |

### Monitoring transport policy (MITM)

- Native Rust binary (rustls-style trust with OS store fallback [inferred]): use
  the **native connect-redirection** path with CA injection through
  `SSL_CERT_FILE` **and** `TBH_CA_CERTIFICATE`, not the Node shim.
- Capture routes: `api.meta.ai` (`/v1/*` inference and `/muse-code/models`).
  Forward-only: `auth.meta.com`, and `api.meta.ai/muse-code/telemetry/*`
  (or block telemetry with `TBH_DISABLE_TELEMETRY=1`; `exec` and `serve` sent
  no telemetry with or without it in the M2 probe, so whether the variable
  matters — e.g. for the TUI — is settled against the capture server in M9).
- Explicit base-URL mode for the scenario mock: `--base-url http://127.0.0.1:<port>/v1`
  for the TUI and `exec`, `-c 'endpoint_transport.base_url="http://127.0.0.1:<port>/v1"'`
  for `serve` (and any mode) [verified offline]. No environment variable for
  the inference base URL was found. The endpoint-transport settings also have
  `proxy`, `ca_bundle` and `http_headers` keys [inferred from strings].
- Muse's own shell sandbox defaults to `--sandbox-network proxy-only` (its own
  egress proxy for tool commands). Under AH's sandbox, launch with
  `--disable-sandbox` so the outer AH sandbox and MITM own the network.
- Token usage: MSP `session/tokenUsage` and `turn/completed.usage` carry
  provider counters, cache read/write splits and an optional server-computed
  `cost` [verified schema]; the MITM parser should still extract usage from
  the wire (M9).

### Testing strategy

- **Fixtures are invented**: prompts, file contents and answers in checked-in
  fixtures are synthetic; real captures are reduced to their structure and
  tagged with version + schema fingerprint. No operator transcript content is
  ever committed.
- **No mock for lifecycle tests**: the real binary with `--provider echo`
  exercises launch, synthetic HOME isolation, session files, `exec --json`,
  `export`, `trace inspect`, `resume`, and the MSP handshake, session
  start/resume/fork/list, turn lifecycle, view replay and schema fingerprint —
  offline and deterministic.
- **Justified mock: the LLM only.** Tool calls, approvals, questions,
  compaction and token usage need model output, so the scenario LLM mock
  serves Muse through `--base-url` (TUI, `exec`) or
  `-c endpoint_transport.base_url=…` (`serve`). It must implement
  `GET /muse-code/models` and `POST /v1/responses` with the Responses stream
  the binary accepts, both captured offline in M1
  ([§Provider wire shape](#provider-wire-shape-offline-capture-m1));
  `scripts/muse_capture_server.py` is the reference implementation of both. The Muse binary itself is never
  mocked. Byte-for-byte fidelity of the mock to Meta's real stream is not
  required for these tests; the MITM parser (M9) is tested against the live
  capture instead.
- **Scenario mock for Muse (M2).** The test server
  (`llm-api-proxy test-server --agent-type muse`) serves
  `GET /muse-code/models` from the scenario's `acp.models` (the first entry
  is the default; none declared serves `muse-test`), answers inference on the
  shared `/v1/responses` route with the standard Responses converter, and
  stubs `GET /muse-code/config` and
  `POST /muse-code/telemetry/{traces,logs}` (never requested by 1.4.8 `exec`
  or `serve`, so those stubs are unverified against the binary). Scenario
  tool events map onto the `muse` namespace children (`map_muse_tool_call`):
  `readFile` to `read_file`, `writeFile` to `write_file`, `editFile` to
  `edit_file` (`find`, `replace`), `runCmd` to `bash` (`command`,
  `description`), `grep` to `search` (`pattern`, `paths[]`, `glob[]`); Muse
  has no directory-listing tool. Reminder children are answered with
  `decision: "none"`. Tests: `test_muse_*` in
  `crates/llm-api-proxy/tests/scenario_tests.rs`, scenario
  `tests/scenarios/e2e/muse-simple-message.yaml`.
- **Schema drift guard**: a test regenerates `muse schema generate-json-schema`
  for each installed version and compares the fingerprint and the method set
  that AH's MSP client uses against a vendored copy.
- **Live tests** (`#[ignore]`, operator-run): one `live_muse.rs` smoke with a
  real account, never in CI.

### Version detection

- `muse --version` / `-V` → `Muse Code 1.4.8 (1.4.8-R6256.1)` [verified].
  Parse with `^Muse Code (\d+\.\d+\.\d+)(?: \(([^)]+)\))?`; the parenthesised
  build id (`<semver>-R<build>.<n>`) is kept as the full build label.
- MSP `initialize` → `serverInfo.version` (`1.4.8`), `userAgent` (build sha)
  and `schema.fingerprint` [verified]; the fingerprint is the capability-model
  upkeep signal for protocol drift.
- The release manifest carries `msp_schema_fingerprint` per version
  [verified], so the version window can flag a protocol change before the new
  build is installed.
- Rolling window: the release channel has no history API (only the current
  `muse-stable` manifest), so Muse follows the Cursor/Grok "latest-build
  forward capture" pattern in `scripts/agent_versions_common.py` (M12).

### Catalog surfaces

`AgentSoftware::Muse` (`cli_arg` `muse`, display name "Muse Code",
`from_str_flexible` aliases `muse`, `muse-code`), `has_direct_launcher` true
since `ah muse` exists (M4), `supports_acp` false, `supports_resume` true,
`proxy_agent_type` `muse`, `supports_credentials` true once M10 lands.

**Deviation (M3) — resolved by M4.** M3 kept `has_direct_launcher()` `false`
for Muse until the `ah muse` subcommand existed, because the task executor
and the REST server launch a direct-launcher agent as `ah <cli_arg>` and
listing it earlier would have turned every Muse task into an
unknown-command failure; `ah review --agent muse` was refused for the same
reason, and REST launches kept the compatibility (argv) credential handoff.
M4 shipped `ah muse`, so `has_direct_launcher()` is now `true`, `ah review
--agent muse` launches reviewers through `ah muse`, and REST launches use
the environment credential contract: the REST task executor releases the
key as `META_API_KEY` (`llm_credentials::META_API_KEY_ROLE`, the same
precedence `ah muse` applies: a configured key wins, a placeholder defers to
the operator's exported key) and passes only the endpoint (`--llm-api`, which
the launcher hands Muse as `--base-url`) in argv. A test asserts that every
`has_direct_launcher()` agent is an `ah` subcommand. Launch paths still
unsupported are refused with a clear error rather than reaching a half-wired
adapter: `ah muse --acp` (no ACP endpoint; M13), `--cloud`, a seeded fork
(`--resume-session-file`, M7) and a REST resume of a Muse session (no session
writer until M5/M7). Still at the M3 stage:
the upstream provider id
(`AgentSoftware::upstream_provider_id`) is `None` (Meta is not modelled as a
provider until M10, so a Muse account satisfies no provider restriction), the
account-limit provider is `Unknown`, `api.meta.ai` / `auth.meta.com`
(forward-only) are `HermeticTestOnly` connect-redirect hosts, the session
forker treats Muse as stateless (no session writer until M5/M7), and
`ah session feature` has no Muse question axis (M8). Health probe = `muse --version`
plus a credential-presence check that never prints secrets (`META_API_KEY`
set, or projected `auth.json` present). `ah agent models --agent muse` = MSP
`model/list` (or the `/muse-code/models` catalog) — needs credentials, so the
offline answer is "unavailable without credentials".

## Open questions and NEEDS-LIVE items

Items marked NEEDS-LIVE need the operator's account or presence; the others
can be settled by an implementing agent offline or with the LLM mock.

| #   | Question                                                                                                                                                                                                                                                                                       | Kind                      | Milestone                                               | Exact commands                                                                                                                                                                                                                                                                                                             | Success criteria                                                                                                                                                                                                                      |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------- | ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Q1a | `/muse-code/models` catalog schema; inference path and request body of the `meta` provider                                                                                                                                                                                                     | **closed (M1, offline)**  | M1                                                      | `python3 scripts/muse_capture_server.py capture --catalog agent-requests/muse/1.4.8/models.json --out <dir>` (real `muse exec --base-url …/v1 --user-input-auto-resolve` with an invented `META_API_KEY` in a synthetic HOME)                                                                                              | Met: the minimal catalog is accepted, one `POST /v1/responses` is sent and the canned Responses stream completes the run; see [§Provider wire shape](#provider-wire-shape-offline-capture-m1)                                         |
| Q1b | Real response stream (SSE event names, usage fields) and the real catalog body, for the MITM parser                                                                                                                                                                                            | NEEDS-LIVE                | M9 (the M1 fallback was not needed: Q1a closed offline) | See the M9 NEEDS-LIVE block in the milestones file (operator, logged in, `mitmdump` + `HTTPS_PROXY`, `--no-foreign-personal-context`)                                                                                                                                                                                      | Flow has the catalog response and one complete streamed inference response with usage; redacted fixtures committed                                                                                                                    |
| Q2  | Declarations of `request_user_input[_async]` and the full tool list                                                                                                                                                                                                                            | **closed (M1, offline)**  | M1                                                      | Request bodies from Q1a, under `exec --user-input-auto-resolve` and under `serve` with `userInputDialogs: true` (and both without)                                                                                                                                                                                         | Met: `tools.json` lists all 27 tools (one `muse` namespace) with `request_user_input` and its schema; `request_user_input_async` is not declared in 1.4.8 main-agent launches; the M8 registry entry claims `request_user_input` only |
| Q3  | Does `TBH_CREDENTIAL_BACKEND=file` on macOS avoid the Keychain entirely (no read, no prompt)?                                                                                                                                                                                                  | NEEDS-LIVE                | M10                                                     | Operator: `HOME=$(mktemp -d) TBH_CREDENTIAL_BACKEND=file muse exec --provider echo x` with Keychain Access open, then inspect `session.opened.observed.credential_backend`                                                                                                                                                 | Record says `file`; no Keychain prompt; `security find-generic-password` shows no new access                                                                                                                                          |
| Q4  | Device-login flow inside a managed home, token lifetime, refresh rotation. **Partly closed (SAC-M15, offline):** Muse 1.4.15 never presents the refresh token and mints a key per holder (§Credentials). Open: whether a mint on one host revokes another host's minted key, and the lifetimes | NEEDS-LIVE                | M10, SAC-M15                                            | Operator: import the login on host A and start `ah muse` there; sign in on host B (`XDG_CONFIG_HOME=<tmp>/config TBH_CREDENTIAL_BACKEND=file muse login`); then `muse usage --json` in A's launch home ([Credential-Automation.md § Muse Code](../Credential-Automation.md#muse-code-an-api-key-and-a-meta-account-login)) | A still logged in: the login becomes reusable (CRED-REQ14); A logged out: it keeps one holder                                                                                                                                         |
| Q5  | Keychain item service name (for optional import)                                                                                                                                                                                                                                               | NEEDS-LIVE                | M10                                                     | Operator: `security dump-keychain 2>/dev/null \| grep '"svce"' \| grep -i -E 'muse\|tbh\|meta'` (service attribute only; never `-d`, never the `acct` attribute)                                                                                                                                                           | Service name recorded; no secret or account name printed                                                                                                                                                                              |
| Q6  | Does `TBH_DISABLE_TELEMETRY=1` stop `/muse-code/telemetry/*` traffic?                                                                                                                                                                                                                          | mock                      | M9                                                      | Run against the capture server with the variable set/unset                                                                                                                                                                                                                                                                 | No telemetry requests when set (M2 probe: no telemetry request from `exec` or `serve` either way; the TUI is still unchecked)                                                                                                         |
| Q7  | TUI first-launch screens and the question dialog layout                                                                                                                                                                                                                                        | offline (mock LLM)        | M3, M8                                                  | `ah muse` in a PTY against the scenario mock                                                                                                                                                                                                                                                                               | Golden screens captured; no blocking screen with the recipe above                                                                                                                                                                     |
| Q8  | `/rewind` restores files or only conversation? Is a hand-trimmed `session.jsonl` accepted?                                                                                                                                                                                                     | mock                      | M7                                                      | Scenario with a file edit, then `/rewind`; separately truncate a copy of the log and `muse resume` it                                                                                                                                                                                                                      | Behaviour documented; fork strategy confirmed                                                                                                                                                                                         |
| Q9  | MCP via `-c` (`mcpServers.<name>`, verified M0; `transport` M3); hooks in `settings.json`: **closed (M5)**: Claude-style `hooks` in `settings.json` and `-c 'hooks.<Event>=…'` both run ([§Hooks](#support-for-custom-hooks))                                                                  | **closed (M3, M5)**       | M3, M5                                                  | `muse exec … -c 'hooks.PostToolUse=[{"matcher":".*","hooks":[{"type":"command","command":"…"}]}]'` against the mock; `muse plugins validate <invented bundle>`                                                                                                                                                             | Accepted shapes documented                                                                                                                                                                                                            |
| Q10 | Windows paths and credential backend                                                                                                                                                                                                                                                           | NEEDS-LIVE (Windows host) | M14                                                     | `muse.exe exec --provider echo x` in a synthetic `%USERPROFILE%`                                                                                                                                                                                                                                                           | Paths recorded                                                                                                                                                                                                                        |
| Q11 | Role of `ANTHROPIC_*`/`OPENAI_*`/`OPENROUTER_*` variables                                                                                                                                                                                                                                      | **closed (M3, offline)**  | M3                                                      | Set each to an unreachable URL with `--provider echo`/`meta` against the mock                                                                                                                                                                                                                                              | Met: no effect in 1.4.8 (see the environment table); AH strips them                                                                                                                                                                   |
| Q12 | Does Muse pass `META_API_KEY` (or a projected credential) through to the environment of its shell tools and hooks?                                                                                                                                                                             | mock                      | M10                                                     | Scripted scenario whose tool call runs `env` under `muse exec` with an invented `META_API_KEY`, once with the variable and once with `--api-key-stdin`                                                                                                                                                                     | Documented for the TUI and `serve`, the modes that take the key from the environment (`exec` takes it on stdin, §Credentials)                                                                                                         |

## Local run instructions

```bash
# Version
muse --version            # Muse Code 1.4.8 (1.4.8-R6256.1)

# Offline smoke in a synthetic HOME (no account, no network). On macOS a
# synthetic HOME does not hide the account's Library/Application Support/Muse
# (see "Where are chat sessions stored?"), so the smoke runs under the same
# Seatbelt denial as the real-binary tests; elsewhere MUSE_CONFINE is empty.
H=$(mktemp -d); mkdir -p "$H/ws" && cd "$H/ws" && git init -q
MUSE_CONFINE=()
[ "$(uname)" = Darwin ] && MUSE_CONFINE=(/usr/bin/sandbox-exec -p \
  "(version 1)(allow default)(deny file-read* file-write* (subpath \"$(cd ~ && pwd -P)/Library/Application Support/Muse\"))")
env -i PATH=/usr/bin:/bin HOME="$H" TBH_CREDENTIAL_BACKEND=file TBH_DISABLE_TELEMETRY=1 \
  "${MUSE_CONFINE[@]}" muse exec --provider echo --json --approval-mode never "say hello"

# Offline MSP handshake
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"ah_probe","version":"0"}}}' \
  | env -i PATH=/usr/bin:/bin HOME="$H" muse serve --provider echo --no-session-log

# Schema export
muse schema generate-json-schema --out /tmp/msp && muse schema generate-ts --out /tmp/msp-ts
```

## References

- [How to Add Support for New Agents](../../docs/contributors/how-to-add-support-for-new-agents.md)
- [Grok-Build.md](Grok-Build.md) and [Codex.md](Codex.md) (closest protocol analogue: Codex app-server)
- `crates/ah-agents/src/agent_fork/codex_app_server.rs`, `crates/ah-agents/src/agent_compaction/`
- [Agent-Question-Automation.md](../Agent-Question-Automation.md), [Agent-Capability-Model.md](../Agent-Capability-Model.md)
- [LLM-Request-Capture.md](../LLM-Request-Capture.md), [Monitoring-Transport-Trust-and-Proxy-Research.md](Monitoring-Transport-Trust-and-Proxy-Research.md), [AHR-Event-Fusion.md](../AHR-Event-Fusion.md)
- [Credentials-Management.md](../Credentials-Management.md), [Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md), `issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org`
