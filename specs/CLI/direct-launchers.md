# AH CLI: Direct Agent Launchers

[← Back to CLI Overview](README.md)

---

## 20) Direct Agent Launchers (`ah codex`, `ah claude`, …)

Top-level commands that launch specific third-party agent software directly with sandbox, recording, and agent configuration handled automatically. Each agent gets its own subcommand. `ah amp` and `ah qwen` are the same class of command as `ah codex`, `ah claude`, `ah gemini`, and the other `ah <agent>` launchers.

These commands handle five responsibilities in **minimal-impact mode** by default (so users can simply prepend `ah` to their existing agent commands, e.g. `ah claude ...`):

1. **Agent configuration & native TUI** — selecting the right agent type, model, MCP servers, preserving the agent's native TUI (`--agent-ui-style native`), and passing through extra flags to the underlying agent CLI.
2. **In-place working copy** — defaults to `--working-copy in-place` so the agent operates directly in the current checkout with zero workflow disruption (automatically upgrading to `isolated` when `--from-snapshot` or `--starting-point` is passed, or when `--branch` targets an isolated branch).
3. **Sandbox setup with native bypass mirroring** — the launch runs under the spec the shared [sandbox selection and override flags](sandbox.md#sandbox-profile-selection-and-shared-flags) resolve to; with no selection that is the built-in `local` profile (Agent Harbor's local OS sandbox), as on every launching command, `ah agent start` included. Use `--no-sandbox` to disable. The launcher resolves the spec before anything else (`--print-sandbox-spec` prints it and exits); the recorder's agent and a detached run it re-executes resolve the same argv again. Furthermore, if the user disables the third-party agent's native sandbox / permission prompts on the `ah <agent>` command line (either directly, e.g. `ah claude --dangerously-skip-permissions ...`, or after `--`, e.g. `ah claude ... -- --dangerously-skip-permissions`, `--dangerously-bypass-approvals-and-sandbox`, `--yolo`, `--allow-all`, etc.), Agent Harbor automatically runs with its own sandbox disabled (`--no-sandbox`) while still passing the bypass flag to the third-party agent.
4. **Anti-halting supervision** — live anti-halting monitoring is enabled by default (`--no-monitoring` disables it), catching stalled turns, prompt loops, and silent background termination.
5. **Session recording, remote control & session persistence** — the command wraps execution with AHR session recording (`events.ahr` / `recording.ahr`). When a remote server is configured (`startup.remote_server`, `network.service_base_url`, `AH_REMOTE_SERVER`, `AH_REST_BASE_URL`, or `[servers.<name>]`) and the user is logged in (`ah login`), the local daemon automatically enrolls the host for remote control over QUIC and streams session recordings (`AhrUploader`) and workspace state to the remote server.

These commands are **not** responsible for workspace snapshot/branch setup — that is handled by the TUI/task system that invokes them. The intent is for the existing `ah agent record "ah agent start ..."` flow to eventually invoke these commands instead, once integration tests verify behavioral parity.

```text
ah <agent> [PROMPT] [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Launch the specified agent in a sandbox with session recording. Options
  after `--` are passed verbatim to the underlying agent CLI (see "Arguments
  after `--`" below).

SUPPORTED AGENTS
  ah codex       OpenAI Codex
  ah claude      Claude Code
  ah copilot     GitHub Copilot
  ah gemini      Google Gemini
  ah goose       Goose
  ah grok        Grok Build
  ah muse        Muse Code
  ah zcode       ZCode (Z.ai)
  ah minimax-code MiniMax Code (alias: ah mcode)
  ah amp         Sourcegraph Amp
  ah cursor      Cursor CLI (alias: ah cursor-agent, ah cursor-cli)
  ah opencode    OpenCode
  ah qwen        Qwen Code
  ah agy         AntiGravity CLI

GUI-CLASS AGENTS
  ah cursor-gui    Cursor, the desktop editor
  ah antigravity   Antigravity, the desktop agent manager

  These drive an application the operator can see, rather than a child
  process, and so deviate from the launchers above:

  * Sandboxing is UNSUPPORTED, not merely disabled — there is no child
    process to wrap. `--no-sandbox` is implied and `--sandbox-type` errors.
  * The session binds to a NEW window, verified through the accessibility
    tree (`ah desktop`) before any prompt is delivered. A pre-existing
    window on another workspace can never receive the session.
  * `--non-interactive` is unsupported: both launchers require a running
    desktop session.
  * Session recording is limited to what the application exposes; there is
    no PTY to capture.

  `ah cursor-gui` delivers the prompt through Cursor's deeplink, which by
  design only PRE-FILLS the composer and never submits. The submit is
  performed by desktop automation. Prompts the deeplink handler rejects
  silently (any `.env` mention, several exfiltration patterns, and a ~10 kB
  URL cap) are detected up front and typed instead.

  `ah antigravity` creates a conversation through the application's local
  `agentapi`, scoped to a dedicated per-branch project so it can never land
  in a pre-existing project's context.

ARGUMENTS
  PROMPT              Task prompt. Optional in interactive mode, and optional
                      with `--non-interactive` as well — see "Starting empty"
                      below.

COMMON OPTIONS
  --model <MODEL>         Model to use
  --prompt <TEXT>          Prompt text (alternative to positional PROMPT)
  --branch <BRANCH>       Run IN a branch `ah branch create` already made,
                           instead of provisioning a workspace of this
                           launch's own. Takes the branch id (`branch-…`) or
                           the `--name` it was created with, and resolves it
                           through the same resolution `ah branch exec`,
                           `ah branch enter` and bare `ah branch` use — so an
                           unknown, deleted, reclaimed or un-enterable branch is
                           refused in the same words by all four. The launch
                           then runs with the branch context exported
                           (`AH_BRANCH_ID`, `AH_BRANCH_PATH`, … — see
                           [Composable-Branch-Agent-Workflow.md](../Composable-Branch-Agent-Workflow.md)),
                           which is how the sandbox and the snapshot hooks
                           already learn not to build a second workspace inside
                           the branch.
  --role <NAME>           Select this role's system prompt from the registry
                           (`ah-lib/roles/<name>/`, overridable per role under
                           `[prompts.roles.<name>]` — see
                           [Configuration.md](../Configuration.md) §"`[prompts]`
                           Section"). An unknown role is REFUSED, naming every
                           role this host knows; a role that resolved to nothing
                           would be indistinguishable from a working session
                           until its output was wrong.
                           Which channel carries it is that section's own
                           `auto` rule over the adapter's capabilities: the
                           agent's append flag where it has one, its replace
                           flag otherwise, and the universal `assembly`
                           fallback when it has neither.
  --acp                   Launch the ACP (Agent Control Protocol) flavour.
                           Supported by: Codex, Claude, Opencode, Goose, Grok.
                           Errors for agents without ACP support.
  --account <NAME>        Credential account for authentication: its name,
                           or the `<agent>:<name>` label `ah accounts list`
                           prints, which names only that agent's account, so
                           it must be the launched agent's (a held Codex or
                           grok login serves OpenCode and Goose only through
                           a remote LLM proxy, by its bare name). Another
                           agent's label, a credential
                           selector or an invalid name is refused before the
                           launch does anything, saying why. With
                           `--home-isolation host` it is projected without
                           writing the caller's HOME. Without it, a host-home
                           launch picks an active stored account by the
                           selection policy, never by prompting, and keeps
                           the agent's own login when there is none
                           ([Credentials-Management.md](../Credentials-Management.md)
                           §"Stored accounts with the host HOME").
  --llm-api <ALIAS|URL>   LLM API endpoint: URL, [[llm-provider]] name, or built-in alias
  --llm-api-key <KEY>     API key for custom LLM API
  --non-interactive       Single-turn execution mode
  --cwd <PATH>            Working directory
  --completion-criteria <FILE>
                          The session's completion criteria: a JSON file, or TOML
                          when FILE ends in `.toml`, holding the REST
                          `completionCriteria` object. Needs --supervised (the
                          daemon evaluates them); refused otherwise. See
                          [Task-Completion-Criteria.md](../Task-Completion-Criteria.md).
  --server <NAME|URL>     Start the session on this server instead of on this
                           machine: a `[servers.<name>]` catalog name or a URL,
                           resolved and authenticated exactly as for
                           `ah agent start --server` (stored `ah login`
                           session, else the catalog entry's API key). With
                           `--executor <ID>` or `--requires <FEATURE>` the
                           server places it on an enrolled executor
                           (Self-Hosted-Fleet.md §3.4). The launch is one REST
                           call: nothing is recorded, detached or provisioned
                           here, and arguments after `--` are refused.
                           `--api-base-url` wins when both are given. `ah
                           session new` takes the same flag.
  --label <k=v>           Label the task the launch creates; repeatable. Needs a
                           server (`--server`, `--api-base-url` or
                           `AH_API_BASE_URL`): the labels ride the task request,
                           and a launch on this machine, which records none, is
                           REFUSED rather than silently dropping them. A value
                           without `=` is refused before anything is sent. A
                           Manager marks a worker it starts for a conversation
                           with `--label ah.conversation=<id>`
                           (Manager-Agent.md FM-AREQ52). The key is non-empty
                           without whitespace, and a key given two values is
                           refused. Keys in the namespaces the server owns
                           (`ah.manager.*`, `ah.workspace.*`, `ah.launch.*`,
                           `agentHarbor*`) are refused before anything is sent
                           (the server refuses `ah.workspace.*`, `ah.launch.*`
                           and unknown `agentHarbor*` keys itself); use the flag
                           that means them (`--executor`, `--role`). `ah session
                           new` takes the same flag.
  --executor <ID>         Run on this executor (as `ah executor list` names it)
  --requires <FEATURE[@REQ]>  Run on an executor advertising the feature;
                           repeatable; needs a server
  --description <TEXT>    One-line description of the session (at most 200
                           characters, no control characters), shown by
                           `ah session list` and `show` here and on the servers
                           this machine's daemon registers the session with,
                           where it identifies the session in place of the
                           working directory they never learn
                           ([session.md](session.md#ah-session-new)). None by
                           default; nothing derives one.
  --auto-answer <SET>     The session's consent to the Manager: which waiting
                           items (`questions`, `permissions`, `feedback`,
                           `product-decisions`, `continue`, `all`, `none`; plus
                           `safety-prompts`, which `all` does not cover) a
                           Manager may answer on the operator's behalf while
                           the session stays open. Precedence: the flag >
                           `AH_AUTO_ANSWER` > `[manager] auto-answer`; the
                           default is `none` (`--task-executor agent-harbor`:
                           `all`). A set that grants something is recorded
                           with the session as its `manager` block, the block a
                           task carries on `POST /api/v1/tasks` and an
                           interactive session on `POST /api/v1/sessions`: on
                           its row on this machine, on every server this
                           machine's daemon registers it with (`PUT
                           /api/v1/sessions/{id}/direct`), and on the task a
                           `--server` launch creates. It is enforced there the
                           same way ([Manager-Agent.md](../Manager-Agent.md)
                           FM-AREQ8; operator decision 2026-11-24). A session
                           that grants nothing carries no block, and a Manager
                           only drafts for it.
  --auto-answer-timing <MODE>
                           When the Manager evaluates the session's waiting
                           items: `elapsed`, `cache-deadline` or `earliest`, as
                           for `ah task` ([task.md](task.md)). Precedence: the
                           flag > `AH_AUTO_ANSWER_TIMING` > `[manager]
                           auto-answer-timing`; `elapsed` by default. Recorded
                           in the `manager` block, so it has effect only with
                           a consent `--auto-answer` grants.
  --mcp-config <PATH>     Path to MCP configuration file (JSON)
  --detach                Start the agent in a detached child, print its
                           coordinates and return immediately. The printed id is
                           a session id, so the `logs` / `prompt` / `stop`
                           commands the launch prints take it verbatim. The
                           flags, `AH_DETACH_AGENTS` and
                           `agents.detach = auto | always | never` are
                           [Auto-Daemonization.md](../Auto-Daemonization.md)
                           §"Choosing foreground or detached", resolved by the
                           one helper every launching command shares.
  --no-detach             Hold the foreground until the agent exits.
                           For a direct launcher this is already what `auto`
                           does: `auto` keeps the foreground and detaching is an
                           explicit request, because **Agent Harbor launches
                           agents by invoking these commands** inside a shell it
                           has marked `IN_AGENT_SHELL` (`ah review` gives every
                           reviewer's launcher that variable), so that signal
                           cannot also mean "the caller wants a detached
                           sub-session". The flag exists so a caller can force
                           the foreground over an `AH_DETACH_AGENTS` or
                           `agents.detach` that says otherwise.
                           A recorded foreground launch assembles its session
                           report and publishes `session.finished` exactly as a
                           detached one does, so `ah session report <id>`
                           answers for it from the moment it starts
                           ([session.md](session.md#ah-session-report)).

  Sandbox (the built-in `local` profile by default; sandbox.md § Sandbox
  Profile Selection and Shared Flags):
  --sandbox-profile <NAME> Sandbox profile to run under
  --sandbox[=<NAME>]      Same as --sandbox-profile; bare: the default profile
  --no-sandbox            Disable sandbox (agent runs directly on host)
  --sandbox-type <KIND>   Deprecated: use --sandbox-profile <KIND>
  --print-sandbox-spec    Print the resolved sandbox spec and exit
  --allow-network <BOOL>  Allow network access in sandbox (profile default: no)
  --allow-containers <BOOL> Allow container access in sandbox (profile default: yes)
  --allow-vms <BOOL>     Allow VM workloads in sandbox (profile default: yes)
  --allow-kvm <BOOL>      Allow KVM access in sandbox (profile default: no)
  --mode, --mount-rw, --overlay, --blacklist, --tmpfs-size, --pids-max,
  --memory-max, --memory-high, --cpu-max, --debug, --no-escape,
  --mmap-exec-policy, --mmap-exec-allow
                          The other shared override flags
                          (default: true on Linux hosts where /dev/kvm exists)

  Working copy, HOME and recording (see "Host-home launches" below):
  --working-copy <MODE>   Where the agent works: `in-place` (default: the
                          current checkout, no isolation), `auto` (also
                          spelled `isolated`: a CoW overlay, else a worktree,
                          never in place), `cow-overlay` or `worktree`.
                          `--from-snapshot`, `--starting-point` and an
                          isolated `--branch` provision an isolated copy.
  --fs-snapshots <PROVIDER>
                          Snapshot provider: `auto` (default: ZFS, Btrfs,
                          AgentHarborFS, then Git, for preparing an isolated
                          working copy), `zfs`, `btrfs`, `agentharborfs` (or
                          its `-fuse`, `-interpose`, `-fskit` backends),
                          `git`, or `disable`. Naming a provider also turns
                          on continuous snapshots (one after every
                          file-changing tool call), which are otherwise off;
                          `auto` does not. `disable` takes no snapshots at
                          all and, with `--working-copy in-place`, prepares
                          nothing.
  --home-isolation <MODE> Whose HOME the agent runs with: `isolated`
                          (default: a HOME Agent Harbor manages under
                          AH_HOME) or `host` (the caller's own HOME, with
                          the agent's own login and settings; a stored
                          account is projected without writing it — see
                          `--account` — sandboxed or not).
  --no-record             Run the agent without the AHR recorder, so with no
                          recording, no session viewer and no login-prompt
                          or silence watch (§"One-shot launches fail fast").
  --no-viewer             Record headless: the session is recorded, but the
                          viewer is not drawn on the terminal. The viewer is
                          also left out with `--non-interactive`, in a
                          detached run, and when there is no terminal.
  --no-monitoring         Turn off Agent Harbor's monitoring: live
                          anti-halting supervision, request capture and the
                          token usage derived from it, command-trace
                          snapshots and the task-manager socket. Launch and
                          recording are kept.

  Web & Research:
  --web                   Enable web search capabilities

  Desktop & Browser:
  --desktop [NAME]        Enable desktop automation session (auto-allocate or named)
  --browser [PROFILE]     Enable browser automation with named profile (default: "default")

  MCP Convenience Flags (inject well-known MCP servers):
  --puppeteer             Puppeteer browser automation
  --github                GitHub API
  --context7              Context7 library documentation
  --linear                Linear issue tracker
  --jira                  Jira / Atlassian issue tracker
  --slack                 Slack messaging
  --discord               Discord messaging
  --teams                 Microsoft Teams messaging

  Extensions (named bundles of skills + MCP servers + plugins + credentials + UI
  surfaces — see Extensions.md):
  --with <EXTENSION>[:KEY=VALUE]
                          Add a named session-affecting Extension for this launch
                          (repeatable), on top of the union of the tenant / team /
                          workspace / repo enabled Extensions (the merged
                          `extensions.*.enabled` keys). An optional
                          `:key=value` (repeatable per Extension) sets a per-task
                          option value, layered over the resolved scope options
                          for this one task and validated against the manifest's
                          `[[options]]` schema.
                          Naming a SaaS connector (`category = "saas-connector"`,
                          e.g. `stripe-finance`) or a department preset
                          (`category = "department-preset"`, e.g. `finance-suite`,
                          `marketing-suite`, `legal-suite`) also enables its
                          transitive `depends_on` Extensions, in a stable order
                          and without duplicates; an unknown name or a missing
                          dependency is refused before anything is materialized,
                          listing the known Extensions
                          (Department-SaaS-Connectors.md). Also accepted by
                          `ah agent start` and `ah task create`.
  --without <EXTENSION>   Remove a named Extension for this launch (repeatable);
                          removals always win. Also accepted by `ah agent start`.
  --role-with <ROLE>:<EXTENSION>[:KEY=VALUE]
                          Attach a session-affecting Extension to a specific role — a
                          session-loop sub-agent (`planning`, `implementation`,
                          `reviewer`, …) or a review role. The role's effective
                          set is `UNION(task session-affecting set, role set)`;
                          repeatable. Only `affects_sessions = true` Extensions are
                          eligible per-role. Review-role Extensions may instead be
                          declared as the `extensions` / `with` / `without` fields on
                          a `[[review_agents]]` entry in `.agents/config.toml`.
  --role-without <ROLE>:<EXTENSION>
                          Remove a named Extension from a role's set (repeatable);
                          removes from that role's union.

EXAMPLES
  # Start Claude interactively (sandbox enabled by default)
  ah claude

  # Start Codex with a prompt in non-interactive mode
  ah codex "Fix the failing test in auth.rs" --non-interactive

  # Start Claude in ACP mode with GitHub MCP server
  ah claude --acp --github

  # Disable sandbox for trusted local work
  ah codex --no-sandbox "Quick formatting fix"

  # Start Gemini with desktop automation and Puppeteer
  ah gemini --desktop --puppeteer "Automate the signup flow"

  # Allow network access in sandbox
  ah claude --allow-network true "Install dependencies and run tests"

  # Pass extra flags to the underlying Codex CLI
  ah codex "Refactor the parser" -- --full-auto

  # A host-home launch (the fleet's composition): the current
  # checkout, the caller's own HOME and login, recorded, no sandbox
  ah claude --no-sandbox --working-copy in-place --fs-snapshots disable \
    --home-isolation host

  # The same, one-shot, on a stored account
  ah codex --no-sandbox --working-copy in-place --fs-snapshots disable \
    --home-isolation host --account work -- exec "Summarize the diff"

  # Launch Claude with the figma-wireframing Extension for this task only
  ah claude --with figma-wireframing "Wireframe the pricing page"

  # Set a per-task option value on an Extension for this launch
  ah claude --with repo-stats:window=90d "Summarize this quarter's throughput"

  # Enable a whole department stack (the preset and its connectors)
  ah claude --with finance-suite "Reconcile October Stripe payouts"

  # Give the reviewer role its own Extension for this launch
  ah claude --role-with reviewer:spec-review "Implement and review the change"

  # A branch of its own, an agent in it, and no prompt yet
  branch=$(ah branch create --name auth-refactor --json | jq -r .branch_id)
  session=$(ah claude --branch "$branch" --role implementation --non-interactive)
  ah session prompt "$session" "Read the auth crate and summarize it."
```

### Permission posture

Agent Harbor launches every local agent CLI with that agent's own permission
prompts bypassed, with or without its OS sandbox, `--no-sandbox` included
(owner decision 2026-10-16). Agent Harbor is the policy owner for the process
tree, and a direct launch exists to run unattended, including
non-interactively (`-p`, `exec`, `run`). The argument each agent receives:

| Agent             | Bypass argument                                                              |
| ----------------- | ---------------------------------------------------------------------------- |
| `ah claude`       | `--dangerously-skip-permissions`                                             |
| `ah agy`          | `--dangerously-skip-permissions`                                             |
| `ah codex`        | `--dangerously-bypass-approvals-and-sandbox`                                 |
| `ah grok`         | `--always-approve`                                                           |
| `ah muse`         | `--approval-mode never --disable-sandbox`                                    |
| `ah zcode`        | `--mode yolo`                                                                |
| `ah minimax-code` | `permissionMode: bypassPermissions` (TUI, ACP); `--permission full` (`exec`) |
| `ah amp`          | `--dangerously-allow-all`                                                    |
| `ah opencode`     | none                                                                         |

OpenCode gets no bypass argument from Agent Harbor: its default permission
set already allows its tools, and an operator who wants its `--auto` passes it
after `--`. Grok also gets `--always-approve` when launched non-interactively
under a sandbox. Muse also gets `--approval-judge off` (its LLM approval judge
would otherwise settle approvals Agent Harbor never sees) and
`--trust-workspace` (for this run only); its `--llm-api` becomes Muse's
`--base-url`, its key travels only as `META_API_KEY`, and it always runs in a
synthetic HOME ([Muse.md](../3rd-Party-Agents/Muse.md)).
ZCode has no model flag: its `--llm-api` and `--zcode-model` (or `--model`)
become the one `api-key` provider of the `provider_config.json` Agent Harbor
writes into ZCode's synthetic HOME, and a one-shot turn also disallows
`AskUserQuestion`, `EnterPlanMode` and `ExitPlanMode`, which no client could
answer ([Zai-ZCode.md](../3rd-Party-Agents/Zai-ZCode.md)). Its TUI takes no
initial prompt, so an interactive `ah zcode` that carries one is refused until
the output matcher can type it.
MiniMax Code takes its bypass from the `config.yaml` Agent Harbor writes into
its synthetic data dir (`MINIMAX_DATA_DIR`), where `--llm-api` also becomes an
`agent-harbor` anthropic-messages custom provider selected as `defaultModel`;
without `--llm-api`, `--minimax-code-model` (or `--model`) becomes `mcode
--model`, a bare MiniMax id prefixed `minimax/`
([MiniMax-Code.md](../3rd-Party-Agents/MiniMax-Code.md)).

The bypass appears on the agent's argv exactly once. When the arguments after
`--` already contain the same argument (`--flag` or `--flag=value`, before any
inner `--`), Agent Harbor omits its own copy and the operator's spelling is the
one the agent parses, because some agent CLIs reject a repeated flag. A
wrapper that always adds an agent's bypass argument after `--` therefore needs
no per-launcher special case.

### Arguments after `--`

Everything after the first `--` is handed to the agent CLI **verbatim**: each
argument stays one argv element, in the order given, whatever it contains —
spaces, quotes, `=`, or a further literal `--`. This holds on the recorded path
(where the launcher re-executes itself under the recorder) and with
`--no-record`, for every agent above that runs a local CLI. `ah session new`
and `ah code` follow the same rule.

- **Position.** The arguments follow Agent Harbor's own arguments for the agent
  and precede anything the agent parses as a positional or after its own `--`
  (an interactive prompt, `opencode run`'s message, the TUI's project
  directory). So they are parsed as the agent's options, and on the Unix
  stdin-prompt wrapper (`sh -c '… "$@" < prompt'`) they are still separate
  elements.
- **No environment interpretation.** A `KEY=VALUE` token after `--` is an
  argument for the agent, never an environment variable. The `KEY=VALUE`
  environment convention belongs only to `ah agent start --agent-flags`, which
  is unchanged.
- **Model.** When these arguments already choose the model, Agent Harbor adds no
  model argument of its own, neither a default nor an explicit `--model`, which
  would put two conflicting model arguments on one argv (a warning is logged).
  With no model requested at all, Agent Harbor adds none and the agent chooses
  ([Model-Selection.md](../Model-Selection.md)). An argument chooses the model when, before
  any inner `--`, it is the agent's model option — `--model <m>` or
  `--model=<m>`; also `-m <m>`, `-m=<m>` or `-m<m>` for Codex, Gemini CLI, Qwen
  Code, Grok and OpenCode, whose CLIs define `-m` — or, for Codex, a
  `-c`/`--config` override of the `model` key. Recognition does not know which
  of the agent's options take values, so it errs toward finding a model choice,
  which only ever withholds Agent Harbor's.
- **Permission bypass.** Arguments after `--` do not suppress the permission
  bypass Agent Harbor adds (§"Permission posture"), but they are never doubled
  by it: when they already contain the agent's bypass argument, as `--flag` or
  `--flag=value`, Agent Harbor does not add its own copy.
- **Refused where there is no agent command line.** With `--acp` (including the
  ACP launch an empty start selects), `--cloud`, or a Direct API base URL, the
  launch has no agent argv to carry them, so it is refused before anything is
  provisioned rather than run without them. The refusal states the count of
  arguments, not their text, since they may hold a credential.

### Host-home launches

A **host-home launch** runs an agent the way the operator would run it
without Agent Harbor, in the same checkout and with the same login, while
Agent Harbor still records and supervises it. The fleet's own launcher
(not part of Agent Harbor) launches agents, normally in a tmux pane, with
this composition:

```text
ah <agent> --no-sandbox --working-copy in-place --fs-snapshots disable \
  --home-isolation host [--account <NAME>] -- <the agent's own arguments>
```

Each flag, and what the launch keeps:

- **`--no-sandbox`** — the agent runs directly on the host. Its own
  permission prompts are still bypassed (§"Permission posture").
- **`--working-copy in-place`** (the default for direct launchers) and
  **`--fs-snapshots disable`** — the agent works in the current checkout, and
  Agent Harbor prepares no workspace and takes no snapshot of any kind, so
  nothing is created next to the checkout and nothing is left to clean up.
  No snapshot hook is installed (the turn-boundary hooks that only notify the
  recorder stay), and the agent's environment carries
  `AH_CONTINUOUS_SNAPSHOTS=off`, so even a snapshot hook an older build left
  in the agent's settings takes nothing
  ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](../FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)).
- **`--home-isolation host`** — the agent runs with the caller's own HOME:
  its own configuration, history and login, exactly as when it is run
  directly. Without `--account`, the launch chooses among the agent's active
  stored accounts by the selection policy (`--accounts-strategy`, `balanced`,
  which `auto` also names, unless configured otherwise) or, with none, keeps the agent's own login; it
  never prompts for an account. A stored account (named with `--account`, or
  chosen) is projected through the agent's own carrier without writing the
  caller's HOME, and the projection is removed when the launch ends. A
  sandboxed launch does the same: the account's own projection home is the only
  one its agent can reach (operator ruling 2026-12-07; _Approved 2026-12-07 by ZK (sandboxed host-home accounts, v2)._)
  ([Credentials-Management.md § Stored accounts with the host HOME](../Credentials-Management.md#stored-accounts-with-the-host-home)).
- **After `--`** — the agent's own arguments, verbatim
  (§"Arguments after `--`"). `-p hi` (Claude Code, agy, Grok), `exec hi`
  (Codex), `run hi` (OpenCode) and `-x hi` (Amp) make it a one-shot launch
  (§"One-shot launches fail fast", §"One-shot launches end after the
  answer").

What stays on by default: AHR recording (`--no-record` turns it off), the
session viewer when there is a terminal (`--no-viewer`, see below), request
capture and anti-halting monitoring (`--no-monitoring`), and, when
`[llm-proxy] url` is configured, the remote LLM proxy (§"Remote LLM proxy").
The composition is verified for Claude Code, Codex, Grok, agy, OpenCode and
Amp by `host_home_launch_composition_matrix`
(`crates/ah-command-trace-e2e-tests/tests/host_home_credential_capture.rs`).

### The session viewer

A recorded launch with a terminal, and without `--non-interactive` or
`--no-viewer`, opens a **pinned window** of its session
([TUI-PRD.md → Window Kinds](../TUI-PRD.md#window-kinds-pinned-and-manager),
TWK-AREQ1..TWK-AREQ3): a title bar, the session's view, the right sidebar
on demand and Agent Harbor's status bar at the bottom
([Session-Viewer-Status-Bar.md](../Session-Viewer-Status-Bar.md)), with no
sessions sidebar. Its view starts as the agent's own TUI (the session viewer;
`--agent-ui-style ah` starts it on the Agent Harbor session column of
[Agent-Activity-TUI-PRD.md](../Agent-Activity-TUI-PRD.md#the-session-column)),
and the status bar's `TUI` and `LLM` buttons switch it at run time
(SVSB-AREQ21). The status bar names the leader key that reaches Agent
Harbor's commands at its left end (`Ctrl+6 then`). With
`--no-viewer`, or with no terminal, the session is recorded headless and the
agent's TUI draws on the terminal directly.

The viewer is the agent's terminal first
([ah-agent-record.md § Keys in the live recorder](../ah-agent-record.md)):

- **Every key goes to the agent unless it follows the leader**
  (`keys:ah-leader`, default `Ctrl+6`;
  [ah-agent-record.md §6.0.5](../ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)),
  among them `Enter` (it confirms the agent's dialogs and submits its prompt),
  the arrows, `Tab`, `Ctrl+C`, `?`, the function keys and pasted text. The
  leader followed by `h` (or `?`) opens a command palette listing every Agent
  Harbor command; the mnemonic followers `c`, `$`, `a` and `v` open the
  context breakdown, the cost, account and Agent Harbor versions popups,
  `Tab` switches to the AH TUI, and `t`, `g` and `e` open a terminal, the
  changes viewer and the editor in the task's workspace; the leader twice writes one leader (0x1E) to the
  agent. The `.ahr` replay viewer (`ah agent replay --viewer`) of a finished
  launch has the leader too: there it opens only the context, cost and
  versions popups, and the replay viewer's own keys stay bare
  ([ah-agent-record.md §6.0.5 LRK-AREQ9](../ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)).
- **`Esc` is always the agent's** while the agent runs, every press, so the
  agent's own `Esc` behaviour applies: interrupt a turn, close a dialog or a
  startup review, and Claude Code's and Codex's own double-`Esc` gestures.
  Agent Harbor shows no "press again" prompt. The viewer keeps `Esc` only to
  dismiss its own instruction overlay or end a search while one is open, and
  after the agent has exited, when `Esc` closes the viewer.
- **Leader `F10`** (`keys:close-session-to-dashboard`) closes the session: it
  stops the agent, ends the viewer and, inside the Agent Harbor tmux layout,
  switches to the dashboard.
- **Leader `F1`** (`keys:focus-dashboard`) switches to the dashboard inside the
  Agent Harbor tmux layout without stopping the agent.
- The viewer's scrolling (`PgUp`/`PgDn`), search, view switch (`F4`) and its
  other bindings ([TUI-Keyboard-Shortcuts.md](../TUI-Keyboard-Shortcuts.md))
  follow the leader too.
- **The mouse** reaches the agent when the agent tracks it (the wheel then
  scrolls Claude Code's own UI); otherwise it is the outer terminal's (tmux
  copy mode, the emulator's scrollback and selection).

When an agent leaves the alternate screen, the viewer redraws the main
screen the agent returns to, so a screen the agent showed only on the
alternate screen (agy's "You are currently not signed in" interstitial while
it signs in) does not stay above its session.

### One-shot launches fail fast

A **one-shot launch** takes one prompt, prints one answer and exits, with
nobody at the agent's terminal. A launch is one-shot when it has
`--non-interactive`, or when the arguments after `--` select the agent's own
one-shot mode (before any inner `--`):

| Agent             | One-shot arguments           |
| ----------------- | ---------------------------- |
| `ah codex`        | `exec` (or its alias `e`)    |
| `ah opencode`     | `run`                        |
| `ah claude`       | `-p`, `--print`              |
| `ah grok`         | `-p`, `--single`             |
| `ah muse`         | `exec`                       |
| `ah zcode`        | `-p`, `--prompt`, `--target` |
| `ah minimax-code` | `exec`                       |
| `ah agy`          | `-p`, `--print`, `--prompt`  |
| `ah amp`          | `-x`, `--execute`            |

A stdin that is not a terminal is not a signal either way: a wrapper commonly
gives `ah` a pseudo-terminal, and an interactive launch may be fed from a pipe
([Credentials-Management.md § Stored accounts with the host HOME](../Credentials-Management.md#stored-accounts-with-the-host-home)).

Nobody can answer a login prompt in a one-shot launch, so it must not wait at
one, and it must not be sent to a provider with a credential that cannot work.
It fails before or soon after the agent starts, with a message that names the
agent and says how to log in. No setting turns this on or off; an interactive
launch is never affected.

**Before the agent starts** (`ah agent start`, at the point every local
launch passes through, after a stored account has been chosen and projected;
a launch through the remote LLM proxy is not checked, since its credential is
the proxy's):

- **Codex** with no credential of its own against the real provider is
  refused: no usable `OPENAI_API_KEY`/`CODEX_API_KEY`, no `auth.json` login in
  the Codex home the launch reads, and no registry account. The message is:

  ```text
  codex: no login found (checked OPENAI_API_KEY/CODEX_API_KEY, $CODEX_HOME/auth.json or ~/.codex/auth.json, registry accounts); run `codex login` or `ah credentials add codex`
  ```

  Placeholder keys are not credentials.
  A launch pointed at an endpoint of the caller's own (`--llm-api`, a base URL
  other than `api.openai.com` or `chatgpt.com`) authenticates however that
  endpoint does and is not refused, nor is a hermetic test's capture scenario
  key (`AH_REQUEST_CAPTURE_CODEX_API_KEY`,
  [LLM-Request-Capture.md § Codex keeps its own authentication](../LLM-Request-Capture.md#codex-keeps-its-own-authentication)).

- **agy** with the host HOME is refused only when it definitively has no
  login: the OS keyring answers that it has no entry (service `gemini`,
  account `antigravity`), or there is no D-Bus session bus at all (no
  `DBUS_SESSION_BUS_ADDRESS` and no `$XDG_RUNTIME_DIR/bus`, so agy cannot
  reach a keyring either), **and** both token files are missing or invalid.
  A keyring that is locked, does not answer in time, or is disabled for Agent
  Harbor (`AH_DISABLE_KEYCHAIN_FALLBACK`) may still hold the login, so the
  launch starts and the output watch below covers it. A keyring entry is
  presence enough and is not read, so a keyring-only login is never refused.
  The message lists each location checked with its reason and ends "run
  `agy` once on this host and complete its browser sign-in". The check runs
  after account selection: a host-home launch given a stored agy account
  (explicit or chosen without a prompt) runs agy with the account's mirrored
  HOME, which is kept off the keyring, so it checks that HOME's two token
  files only
  ([Credentials-Management.md § Stored accounts with the host HOME](../Credentials-Management.md#stored-accounts-with-the-host-home)).
  The CLI stack's token file is the one in the data root agy's
  `--app_data_dir` selects (the last one: `$HOME/.gemini/<value>/antigravity-oauth-token`,
  cleaned lexically; without the flag `antigravity-cli`), since agy reads its
  login there. A launch with a stored
  account whose `--app_data_dir` names a data root the account is not placed
  in (anything but `antigravity-cli`, `antigravity` and `antigravity-ide`) is
  refused before agy starts: "agy: --app_data_dir=<root> makes agy read its
  login from that data root, where Agent Harbor does not place the stored agy
  account this launch uses (...); drop --app_data_dir or name one of those".
  A refused launch releases the account's projection at once.
  An isolated agy launch reads its managed home and is not checked here, nor
  is agy's own `--llm-api` backend.
- **OpenCode** with no provider credential is a valid setup: it uses the
  OpenCode Zen free models. The launch starts and first prints:

  ```text
  ah: warning: opencode has no provider credential (checked OPENCODE_AUTH_CONTENT, OpenCode's auth.json and the provider API-key variables); it will use OpenCode Zen free models over the network
  ```

  Provider settings in OpenCode's `opencode.json` are not inspected.

- **amp** is not checked before it starts. Where a logged-in Amp keeps its
  login is not established (Agent Harbor knows `AMP_API_KEY` and
  `secrets.json`; current builds may also use other files or the keyring),
  and a refusal based on a guess would stop a working login.

**While the agent runs** (the recorder, so for a recorded launch): the
recorder watches the agent's terminal output.

- **A login prompt.** When the agent prints its login prompt, the recorder
  stops the agent (`SIGTERM`, then `SIGKILL` after the usual grace) and the
  launch exits non-zero with "ah: <agent> has no login on this host; <how to
  log in>". Recognised: agy's "Please visit the URL to log in" (agy 1.3.5)
  and "Please visit the following URL to authorize" (seen from a newer agy on
  a fleet host), with the remedy "run `agy` once on this host and complete
  its browser sign-in"; amp's "No API key found. Starting login flow", its
  device URL `ampcode.com/auth/cli/device` and the
  `/user_management/authorize/device` path, with the remedy "run `amp login`
  on this host, or export AMP_API_KEY (an Amp access token)". The prompts are matched with terminal escapes
  removed and across reads. A `--no-record` launch has no recorder and is not
  watched.
- **Silence.** When a one-shot launch has printed nothing visible for 120 s
  (a fixed limit, not a setting), what happens depends on whether the
  agent's one-shot mode streams its output:
  - `opencode run` prints every part of its turn as the part completes (each
    tool call, each text part), so 120 s without a byte means no step
    completed. The recorder stops the agent (`SIGTERM`, then `SIGKILL`) and
    the launch exits non-zero with "ah: opencode printed nothing for 120 s
    in a one-shot launch; it was waiting on its model provider's first
    response (...). Agent Harbor stopped it. ..." The second fleet matrix
    measured opencode printing nothing until the caller's 300 s timeout.
  - Every other one-shot mode (`claude -p`, `codex exec`, `agy -p`, `amp -x`,
    `grok -p`) prints its answer only at the end of the turn, so a long turn
    is silent while it works. The recorder says so once on stderr (when no
    viewer owns the terminal) and in its log, and keeps the agent running.

  Silence is the only liveness signal used. Model traffic seen by request
  capture is not: capture is not on for every launch, and a single
  long-running model request shows no traffic either.

A one-shot launch's stdin is never a pipe nobody closes. `opencode run` reads
stdin to its end whenever it is not a terminal and appends it to the message,
so its adapter gives a non-interactive launch a closed stdin. On a direct
launch the agent's stdin is the recorder's pseudo-terminal, or with
`--no-record` the caller's own stdin.

A one-shot recorded launch whose own stdin is a pipe or a socket gives that
stdin to the agent itself, and still records the session. This serves a
caller that feeds the agent a stream of questions, such as a warm one-shot
session ([One-Shot-LLM-Calls.md](../One-Shot-LLM-Calls.md), Warm sessions),
which is one-shot by its arguments: the agent's one-shot mode reading a stream
of questions on its stdin. The operator, 2026-12-09 (relayed by voice-mgr):
"warm must be recorded". The agent's stdin is then the caller's pipe, not the
pseudo-terminal: an agent's one-shot mode may refuse a terminal on its stdin,
and a pseudo-terminal would also echo the input into the recording, apply line
editing, and turn the caller's end-of-file into a control character. Which
agents read a stream on stdin, and which refuse a terminal there, is recorded
per agent and version under [3rd-Party-Agents](../3rd-Party-Agents/). The
agent's output still goes through the pseudo-terminal, so the recording, the
viewer and the output watch are as on any launch
([the issue](../../issues/2026-12-09-a-recorded-launch-gives-the-agent-no-input-from-a-pipe.org)).

Nothing else is handed over. An interactive recorded launch keeps the
pseudo-terminal as its agent's input even when its own stdin is a pipe: the
viewer, `ah attach` and the WebUI terminal type into it. A launch with
`--non-interactive` keeps the stdin its adapter gives it, because its prompt
comes with the launch: closed, or the prompt itself for an agent whose
one-shot mode reads its prompt from stdin. A stdin that is a
terminal, `/dev/null` or a regular file is not a caller's stream. The handoff is on Unix, where the recorder passes the open
pipe to the process that starts the agent (`SCM_RIGHTS`, unix(7)); on other
platforms a recorded launch's agent keeps the pseudo-terminal as its input.
_Approved 2026-12-10 by ZK (pipe handoff for non-interactive recorded launches only)._
_Approved 2026-12-11 by ZK (stdin by capability; Claude Code measured records)._

### One-shot launches end after the answer

A one-shot launch takes exactly the turn its prompt starts. Nothing Agent
Harbor adds may start another turn or add text to the answer, which is the
caller's result:

- No `ah agent notifications` bootstrap
  ([Agent-Notification-Channel.md](../Agent-Notification-Channel.md)): the
  monitor runs under Claude Code's `Monitor` tool, and `claude -p` waits for
  that background watch and answers its expiry and its events with new
  turns. The second fleet matrix measured `claude -p` answering "hi" and then
  running 77 s of turns re-arming the monitor.
- No Active Proxy note appended to the agent's responses, and no TUI
  injection of queued events.
- The notification hook stays: it adds context to a tool call of the running
  turn and starts nothing.
- No terminal handling on a stdout that is not a terminal. What the headless
  recorder does to its copy of the agent's output is for a terminal,
  normally a tmux pane ([ah-agent-record.md § 7.2](../ah-agent-record.md),
  "Alternate screen in the headless mirror"): the emulated alternate-screen
  switches, and, once the agent has ended, the restore of the terminal's
  modes (leave the alternate screen, mouse tracking off, full scrolling
  region) and the re-dump of a full-screen agent's frames. On a pipe or a
  file these would be bytes in and after the answer, so there the caller
  gets the agent's bytes unchanged and nothing after them. Verified by
  `one_shot_launch_on_a_pipe_writes_only_the_agents_bytes`
  (`crates/ah-command-trace-e2e-tests/tests/host_home_credential_capture.rs`).

The live Anti-Halting Monitor still supervises the commands the agent runs;
its conclusions reach a one-shot launch only through the hook. This applies
to every one-shot launch as defined above, `--non-interactive` included.

### Claude print-mode completion

Claude launches using print mode (including prompted `--non-interactive`
launches) MUST preserve an explicit `CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS`
from launch configuration, or otherwise from the inherited environment.
When absent, the explicit launch environment MUST default to `3600000` ms
(one hour): six times Claude Code's current 600-second default, allowing
long builds while bounding runaway background work. Direct launchers have
no Agent Harbor session timeout. An operator can explicitly choose `0`
to wait indefinitely.

On a successful child exit, a detached run MUST inspect only the final
64 KiB of its captured log for Claude Code's
`Background tasks still running after …; terminating.` diagnostic. A match
MUST settle as failed and include the diagnostic in its report. Matching
strips all CSI terminal sequences and allows leading prefixes or indentation.
Unrelated `Error:` lines MUST NOT turn a successful child exit into failure.
On a failed child exit, the first recorded error remains the preferred
failure diagnosis, with the child error as fallback.

### Starting empty

`--non-interactive` with **no prompt** is a supported state and not an error
path: the session is live, has an id, has run no turn, and waits for
[`ah session prompt <id> "…"`](session.md#ah-session-listshowlogsprompt). It is
the shape a person already gets by launching the agent bare in a checkout, and
the shape an agent caller needs — because deciding the whole task up front is
the opposite of how an agent works. It wants a workspace first and a
conversation second.

Two consequences, both deliberate:

- **An empty start is an ACP launch.** The reverse channel `ah session prompt`
  is delivered over is the ACP session's, so the `--acp` flavour is selected for
  an agent that has one, and an agent with no ACP flavour is refused rather than
  launched into a live session nothing could drive. One consequence for
  `--role`: the effective agent of an ACP launch is the bridge, which has no
  system-prompt flag, so an empty start's role prompt always takes the
  `assembly` route and rides the first `ah session prompt` (see
  [Configuration.md](../Configuration.md) §"`[prompts]` Section").
- **`auto` differs for this one shape.** A _prompted_ direct launcher keeps the
  foreground under `auto`, because Agent Harbor launches agents by invoking
  these very commands inside an `IN_AGENT_SHELL` shell. An empty start may read
  that signal, because **every launch Agent Harbor makes carries work** — `ah
review` always passes `--prompt-file` — so `--non-interactive` with no prompt
  at all is never Agent Harbor launching an agent. It is a caller asking for a
  session to drive. So in an agent shell an empty start prints the session id
  and returns; outside one it holds the foreground, which is the interactive
  path a person gets. That is the _only_ decision the person-versus-agent split
  is, and it is taken as the `auto` parameter
  [Auto-Daemonization.md](../Auto-Daemonization.md) already makes each command
  supply.

A prompt counts as given when it is **named**, by argument or by
`--prompt-file`; whether the file can be read is a separate question, answered
where the prompt is used. So `ah review`, which gives every reviewer a
`--prompt-file`, is never on this path.

What is still refused, because each leaves nothing to wait in or no channel to
wait on: `--cloud` (the agent is a vendor's hosted product driven through
browser automation, so there is no local session to prompt), a Direct API base
URL (the launch creates a task on a _server_, whose contract rejects an empty
prompt), `--no-monitoring` (it is exactly what leaves the task-manager socket
unallocated, so nothing would register a prompt subscriber), and an agent with
no ACP flavour.

### Remote LLM proxy

With `[llm-proxy] url` configured, a direct launcher runs its agent through the
remote LLM proxy exactly as `ah agent start` does
([server.md § Remote LLM proxy](server.md), [Remote-LLM-Proxy.md](../Remote-LLM-Proxy.md)),
also with `--no-monitoring`. Because the launcher records the session, it
opens the proxy's capture session before the recorder starts: the recording's
`session_metadata.llm_proxy` names the proxy URL and that capture session
(never the device token), and the launched agent's requests are logged under
it on the proxy. A launch the proxy cannot serve fails before anything is
recorded or started.

What an operator sees of it, beyond the agent answering on the proxy's
account:

- **A server or proxy unreachable for a moment** does not fail the launch. A
  call to the Agent Harbor server or the proxy that fails while connecting
  (refused, reset, timed out, unreachable, or a failed name lookup) is
  repeated after 250 ms, 500 ms, 1 s and 2 s, at most 3.75 s for the whole
  launch. TLS failures and every answer of the server or the proxy are not
  repeated. When the budget is spent the launch fails with the usual
  diagnostic plus "(retried 4 times over 3.75 s as a transient connection
  failure)"
  ([Remote-LLM-Proxy-Launch.md § Transient connection failures](../Remote-LLM-Proxy-Launch.md#transient-connection-failures-decision-q103)).
- **Claude Code** on a subscription account the proxy holds (a claude.ai
  login or a setup token) runs as a subscription session: no "API Usage
  Billing" label, no notice that claude.ai connectors are disabled, and no
  "Do you want to use this API key?" question
  ([3rd-Party-Agents/Claude-Code.md](../3rd-Party-Agents/Claude-Code.md),
  decision Q99).
- **Codex** on a login the proxy holds runs in a session-scoped `CODEX_HOME`;
  the hooks the operator already trusted in their own Codex home stay
  trusted there, so Codex does not open its "Hooks need review" screen for
  them (an isolated launch's managed Codex home carries the same trust).
  Nothing is written to the operator's `config.toml`
  ([3rd-Party-Agents/Codex.md § Hook trust follows a relocated `CODEX_HOME`](../3rd-Party-Agents/Codex.md#hook-trust-follows-a-relocated-codex_home)).
- **OpenCode** runs a model of the provider of the account the proxy
  selected (`openai` for a held ChatGPT login, `xai` for SuperGrok), unless a
  model is chosen explicitly (`--model`, or `--model`/`-m` after `--`) or
  OpenCode's own choice is already on that provider. Nothing is written to
  OpenCode's configuration
  ([3rd-Party-Agents/OpenCode.md](../3rd-Party-Agents/OpenCode.md), decision
  Q106).

## 20a) Provisional Implemented Command Inventory

The following top-level command groups are implemented but remain provisional in this CLI spec until reviewed and accepted or replaced by a user-facing alternative:

- `ah open`: open Agent Harbor URLs in editor integrations.
- `ah editor`: editor integration helpers.
- `ah editor-mux`: editor integration multiplexer helpers.
- `ah messages`: channel message history for chat tools.
- `ah milestone`: milestone file management commands.
- `ah starting-points`: starting-point cache management commands.
- `ah voice`: voice pipeline debugging commands.
- `ah acp`: ACP access-point bridge/client plumbing, separate from the accepted `ah tui acp-client` entrypoint.

---

[← Back to CLI Overview](README.md)
