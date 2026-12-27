# Antigravity (GUI) — Integration Notes

## Overview

- Website: <https://antigravity.google.com>
- Version tested: 2.2.1
- Short description: Antigravity is an agentic GUI manager and desktop application powered by Gemini 3. It runs an Electron-based frontend shell and launches a local programmatic `language_server` backend that exposes a conversation-driver API.

### Task start-up commands

Canonical invocations for starting tasks with the Antigravity GUI launcher:

- Direct prompt:
  ```bash
  ah antigravity "Implement new auth module"
  ```
- Specifying a model: `agy` takes a display name with an effort level, as
  `agy models` lists it (1.3.5: "Gemini 4 Argon (Medium)", "Claude Opus 5.5
  (Medium)", …). The names are version-specific; `pro`, `flash` and
  `flash_lite` are not accepted.
  ```bash
  ah antigravity --model "Gemini 4 Argon (High)" "Refactor core loop"
  ```

Without `--model`, Agent Harbor passes no model
([Model-Selection.md](../Model-Selection.md)): `agy` uses its own choice,
`AGY_MODEL` or the `model` in the `settings.json` of the app data directory the
launch's last `--app_data_dir` selects (`.gemini/antigravity-cli` without one).

For a managed task, Agent Harbor launches `agy` with `--new-project` and
`--add-dir <workspace>`. AntiGravity does not infer an active workspace from
the process working directory; omitting either flag leaves headless tools
unable to address task files. The task-scoped Gemini settings also set
`toolPermission` to `always-proceed`, because `agy --print` has no interactive
reader for an approval prompt.

These seed files (`.gemini/antigravity-cli/settings.json` and
`cache/onboarding.json`) are written only into a home Agent Harbor owns. A
held login's session-scoped home seeds its own state file
(`jetski_state.pbtxt`, every onboarding step finished), settings
(`enableTelemetry` off) and onboarding cache in each app data directory
instead of linking them
([Remote-LLM-Proxy-Google-Logins.md](../Remote-LLM-Proxy-Google-Logins.md)),
so agy never opens its first-run dialog there, whose data-sharing consent is
pre-ticked yes. Nothing in Agent Harbor confirms the onboarding or
data-sharing dialog automatically. A
`--home-isolation host` launch runs `agy` in the caller's own home, or with
`--account` in a projection home whose entries are links into it, so the
files there are the caller's own agy settings: the launch leaves them
unchanged, and the command line alone carries its permission posture
(`--dangerously-skip-permissions`, `--sandbox=false`, `--add-dir`). In an
owned home each file is replaced atomically, never written through a link,
and nothing is seeded below a directory on the way that is a link. (Earlier
releases replaced the caller's `~/.gemini/antigravity-cli/settings.json` on
every host-home launch.)

AntiGravity rejects active workspace paths containing dot-prefixed components.
REST-provisioned worktrees therefore use the visible
`~/AgentHarborWorkspaces` cache by default. Deployments can override this with
the absolute, non-hidden `AH_ANTIGRAVITY_WORKSPACE_CACHE_HOME` path. This
override applies only to AntiGravity workspace provisioning and cleanup; other
agents retain the configured workspace provider cache. Explicit overrides must
have no dot-prefixed component anywhere. For the default cache, the resolved
home is the Agent Harbor isolation boundary, so the visibility check applies to
the application-owned `AgentHarborWorkspaces` suffix; hidden components in the
trusted home prefix do not make the workspace path invalid.

Scenario-driven file edits use AntiGravity's native `write_to_file` tool. The
proxy derives and confines the target to the absolute active workspace declared
by the live request, rather than trusting the source workspace that existed
before REST provisioning. A missing or invalid live workspace fails the edit
instead of falling back to a host command.

### Window Isolation and Project Routing

Antigravity operates as a single-instance Electron application. Multiple workspaces/branches cannot run as separate GUI instances due to Electron's singleton locks. Instead, Agent Harbor achieves isolation by scoping conversations to the application's project for exactly the branch workspace:

- The Antigravity GUI launcher writes nothing in the user's own `~/.gemini`. It reads the application's project registry (`~/.gemini/config/projects/<project-uuid>.json`) for the one project whose only folder is the workspace itself (decoded `folderUri`, compared exactly), and never registers one there or in `~/.gemini/projects.json`. A folder without such a project is refused, naming the remedy ([Antigravity-Launcher.md](../Antigravity-Launcher.md), open question 12).
- A project of a parent directory is never used.
- Prompt delivery is routed specifically to that project ID.

In remote LLM proxy mode an `antigravity` launch is refused (decision Q56,
[Remote-LLM-Proxy-Goose-Qwen-Copilot.md § The Antigravity GUI](../Remote-LLM-Proxy-Goose-Qwen-Copilot.md#the-antigravity-gui-decision-q56)):
the launch attaches to the running application, whose language server holds the
login and makes the model calls outside the relay; `agy` is served instead.

### Session continuation (conversation resume)

Surfaced conversations list historical turns in the side panel of the GUI. Standard TUI/CLI resume commands (`ah session prompt`) target the specific conversation UUID dynamically via the local HTTP `/_agentapi/` service.

The `agy` CLI resumes a conversation only by ID (`--conversation=<id>`), from its `conversations/<id>.db` store. Agent Harbor does not write that store, so a time-travel restore or a resumed dormant session cannot resume `agy`: the forker declares AntiGravity `stateless` and restores it by prompt replay, with a warning (see [Agent-Time-Travel.md](../Agent-Time-Travel.md), "Restarting the agent from a SessionMoment", and [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md), "Forks").

Measured on agy 1.2.3 (2026-11-15, the dev shell's binary): `agy -p <prompt>` creates
`~/.gemini/antigravity-cli/conversations/<uuid>.db`, and `agy --dangerously-skip-permissions
--conversation=<uuid> -p <prompt>` resumes it: its first model request carries the conversation's
earlier turn before the new one. The run reached the scripted mock LLM through
`llm-api-proxy raw-tls-mitm` as agy's `HTTPS_PROXY`, trusted through `SSL_CERT_FILE` (agy is a Go
binary and honours both), which terminates TLS for the provider hosts of
`AgentSoftware::provider_model` and `play.googleapis.com` and hands their requests to
`llm-api-proxy test-server --agent-type agy`. Against the scripted mock the resumed run keeps
requesting after its turn, so a test stops it once the first resumed request is logged. This is the
native-id cell of `test_session_supervision_native_resume_history_matrix`, which proves the
registry entry `agy/native_cli@1.2.3`.

### Where are chat sessions stored?

Antigravity stores nothing under `~/.antigravity`. Both the GUI and the `agy`
CLI share the Gemini home:

- `~/.gemini/antigravity-cli/conversations/<id>.db` — SQLite trajectory store
  (authoritative; opaque protobuf payloads)
- `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`
  — plain-text transcript mirror, which is what Agent Harbor parses

See [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md)
for the full derivation.

### How to run the agent with a set of MCP servers?

The application's language server reads the user's `~/.gemini/config/mcp_config.json` when it starts.

For the Antigravity GUI (`ah antigravity`): the launcher writes nothing in the user's own `~/.gemini`, and `~/.gemini/config/mcp_config.json` is the only MCP location the application is known to read for a session (its bundled documentation names it and a plugin's `mcp_config.json`). Its MCP servers are therefore not delivered: each is reported `unsupported` with `no-session-private-location`, a `required` one fails the launch, and MCP servers given to the launch itself refuse it.

Antigravity also reads a workspace `.agents/mcp_config.json` (documented for
the CLI; not measured in the GUI, so the GUI launcher does not deliver there),
and `agy mcp add` edits the user file; a custom agent may carry its own `mcpServers`
(<https://antigravity.google/docs/customization-discovery?tab=cli>, checked
2026-12-04).

### Customization: rules, skills, subagents, hooks and permissions

Antigravity (the `agy` CLI and the App/IDE) keeps user customization in
`~/.gemini/config/` and workspace customization in `.agents/` (it also
accepts `.agent/`, `_agents/` and `_agent/`). It is not a Gemini CLI fork; it
shares the Gemini home. Sources, all checked 2026-12-04:
<https://antigravity.google/docs/customization-discovery?tab=cli>,
<https://antigravity.google/docs/rules.md>,
<https://antigravity.google/docs/skills>,
<https://antigravity.google/docs/subagents/>,
<https://antigravity.google/docs/hooks?tab=cli>,
<https://antigravity.google/docs/permissions?tab=cli>,
<https://antigravity.google/docs/migration/claude-code/>.

- **Instruction files:** `AGENTS.md` and `GEMINI.md` in the workspace and
  each parent up to the repository root; `~/.gemini/AGENTS.md`,
  `~/.gemini/GEMINI.md`. agy reads none of them, nor its rules, unless its
  `listExperiments` answer turns on the experiment flag that gates rule
  loading (`ANTIGRAVITY_RULE_FLAG`,
  `crates/ah-domain-types/src/agent_config_delivery.rs`; what agy then loads
  is its `instructions.agents-md` record in
  `crates/ah-scenario-format/src/agent_question/config_facet_records.rs`;
  [Scenario-Format.md § Antigravity CLI's experiment flags](../Scenario-Format.md#antigravity-clis-experiment-flags)).
- **Rules:** `.agents/rules/*.md` and `~/.gemini/config/rules/*.md`. A rule
  file **must** have frontmatter `trigger: always_on | model_decision | glob
| manual` (with `description` and `globs` as the trigger needs); a rule
  without `trigger:` is **silently dropped**. Limits: 24 KB per file and a
  shared budget of 20k tokens. A `rules.json` manifest (`entries`,
  `inherits`, `exclude`) can order and exclude rules.
- **Commands:** there are no separate command files. Every skill becomes
  `/<skill-name>` in the CLI; IDE "workflows" are being migrated to skills. No
  argument placeholders are documented (the Claude import rewrites
  `$ARGUMENTS` and `$1` into prose).
- **Skills:** `.agents/skills/<name>/SKILL.md` and `~/.gemini/config/skills/`;
  the CLI also reads `~/.gemini/antigravity-cli/skills/` and
  `~/.gemini/skills/`, which take the highest priority. `description` is
  required, `name` optional; directories are scanned one level deep.
- **Subagents:** `.agents/agents/<name>.md` or `<name>/agent.md`,
  `~/.gemini/config/agents/`; frontmatter `name`, `description`, `tools` (agy
  tool names such as `read_file`, `edit_file`, `run_command`), `model:
inherit|flash|pro`, `commandExecutionPolicy`, `mcpServers`, `skills`.
  `--agent` selects one; `--mode accept-edits|auto|plan`.
- **Hooks:** `.agents/hooks.json`, `~/.gemini/config/hooks.json`, plugins.
  Events `SessionStart`, `PreToolUse`, `PostToolUse`, `PreInvocation`,
  `PostInvocation`, `Stop`; type `command` only; camelCase JSON on stdin and
  stdout. `PreToolUse` decisions: `allow`, `auto_approve`, `deny`, `ask`,
  `force_ask`, `deny_unless_prior_grant`. Not Claude-compatible.
- **Permissions:** `permissions.{allow,ask,deny}` in
  `~/.gemini/antigravity-cli/settings.json`, as `action(target)` with actions
  `read_file`, `write_file`, `read_url`, `execute_url`, `download_url`,
  `command` (a prefix or `regex:`), `unsandboxed`, `mcp`; deny beats ask
  beats allow. `toolPermission`: `request-review`, `strict`,
  `always-proceed`, `proceed-in-sandbox`.
- **Ignore file:** none is documented; the customization manifests have
  `exclude`.

**Agent Harbor's Extensions facets** for the Antigravity GUI: MCP servers
**unsupported** (`no-session-private-location`: their location is
the user's own `~/.gemini/config/mcp_config.json`, which a launch never
writes); skills
**unverified** (Antigravity reads `.agents/skills`, but Agent Harbor has no
skill writer for it yet); plugins unsupported.

### Credentials

> **Status:** ✓ Import from the OS keyring and both token files | ✓ Account
> projection into both token files | ⚠ Not yet verified against a live `agy`
> 1.4.x; see [Known limitations](#known-limitations)

Authentication is Google Account OAuth, performed in the Antigravity desktop
shell or by running `agy` once and signing in. There is no API-key environment
variable: the `agy` binary exposes no `AGY_API_KEY`.

#### Where `agy` keeps its login

> **Evidence basis.** This subsection is derived from static analysis of the
> `agy` 1.3.5 binary (symbol names, string constants and their call sites),
> not from a running 1.4.x. `strings` of the 1.4.2 binary shows the same
> storage types and functions, so 1.4.x is reported to share this storage code.
> It is to be confirmed on a host running 1.4.x; until then, treat the
> details below as the best available reading rather than as observed
> behaviour.

`agy` has two credential stacks, and each keeps its own copy of the login:

- the **CLI stack** (`auth.keyringAuth`, `auth.cliFileTokenStorage`);
- the **login / language-server stack** (`codeassistclient.compositeTokenStorage`
  over `KeyringTokenStorage` and a file token storage).

Both store the login in the same places:

1. **The OS keyring** (primary), through
   [zalando/go-keyring](https://github.com/zalando/go-keyring), with service
   `gemini` and account `antigravity`:
   - Linux: a [Secret Service](https://specifications.freedesktop.org/secret-service/latest/)
     item with attributes `service=gemini` and `username=antigravity`, holding
     the raw value;
   - macOS: a login-Keychain generic password with service `gemini` and account
     `antigravity`. go-keyring stores the value as `go-keyring-base64:<base64>`,
     or `go-keyring-encoded:<hex>` in older go-keyring releases, and strips the
     prefix when reading.
2. **Token files** (fallback), written only when the keyring cannot be used:
   - CLI stack: `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
     This is also the only place older `agy` releases kept the login, so it is
     called the _legacy_ file below. `antigravity-cli` is the CLI stack's
     default data root; `--app_data_dir=<name>` moves the whole root, the
     token file included, to `<GEMINI_DIR or ~/.gemini>/<name>/` (measured on
     1.3.5: with `--app_data_dir=antigravity` and the login only in
     `antigravity-cli`, agy asks for a browser sign-in), so a projected login
     is also placed in the `antigravity` and `antigravity-ide` roots.
   - Login stack: `$HOME/.gemini/jetski-standalone-oauth-token`. This stack
     ignores `GEMINI_DIR`.

Every location holds the same `StoredToken` JSON, which wraps a Go
[`oauth2.Token`](https://pkg.go.dev/golang.org/x/oauth2#Token):

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "...",
    "token_type": "Bearer",
    "refresh_token": "...",
    "expiry": "2099-01-01T00:00:00Z"
  }
}
```

The observed `auth_method` values are `consumer` and `gcp`. The usable access
token is `token.access_token`, not a string-valued top-level `token`, and
`token.expiry` is RFC 3339.

**Read and save order.** Unless the stack runs file-only (below), it reads the
keyring first and saves a new or refreshed login to the keyring. When a keyring
operation fails, it touches its keyring-unavailable marker and uses its token
file instead.

**File-only triggers.** A stack skips the keyring entirely, for both reads and
saves, when either of these holds:

- **Its keyring-unavailable marker is fresh**: the file
  `antigravity-keyring-unavailable` has an mtime less than one hour old. Only
  the mtime matters. Each stack has its own marker:
  - CLI stack: `<GEMINI_DIR>/antigravity-cli/cache/antigravity-keyring-unavailable`;
  - login stack: `$HOME/.gemini/cache/antigravity-keyring-unavailable`.
- **An environment detector fires**: WSL, a container (`/.dockerenv`), an SSH
  session (`SSH_CONNECTION`, `SSH_CLIENT` or `SSH_TTY`), Android, or no D-Bus
  session bus (neither `DBUS_SESSION_BUS_ADDRESS` nor an existing
  `/run/user/<uid>/bus`).

`agy` has no setting or variable that disables the keyring. `GEMINI_DIR`
relocates the CLI stack's state directory; it does not relocate the login
stack's files, and the keyring is per login session, not per `HOME`.

#### Where the app data directory is

`agy` keeps its CLI-stack state — the login file `antigravity-oauth-token`,
the keyring-unavailable marker `cache/antigravity-keyring-unavailable`,
`settings.json`, conversations and logs — in one **app data directory**,
`$HOME/.gemini/<name>`. The hidden option `--app_data_dir` names it; the
default is `antigravity-cli`. ✓ Observed on 2026-10-25 with agy 1.2.3,
1.3.5, 1.4.5 and 1.4.7 (Linux; the 1.4.x musl releases), each run with a
temporary `HOME`, no network, `-p`, and its file accesses traced with
`strace`; every release behaved the same:

| Arguments / environment                                                                                                                                                        | Login file agy opened (under `$HOME`)                                                    |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- |
| none                                                                                                                                                                           | `.gemini/antigravity-cli/antigravity-oauth-token`                                        |
| `--app_data_dir=foo`, `--app_data_dir foo`, `-app_data_dir=foo`, `-app_data_dir foo`, before or after `-p`                                                                     | `.gemini/foo/antigravity-oauth-token`                                                    |
| `--app_data_dir=first --app_data_dir second`                                                                                                                                   | `.gemini/second/…` (the last occurrence wins)                                            |
| `--app_data_dir=sub/dir`, `=foo/`, `=./rel`, `=a/../b`                                                                                                                         | `.gemini/sub/dir/…`, `.gemini/foo/…`, `.gemini/rel/…`, `.gemini/b/…` (cleaned lexically) |
| `--app_data_dir=../up`, `=..`, `=.`                                                                                                                                            | `up/…`, `$HOME` itself, `.gemini` itself                                                 |
| `--app_data_dir=../../out`                                                                                                                                                     | outside `$HOME` (`<parent of HOME>/out/…`)                                               |
| `--app_data_dir=~/tilde`                                                                                                                                                       | `.gemini/~/tilde/…` (no `~` expansion)                                                   |
| `--app_data_dir=` (empty)                                                                                                                                                      | `.gemini/antigravity-oauth-token`                                                        |
| `--app_data_dir=/abs/path`                                                                                                                                                     | none: agy exits with `Failed to start: must not be absolute`                             |
| `--add-dir --app_data_dir=foo`, `--model --app_data_dir=foo`                                                                                                                   | the default (the option took it as its value)                                            |
| `-- --app_data_dir=foo`, or a positional argument                                                                                                                              | none: agy refuses the argument and exits                                                 |
| `GEMINI_DIR=<elsewhere>`, with or without the option                                                                                                                           | unchanged: `GEMINI_DIR` moves neither                                                    |
| `ANTIGRAVITY_APP_DATA_DIR`, `ANTIGRAVITY_GEMINI_DIR`, `JETSKI_APP_DATA_DIR`, `ANTIGRAVITY_CONFIG_REL_DIR`, `ANTIGRAVITY_EXECUTABLE_DATA_DIR` (names found in the 1.4.7 binary) | unchanged                                                                                |

With a session bus address that cannot be reached, agy also opened the
marker in the same directory (`.gemini/<name>/cache/antigravity-keyring-unavailable`);
none of the traced runs opened `.gemini/jetski-standalone-oauth-token` or
`.gemini/cache/antigravity-keyring-unavailable`. With no login in the
directory agy printed `Authentication required. Please visit the URL to
log in` and waited for a browser sign-in. These observations supersede the
static reading above where they differ: `GEMINI_DIR` does not relocate the
CLI stack's files in any traced release. The option-value rule follows Go's
`flag` package, and agy 1.2.3 to 1.4.7 list the same options that take a
value (`--add-dir`, `--agent`, `--conversation`, `--effort`,
`-i`/`--prompt-interactive`, `--input-format`, `--json-schema`,
`--log-file`, `--mode`, `--model`, `--output-format`, `-p`/`--print`/`--prompt`,
`--print-timeout`, `--project`). macOS was not traced; the Go code paths
are the same (`$HOME`-relative).

Agent Harbor follows this in remote mode
([Remote-LLM-Proxy-Google-Logins.md § What the device's agy sees](../Remote-LLM-Proxy-Google-Logins.md#what-the-devices-agy-sees),
decision Q58) and in session discovery (`app_data_dir_from_args` takes the
last occurrence; an absolute value names no data root).

Open items, not yet aligned with these traces:

- **Session discovery still honours `GEMINI_DIR`.** The Gemini home of the
  caller (`gemini_dir_for_current_user`) and of a running agy
  (`process_gemini_dir`) is `$GEMINI_DIR` when set, and the session writer,
  the recorder ingest, `ah health` and the session-file audit resolve it the
  same way, although no traced release reads it. With `GEMINI_DIR` unset or
  `$HOME/.gemini` (as every Agent Harbor launch sets it) the result is the
  same; with it pointing elsewhere discovery looks in a directory agy never
  writes. _Fix direction:_ resolve the data roots from `HOME` alone in every
  one of those modules, together.
- **A stored account is projected into three app data directories only.**
  Outside remote mode the account's login is written to `antigravity-cli`,
  `antigravity` and `antigravity-ide` of the managed home and of the
  host-home projection (whose rebuilt directories hold it and a fresh marker
  each), and the re-import reads all three (HL13: the fleet's launches pass
  `--app_data_dir=antigravity`). Any other `--app_data_dir` finds no login: a
  one-shot host-home launch is refused before agy starts with a message
  naming `--app_data_dir`; an interactive or isolated launch reaches agy's
  browser sign-in. _Fix direction:_ the shared resolver
  (`app_data_dir_values`, `app_data_dir_under_home`) for the projection, the
  re-import and the mirror's rebuilt directories, as decision Q58 does for
  the placeholder.
- **A host-home launch's native log goes into the caller's agy directory.**
  The launch passes `--log-file <home>/.gemini/antigravity-cli/agy-<session>.log`
  (`agy.log` without a session id), which for `--home-isolation host` is the
  caller's own `~/.gemini/antigravity-cli`: the file is the launch's, but an
  unrecorded launch shares `agy.log` with the caller's own runs. _Fix
  direction:_ a log file under the Agent Harbor state root for a home the
  launch does not own.

#### `ah credentials import agy`

`ah credentials import agy [NAME]` (alias `antigravity`) resolves the host's
login in `agy`'s own order and takes the first usable candidate:

1. ✓ the OS keyring entry (service `gemini`, account `antigravity`), with the
   go-keyring prefixes decoded. On Linux the Secret Service lookup never
   unlocks a locked collection, never shows a prompt, and gives up after 3
   seconds. On macOS it runs `/usr/bin/security` by absolute path with a
   scrubbed environment;
2. ✓ the legacy file `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`;
3. ✓ the jetski file `~/.gemini/jetski-standalone-oauth-token`.

Every candidate goes through the same validator: auth method `consumer` or
`gcp` and a non-empty `token.access_token`. A candidate that is missing,
unreadable, invalid or (for the keyring) unavailable is recorded and the next
one is tried, so a keyring failure never hides a usable file.

- ✓ Setting `AH_DISABLE_KEYCHAIN_FALLBACK` (to any value) disables every OS
  keyring read Agent Harbor makes, including this one. The import then looks
  at the two files only.
- ✓ When no candidate is usable, the error names every location in order with
  the reason it was not used, and never includes token content.
- ✓ `ah health` locates the login the same way but only checks that the keyring
  entry exists, without reading its secret, so macOS shows no Keychain access
  dialog. Files are read and validated as for the import.
- ✓ The login carries `token.refresh_token`, a Google OAuth refresh token.
  Google refresh tokens do not rotate: a refresh returns no new refresh token,
  and the token stays valid until it is revoked or unused for six months
  ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
  and agy logins are observed to stay valid for long periods across use. The
  imported account is therefore not recorded as `rotating-token`: it keeps an
  unrecorded kind, is sealed into the vault at import on a vault-enrolled
  device without the rotating-credential warning, and a plain
  `ah credentials push` uploads it (see
  [Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md#sync-policy-by-credential-tier)).
  An agy account recorded `rotating-token` by an earlier release keeps that
  kind until it is removed and imported again.

#### Launching a stored account (`ah agy --account <name>`)

Agent Harbor launches `agy` with `HOME` set to the account's managed home and
`GEMINI_DIR=<home>/.gemini`. For an account launch:

- ✓ **Projection into both token files.** The stored login is written to
  `<home>/.gemini/antigravity-cli/antigravity-oauth-token` and to
  `<home>/.gemini/jetski-standalone-oauth-token`, so each stack finds it. A new
  file is created with mode 0600; an existing one is restricted to 0600 before
  it is rewritten. Every directory between the managed home and each file is
  restricted to 0700 first.
- ⚠ **Keyring-unavailable markers.** Both stacks' markers in the managed home
  are created, or have their mtime set to now, at launch and again well
  inside each hour for as long as the session runs, so `agy` runs file-only
  for the whole session: it neither reads the host user's keyring login
  ahead of the projected account nor saves the account's refreshed token
  into the host keyring. Failing to write a marker fails the launch. `DBUS_SESSION_BUS_ADDRESS` is left alone,
  because clearing it does not stop `agy` from finding `/run/user/<uid>/bus`
  and would break D-Bus users among the agent's commands.
- ✓ **Freshest-copy re-import.** When the account is next launched, the managed
  home's two token files are compared and the freshest usable copy is
  re-imported: the later `token.expiry`, then the later mtime, and the legacy
  file on a full tie. Unusable copies are skipped. A token rotated by either
  stack is therefore kept.
- ✓ Host token files are never imported into a stored account, because a
  `StoredToken` carries no account identity. They remain candidates only for a
  no-account remote launch.
- ✓ **Remote executors** receive the login under both token paths. Files that
  hold no usable login are skipped.

#### Through the remote LLM proxy (observed with agy 1.4.5)

A remote proxy serves agy's Google login and refreshes it on the proxy host;
the device's agy runs with a placeholder `StoredToken`
([Remote-LLM-Proxy-Google-Logins.md § Google OAuth logins (agy)](../Remote-LLM-Proxy-Google-Logins.md),
decision Q32). The design rests on these observations of the released agy
1.4.5 (Linux, musl build), run with a temporary `HOME`, no session bus and
an intercepting test proxy:

- **Where the login is read.** agy 1.4.5 reads
  `$HOME/.gemini/antigravity-cli/antigravity-oauth-token` (the default app
  data directory; [§ Where the app data directory is](#where-the-app-data-directory-is))
  and ignores `GEMINI_DIR` for it (with `GEMINI_DIR` pointing elsewhere, its login there
  was not found and agy started its interactive login, writing its state
  under `$HOME/.gemini/antigravity-cli`). The jetski file alone is not read
  either. So a placeholder needs its own `HOME`.
- **Refresh.** Only when `token.expiry` has passed (a Go
  `oauth2.TokenSource`): `POST https://oauth2.googleapis.com/token`,
  form-encoded `grant_type=refresh_token`, `refresh_token`, `client_id`
  (`1071006060591-…apps.googleusercontent.com` for a `consumer` login — a
  public client id, not a secret) and a
  `client_secret` embedded in the binary. Agent Harbor never hard-codes the
  secret: when an agy login is taken into custody on a remote-proxy store,
  `ah credentials add` / `import` scans the installed agy binary for it and
  records the client with the login
  ([Remote-LLM-Proxy-Google-Logins.md § Google OAuth logins (agy)](../Remote-LLM-Proxy-Google-Logins.md),
  decision Q32). It stores `access_token` and the expiry from `expires_in`
  and keeps its refresh token when the answer has none. A Cloud Code `401`
  answered to an unexpired token is reported ("Eligibility check failed:
  UNAUTHENTICATED"), not refreshed. A `400 invalid_grant` answer makes agy
  start its interactive login. A `gcp` login with an expired token was not
  refreshed; agy started its interactive login.
- **Before Cloud Code.** agy fetches `GET
https://www.googleapis.com/oauth2/v2/userinfo` with its access token and
  refuses to start when it fails ("Eligibility check failed: failed to fetch
  user info: 401 Unauthorized"). It then calls
  `daily-cloudcode-pa.googleapis.com` (`loadCodeAssist`,
  `fetchAvailableModels`, …), and also reaches `antigravity-unleash.goog`,
  `play.googleapis.com` (telemetry, with its access token), its updater and
  the Playwright download hosts (`playwright*.azureedge.net`), none of which
  it needs to complete a turn. Its first model request asks for a
  conversation title.
- **Through the proxy** (`ah agent start --agent agy` in remote mode, the
  real-binary test of Remote-LLM-Proxy-Google-Logins.md): the turn completes with the
  placeholder, and with an expired placeholder agy sends two refresh grants
  (both answered by the proxy) and stores the answer.

#### Known limitations

- ⚠ **The markers expire after one hour.** A session that runs longer may
  resume using the keyring. Its next refresh is then saved into the host
  keyring, and the rotated token is missing from the projected files that the
  next launch re-imports. The markers are touched when the launch
  configuration is built, not at spawn.
- ⚠ **Remote executors get no markers.** A remote `agy` whose environment has
  a working keyring is not kept off it.
- ⚠ **A marker can still be fresh for a later no-account launch** in the same
  managed home within the hour, which then also runs file-only.
- ⚠ **Not verified against a live `agy` 1.4.x.** The storage model above comes
  from static analysis of 1.3.5, and the integration tests use fixture tokens
  and a fake Secret Service.

These gaps are tracked in
[issues/2026-10-20-agy-account-launches-stay-off-the-os-keyring-only-for-an-hour-and-only-locally.org](../../issues/2026-10-20-agy-account-launches-stay-off-the-os-keyring-only-for-an-hour-and-only-locally.org).

#### Implementation

- [`crates/ah-agents/src/os_keyring.rs`](../../crates/ah-agents/src/os_keyring.rs):
  the read-only `KeyringReader` (macOS `security`, Linux Secret Service),
  `AH_DISABLE_KEYCHAIN_FALLBACK`, and `decode_go_keyring_value`.
- [`crates/ah-agents/src/antigravity.rs`](../../crates/ah-agents/src/antigravity.rs):
  `AgyCredentialResolver` (`resolve`, `locate`), `AGY_KEYRING_ENTRY`, the token
  file constants, and `mark_os_keyring_unavailable`.
- [`crates/ah-cli/src/credentials/commands.rs`](../../crates/ah-cli/src/credentials/commands.rs):
  `import_account` (classification and the seal at import).
- [`crates/ah-credentials/src/kind.rs`](../../crates/ah-credentials/src/kind.rs):
  `RefreshTokenSemantics::of`, the provider table that lists Google logins as
  reusable.
- [`crates/ah-cli/src/agent/start.rs`](../../crates/ah-cli/src/agent/start.rs):
  account projection, `freshest_agent_home_credentials`, and the remote
  credential files.

#### Key Integration Tests

- [`crates/ah-cli/tests/credentials_commands.rs`](../../crates/ah-cli/tests/credentials_commands.rs):
  `test_credentials_import_agy_reads_keyring_only_login` runs the real `ah`
  binary against a fake Secret Service on a private `dbus-daemon`; the
  legacy-file-only, jetski-only and no-login cases assert the imported account
  and the error that names every location.
- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../../crates/ah-cli/tests/vault_sync_e2e.rs):
  `e2e_imported_google_logins_push_without_include_rotating` (an agy and a
  Gemini import are sealed and uploaded by a plain push),
  `e2e_imported_rotating_logins_never_fan_out_without_a_custodian` (Codex and
  `grok login` imports are held back) and
  `e2e_minted_long_lived_claude_token_syncs_without_include_rotating`.
- [`crates/ah-cli/src/agent/start_tests.rs`](../../crates/ah-cli/src/agent/start_tests.rs):
  `agy_account_projects_token_files_and_keeps_agy_off_the_os_keyring`,
  `agy_account_reimports_a_token_rotated_into_either_file` and
  `remote_agy_credential_files_cover_both_token_paths`.

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.gemini/antigravity-cli/antigravity-oauth-token`, read only because agy's own keyring-unavailable marker is fresh (the run also hides the session bus). **Routing:** `HTTPS_PROXY` + `SSL_CERT_FILE`; Cloud Code, Unleash and the token endpoint answered by the probe and `llm-api-proxy test-server`. **Sessions:** `agy -p` and the TUI (theme and terms screens answered).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/agy.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions      | native-file, 503   | native-file, 401       | native-file, next turn |
| ------------- | ------------------ | ---------------------- | ---------------------- |
| 1.1.10        | kept A (1 retry)   | no retry (turn failed) | kept A                 |
| 1.2.3 – 1.4.7 | kept A (4 retries) | no retry (turn failed) | kept A                 |

| Versions      | ui-login, 503          | ui-login, 401          |
| ------------- | ---------------------- | ---------------------- |
| 1.2.3 – 1.4.7 | no retry (turn failed) | no retry (turn failed) |

Measured 2026-10-26.

**What the runs show:**

- agy retries `503` (not `529`, which it treats as final) with the old login (1.1.10 once, later releases four times); a `401` fails the turn; the next turn keeps the old login.
- **UI login** (`/logout` while the turn is pending): it **deletes the login file** and the pending turn fails.
- **Second-session login:** none (agy signs in at start only when it has no login). **Programmatic:** no documented interface.

**Selected strategy:** Every measured version: **M6**.

**Needs a real test account:** The Google sign-in at start.

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                                                                                                                                                                                |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `resume`           | `agy --conversation=<id>`; the id names `~/.gemini/antigravity-cli/conversations/<id>.db` (§ Session continuation). **Not in code**: AH declares agy `Stateless` and restores it by prompt replay (`session_forker.rs`); LU-M6 adds the argv.                                                                                              |
| `quit`             | assumption: `/exit`. The lab stopped 1.3.5 with `Ctrl+C` twice at the idle prompt, after which the conversation resumed whole.                                                                                                                                                                                                             |
| `idle_prompt`      | assumption.                                                                                                                                                                                                                                                                                                                                |
| `turn_end_report`  | the `Stop` hook → turn boundary (in code; not observed in this work).                                                                                                                                                                                                                                                                      |
| `sub_agent_report` | assumption: none.                                                                                                                                                                                                                                                                                                                          |
| `background_store` | assumption: none beyond the process tree.                                                                                                                                                                                                                                                                                                  |
| `watcher_classes`  | unobserved: no watcher class is measured. Observed (1.3.5) for tool calls: a `run_command` command is a direct child of `agy`, not a relay. agy has no takeover harness, so no relay is set up for it, and as a Go binary its spawns would not pass through the shim's libc hooks either.                                                  |
| `rearm`            | measured (1.3.5, 2026-11-08) for a foreground command only: a command running when agy is killed does not survive it, and the resumed agent does not run it again; a command that went asynchronous (past `WaitMsBeforeAsync`) was not tested ([evidence](../evidence/live-upgrades-lu-m5/resume-behavior.md#antigravity-135-2026-11-08)). |
| `resume_behavior`  | measured (1.3.5, 2026-11-08): no turn by itself after a checkpoint stop or a mid-turn stop; after a mid-turn stop the resume shows "Interrupted · What should Antigravity CLI do instead?" and waits.                                                                                                                                      |
| `draft`            | assumption: read from the input box on screen.                                                                                                                                                                                                                                                                                             |
| `quirks`           | 1.3.5: the conversation store is `<id>.db`; a title request ("You are a conversation title generator") precedes the first turn; `run_command` requires `WaitMsBeforeAsync`, `toolSummary` and `toolAction`.                                                                                                                                |
| `tested_versions`  | 1.3.5 (`agy_1_3_5_resume_behavior_is_measured`, lab measurement).                                                                                                                                                                                                                                                                          |

## Cloud Sessions (Remote Agents)

For Google Antigravity's cloud-hosted Remote Agents (`agy --remote-agent`, `antigravity.google.com`), including live-measured VM specs, quota mechanics, and the `aicode.googleapis.com` + Remote Control remote LLM proxy requirement (`RLP-AREQ9`), see [AntiGravity-Cloud.md](AntiGravity-Cloud.md) (verified 2026-12-14).
