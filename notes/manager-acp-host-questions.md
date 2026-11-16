# The long-lived ACP agent host: questions for the operator

Raised 2026-11-16 by inbox5 while designing the host agent-upgrades chose (B) for
claude-code-acp and agy (`specs/Manager-Agent.md` § "The long-lived ACP agent
host"). Each has a recommendation; the build waits on Q1-Q3 only where noted.

## Q1. The forks are not tasks. Is that acceptable?

Under B a fork is an ACP session inside the server's agent process, not a task:
no session row, no recorder, no execution contract, not in the session list or
the Manager status's session view. Its decision reaches the scheduler as today,
and the reply text is all that is kept.

- (a) Accept it; log each fork (conversation, fork id, timings, token usage) in
  the server log and the Manager status. **Recommended**: the evaluations are
  internal, and Claude Code's forks already end as soon as they are read.
- (b) Write a synthetic session row per fork, with its turn as events, so the
  UI and audit see it like a fresh spawn's session.

Blocks: nothing; (a) is built unless you choose (b).

**Answered (the operator, 2026-11-16): neither.** "We should definitely be able
to show the manager session as a regular session (ACP or not, each session
produces AHR events, it just lacks native TUI recordings; it can be displayed
with our session viewer TUI and our session viewer WebUI, the task details
page). The manager forks can be expressed as regular forked sub-agents,
something that arises naturally in normal agentic sessions, for which we should
have suitable UI." Recorded in `specs/Manager-Agent.md` § "The long-lived ACP
agent host", "The Manager session and its forks are sessions"; the missing UI
is milestone M14.

## Q2. How does `manager.agent` name an ACP agent?

Today `manager.agent = "acp"` is refused at install ("names no ACP command").

- (a) A new key, `manager.acp-command` (**ENV** `AH_MANAGER_ACP_COMMAND`), e.g.
  `claude-code-acp` or `agy acp`, read only when `manager.agent` is `acp`.
  **Recommended.**
- (b) Take the command from the `default-agents` entry that names an ACP agent.

Blocks: the install of either agent (the host itself can be built and tested).

**Answered (agent-upgrades, 2026-11-16): (a).** `manager.acp-command` /
`AH_MANAGER_ACP_COMMAND`, read when `manager.agent` is `acp`, wired as
`manager.account` is; in `specs/Configuration.md` and `specs/Manager-Agent.md`.

## Q3. Who builds the proxy side, and when?

Two proxy pieces are needed and neither exists in production:

1. **Prefix normalization rule 4** (drop agy's fork notice) is test-only:
   `llm-api-proxy/src/manager_prefix_norm_poc.rs`, behind the
   `manager-feed-poc` feature no shipped binary enables. agy's decided mechanism
   includes it.
2. **One capture wrapper for a baseline and its forks.** The feed stage holds one
   role and one conversation per proxy (`ManagerFeedSpec`), set at launch. A
   long-lived claude-code-acp process sends its baseline's and its forks'
   requests through one wrapper, so the stage must answer feed turns for the
   baseline session id and observe the forks' requests by their own session ids.
   Not yet known: whether claude-code-acp's `session/fork` sessions send their
   own `X-Claude-Code-Session-Id` (B.2's mock can show it).

- **Recommended:** feed-stage3 builds both in llm-api-proxy after B.2-B.4, and
  inbox5 consumes them; until then the host is built and tested against the mocks
  with the test-only stage.

Blocks: production use of both agents.

**Answered (agent-upgrades, 2026-11-16).** proxy-acp-feed (on nixos-ci-bare-002)
builds both pieces: rule 4 in production, and one capture wrapper serving a
baseline and its forks by session id. The host is built against the mocks
meanwhile, and the interface is agreed through agent-upgrades.

## Q4. May the server launch the agent process outside task admission?

The host starts the agent under the capture wrapper itself, in the Manager's
fixed directory with no sandbox, as the Manager's fresh spawns run (`in_place`).
The credential projection for `--account` lives in ah-cli today
(`project_host_home_credentials`), which ah-rest-server cannot depend on.

- (a) The server runs `ah agent start` in a new long-lived ACP mode that hands it
  the agent's ACP stdio, reusing the launcher's account projection, capture
  wrapper and refusals. **Recommended**: one launch path, one set of checks.
- (b) Move the credential projection into a library both use, and have the
  server spawn the wrapper directly.

Blocks: the process start (the ACP side is built first, against the mocks).

**Answered (agent-upgrades, 2026-11-16): (a).** The server runs `ah agent start`
in a new long-lived ACP mode: one launch path, with its account projection,
capture wrapper and refusals. Recorded in `specs/Manager-Agent.md` § "The
long-lived ACP agent host", "Start".
