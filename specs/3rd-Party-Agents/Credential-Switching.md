# Agent Credential Switching

> **Status:** ✓ Measured — every pinned version of Claude Code, Codex, grok,
> agy, OpenCode, Amp, Cursor Agent, Gemini CLI and Goose, with the protocol of
> [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md)
> (2026-10-26). ✓ The requirement ACS-AREQ1 (stated by the operator on
> 2026-10-26) is approved, 2026-10-27, and amended by the operator on
> 2026-11-03 (§ ACS-AREQ1). ✓ M1′ approved by the operator,
> 2026-10-28 ([§ Decisions](#decisions), Q1). ◐ Partially implemented — the
> shim of [Credential-Switching-Shim.md](Credential-Switching-Shim.md):
> phase 1 (the strategy table below as data in
> `agent-credential-switching/strategy.toml`, the shim's writer and
> protocol, the remote proxy's switch coordinator with M1 for OpenCode and
> Goose), phase 2 for remote mode (the shim in the device relay
> `ah agent start` runs, its key and link) and M1′ for remote mode
> (2026-10-28: Claude Code and grok on a held login, on Linux) are
> implemented: a remote-mode Goose session on a held ChatGPT login is
> switched by M1, and remote-mode Claude Code and grok sessions on held
> logins by M1′ (checked with the real Claude Code 2.1.300 and grok 1.0.52);
> OpenCode stays substituted in remote mode because the launch hands it its
> login in `OPENCODE_AUTH_CONTENT` (Credential-Switching-Shim.md Q4); local
> mode, a switch without a pending request (Credential-Switching-Shim.md
> Q5), and the shim on macOS and Windows are deferred.
>
> Namespace `ACS` (agent credential switching): requirements `ACS-AREQn`,
> milestones `ACS-Mn`.

## The problem

A running agent session sometimes has to continue on another account: the
current one hit a usage limit, was revoked, or the fleet's account selection
([Remote-LLM-Proxy-Account-Selection.md](../Remote-LLM-Proxy-Account-Selection.md))
moved the session. The switch happens while a turn is pending, because the
limit is reported on the request that hit it, and Agent Harbor's anti-halting
keeps that turn open
([Fault-Injection-and-Credential-Switching.md](Fault-Injection-and-Credential-Switching.md)).

A switch must not break either of two things:

- **The session**: the pending turn, the conversation context, and where
  possible the provider's prompt cache. An agent that aborts the turn, asks
  the user to log in again, or exits has been broken.
- **The provider's token family**: subscription logins (Claude Code's
  claude.ai login, Codex's ChatGPT login, `grok login`, Amp's WorkOS login)
  rotate their refresh token on every refresh and treat a reused one as theft,
  revoking the whole family. A login performed in a second process can also
  revoke the first one (`codex login` revokes the previous login,
  [Credential-Switching-Measurement.md § Results](Credential-Switching-Measurement.md#results)).

Two families of solution exist. Either the **agent itself** presents the new
account's credential (it re-reads its login, performs a login, or is handed a
login through an interface it documents), or the **proxy substitutes** the
credential in the agent's requests. Substitution keeps every request the agent
sends, but the agent still describes the old account in them (the ChatGPT
account id header, Claude Code's `metadata.user_id`, grok's
`x-grok-user-id`), so the proxy has to rewrite the agent's identity to match
the new account. For a closed-source agent that is impersonating its wire
signature, which changes with each release (compare CLIProxyAPI, which does
exactly this: [CLIProxyAPI-Comparison.md](CLIProxyAPI-Comparison.md)).

## Authoritative Requirements

Stated by the operator on 2026-10-26. They change only by the operator's
decision
([Spec-Driven-Development.md § Authoritative Requirements vs. Design](../../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).

### ACS-AREQ1: The proxy touches an agent's auth headers only where that agent's version allows it

_Stated 2026-10-26; wording approved by the operator 2026-10-27. Amended by
the operator on 2026-11-03 (open-source agents, blessed versions, the
stop-and-resume fallback and the start-up credential), in the session that
answered UCP-Q1 and UCP-Q4 of
[Unified-Capture-Path.md](../Unified-Capture-Path.md#decisions); the wording
of rules 1 to 4 approved the same day. The paragraph after them records
the operator's decisions Q3 and Q5 of that day._

For every agent and version, Agent Harbor switches a session's account, and
gives a session its start-up credential, in the first of these ways that
applies:

1. **Through the agent.** Where measurements show that the agent itself can
   present the new account's credential mid-session with its auth headers
   intact (M1 to M4), the switch goes that way, and the proxy rewrites no
   field of the agent's own.
2. **Open-source agents, by source study.** For an open-source agent, the
   source of each version decides which is easier to build for that
   version: the agent-side way, or the proxy's intervention on its auth
   headers (M6). The agent's spec records the choice and the study behind it
   per version range.
3. **Closed-source agents, blessed versions only.** Where no agent-side way
   is demonstrated, the proxy intervenes on the agent's auth headers only
   for a version that is explicitly blessed for it after its wire signature
   has been captured and reviewed. Blessing is a decision recorded in the
   agent's spec per version, not a default.
4. **Every other version: stop and resume.** The session is stopped, and
   resumed by restarting the agent with the new account's start-up
   credentials.

An intervention under rules 2 and 3 replaces the credential, and the
account identity fields that must match it, in the requests of the version
it was chosen or blessed for. It never makes a request look like a
different client or a different version of the agent ("cloaking", as
CLIProxyAPI does it:
[CLIProxyAPI-Comparison.md § Which versions it trusts](CLIProxyAPI-Comparison.md#which-versions-it-trusts)),
unless the configuration opts into cloaking with a stated disclaimer (Q3).
A closed-source version is blessed by an agent, once its requests are
captured and an independent reviewer has confirmed their wire shape (Q5).

- _Rationale:_ an agent's wire signature (beta headers, body signatures,
  account identifiers, system prompt) changes with its releases and is not
  documented for closed-source agents, so a proxy that rewrites it for an
  unreviewed release breaks silently; the agent's own client presenting its
  own login does not. Open-source agents can be read instead of measured, so
  the cheaper path can be chosen with the same confidence. A restart costs
  the session's pending turn and possibly its prompt cache, but cannot
  misrepresent the agent. The operator, on cloaking: "different versions
  may have other detectable behavior signatures and Anthropic in particular
  has had hostile attitudes towards proxies in the past."
- _Observed:_ every row of [§ Selected strategy](#selected-strategy) names,
  for each version range, one of the four ways and its evidence:
  measurement records in `agent-credential-switching/` for rule 1, the
  source study for rule 2, the blessing with its captured requests for
  rule 3, or rule 4. `just check-agent-credential-switch-coverage` passes,
  so no pinned version lacks its row. A version with no row is switched by
  rule 4.

## Methods

Each method is a column of the capability matrix
([Credential-Switching-Measurement.md](Credential-Switching-Measurement.md));
the measured cells are in each agent's spec. The measurement uses fake
accounts against fake auth endpoints, so a method that needs a provider's real
login page is marked there with what an operator-run measurement needs.

| Method                                     | What happens                                                                                                                                                                                                                                                               | Prerequisites                                                                                                                 | Risks                                                                                                                                                                                                                                                                                                                         |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| M1 Native file + retryable error           | The shim rewrites the agent's native login file with the new account; the proxy answers the pending request with one retryable error unrelated to credentials (`529`/`503`); the agent's retry carries the new login                                                       | The agent re-reads its login file before a retry                                                                              | None beyond the rewrite; if the agent does not re-read, the retry carries the old account and the proxy has to substitute for that request                                                                                                                                                                                    |
| M1′ Native file + credential error         | As M1, but the error is `401`; the agent's credential recovery re-reads the file                                                                                                                                                                                           | The agent re-reads before it refreshes; the file already holds the new login when the `401` arrives                           | A `401` that arrives before the new file is in place makes Claude Code and grok refresh the old login, spending the old account's rotating refresh token (risk to its token family, unquantified without real accounts, Q1); another agent treats the `401` as fatal (Codex: "signed in to another account"; Gemini CLI, agy) |
| M2 Native file, next turn                  | The shim rewrites the file; the pending turn completes on the old account (substitution for that one request), and the session's next turn uses the new login                                                                                                              | The agent re-reads its login between turns                                                                                    | The pending turn is served by substitution                                                                                                                                                                                                                                                                                    |
| M3 Second-session login                    | The agent's own login (`claude auth login`, `codex login`, `grok login`, `cursor-agent login`, `amp login`, `opencode auth login`) runs in another process with the same home; then as M1 / M1′ / M2                                                                       | A login flow the fleet can complete without a person                                                                          | Needs the provider's browser or device approval for a real account; side effects: `codex login` revokes the previous login; Amp keeps both accounts and switches the active one                                                                                                                                               |
| M4 Programmatic login                      | An interface of the running session performs or receives the login: Codex `app-server` `account/login/start`, Claude Code's SDK control requests `claude_authenticate` / `claude_oauth_callback`, grok's external auth provider command, OpenCode's server `PUT /auth/:id` | The session runs behind that interface (Codex embedded through `app-server`, Claude Code through the SDK stream)              | Codex 0.162.1 aborts the pending turn when the login completes during it; grok's provider re-runs only on a `401`                                                                                                                                                                                                             |
| M5 The client's own UI                     | Typing the login command into the session's TUI while the turn is pending                                                                                                                                                                                                  | A login command in the TUI                                                                                                    | The UI is busy: Claude Code queues `/login` behind the turn; agy's `/logout` deletes the login and fails the turn; OpenCode's `/connect` completes but the turn is not retried. Never automated                                                                                                                               |
| M6 Proxy-side substitution (impersonation) | The proxy presents the new account's credential and rewrites the agent's account identity in the request                                                                                                                                                                   | The proxy knows the agent's identity fields for the version (`ah_credentials::provider_headers`, the held-login placeholders) | Breaks silently when a release changes the wire signature; allowed only where M1-M4 are ruled out (ACS-AREQ1)                                                                                                                                                                                                                 |

## Decision rules

Applied per agent and version range, to that range's records. The first rule
that matches selects the strategy; [§ Selected strategy](#selected-strategy)
is their result and is updated with the records.

1. **M1** if `native-file` with the agent's retryable status shows the new
   account on a retry, and the run shows no refresh grant for the old
   account and no revocation.
2. **M1′** if not, but `native-file` with `401` shows the new account on the
   first or second retry without a refresh grant or a revocation. It is the
   allowed alternative of ACS-AREQ1 for that agent: the error is a credential
   error, chosen because the agent's retry of a non-credential error keeps the
   old login.
3. **M2 + M6 for the pending request** if neither, but the next turn after a
   `native-file` rewrite (or an `M4` login in the interface the launch already
   uses) carries the new account.
4. **M6** otherwise, with the records that rule out rules 1-3 named in the
   agent's spec, and only where ACS-AREQ1 allows it: the version's source
   study chose it (open-source agents), or the version is blessed for it
   (closed-source agents). For any other version the switch stops the agent
   and resumes the session with the new account's start-up credentials.

Every substitution the coordinator performs today predates the amendment of
2026-11-03: none has its source study or blessing recorded yet (Q4).

M3 and M5 are never selected for automatic rotation: a real second-session
login needs the provider's browser or device approval, and both disturb the
session (M3 revokes Codex's previous login; M5 fails or queues the turn).
They are measured because they are what an operator does by hand, and because
a version that changes them changes what such an operator sees.

## Selected strategy

From the records of 2026-10-26
([Credential-Switching-Measurement.md § Results](Credential-Switching-Measurement.md#results);
version ranges are within the pinned window plus the versions installed on
the measuring host).

| Agent        | Versions measured (pinned window, plus the host's)              | In the pending turn | From the next turn                                       | Spec section                                          |
| ------------ | --------------------------------------------------------------- | ------------------- | -------------------------------------------------------- | ----------------------------------------------------- |
| OpenCode     | 1.18.12 – 1.18.34; 1.14.31, 1.19.0                              | M1 (`503`)          | M1                                                       | [OpenCode.md](OpenCode.md#credential-switching)       |
| Goose        | 1.46.0 – 1.52.0 (its ChatGPT login)                             | M1 (`503`)          | M1                                                       | [Goose.md](Goose.md#credential-switching)             |
| Claude Code  | 2.1.140 – 2.1.316                                               | M1′ (`401`)         | M2 (TUI and SDK sessions)                                | [Claude-Code.md](Claude-Code.md#credential-switching) |
| grok         | 1.0.44 – 1.0.46; 0.2.82, 1.0.52                                 | M1′ (`401`)         | M1′ (the next turn alone keeps the old login)            | [Grok-Build.md](Grok-Build.md#credential-switching)   |
| Codex CLI    | 0.137.0 – 0.159.3; 0.162.1                                      | M6                  | M4 where Codex is embedded through `app-server`, else M6 | [Codex.md](Codex.md#credential-switching)             |
| Gemini CLI   | 0.54.0 – 0.62.0; 0.40.1, 0.64.0                                 | M6                  | M6                                                       | [Gemini-CLI.md](Gemini-CLI.md#credential-switching)   |
| agy          | 1.1.10, 1.2.3; 1.3.5, 1.4.5, 1.4.7                              | M6                  | M6                                                       | [AntiGravity.md](AntiGravity.md#credential-switching) |
| Cursor Agent | 2026.09.10, 2026.09.28; 2026.10.14                              | M6                  | M6                                                       | [Cursor-CLI.md](Cursor-CLI.md#credential-switching)   |
| Amp          | 0.0.1785701947 – 0.0.1790820109; 0.0.1782120930, 0.0.1792022479 | M6                  | M6                                                       | [Amp.md](Amp.md#credential-switching)                 |

The table is also data: `agent-credential-switching/strategy.toml` holds
these rows as inclusive version ranges with the measured method of each
column, and the switch coordinator reads it
(`ah_credentials::switch_strategy`). A change of the selection changes that
file and this table together; `just check-agent-credential-switch-coverage`
fails when a pinned or recorded version lies in no row, or a row disagrees
with what the decision rules derive from the version's records. The rows
record the measured selection, M1′ included, and the coordinator applies it
(decision Q1, 2026-10-28). An M1′ row also names its `credential_status`,
the `401` the version was measured re-reading its login on; the table refuses
a credential status on any other row and a `401` as any row's retryable
status, and the gate fails when the row's credential status is not the one
the version's `401` records were faulted with. A Claude Code or grok version
outside the measured ranges is never answered with a `401`: whether it
re-reads its login on one is not known until it is measured. Like every
version no row covers, it is switched as
[`substitution`](#configuration-flags-acs-m2) decides: by substitution under
`unrestricted`, by stop and resume (rule 4) under `recorded`.

## Relation to the existing switching paths

- The proxy-side switching that is implemented today
  ([Remote-LLM-Proxy-Account-Selection.md](../Remote-LLM-Proxy-Account-Selection.md),
  [Credentials-Management.md § Runtime Credential Switching](../Credentials-Management.md#runtime-credential-switching))
  is M6. It stays the fallback for the agents and versions that rule 4 selects
  and for the pending request of rule 3.
- **When a `401` switches a session** (decision Q95,
  [Remote-LLM-Proxy-Account-Selection.md § Account health](../Remote-LLM-Proxy-Account-Selection.md#account-health)).
  "Revoked" in [§ The problem](#the-problem) means **unhealthy**: a
  provider `401` that persists for the window (default 3 minutes, at least
  two `401`s with no success between) or that Credential-Automation's
  account-page check confirms. Only then is the session moved, by whichever
  method its strategy selects, with the reason `account_unhealthy`. A single
  `401` moves nothing: the session keeps its account (and its prompt
  cache), and the proxy serves that one request by substitution on a
  permitted alternate (a _detour_, M6 for one request), so the agent never
  sees the transient fault. The `401` M1′ sends to an agent is the proxy's
  own and is never evidence about an account's health. The device's local
  LLM API proxy applies the same rule to its own switching
  ([§ Local mode](../Remote-LLM-Proxy-Account-Selection.md#local-mode)).
- **A limit met at start in local mode** (decision Q98) is not a switch of a
  running agent and needs none of the methods above: a one-shot launch whose
  agent exits after its first request was refused for a usage limit is made
  again on the next account
  ([Credentials-Management.md § A limit met at start](../Credentials-Management.md#a-limit-met-at-start)).
  It stays the local answer until local mode has the shim.
- The `apiKeyHelper` path for Claude Code was withdrawn on 2026-09-25
  ([Claude-Code.md § Credential switching](Claude-Code.md#credential-switching)); its
  2026-05-20 measurements are superseded because the helper made them measure
  the helper, not Claude Code.
- In remote mode the device's agent runs with a placeholder login
  ([Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md)).
  The shim then writes the new account's placeholder, never a real
  credential, and the proxy injects the account's real token for it
  ([Credential-Switching-Shim.md § Remote mode](Credential-Switching-Shim.md#remote-mode)).

## Documents

| Document                                                                   | Contents                                                                                                    |
| -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md) | The measurement protocol, the probe, the record format, the re-run on a pinned-version change, the results  |
| [Credential-Switching-Shim.md](Credential-Switching-Shim.md)               | ◐ The in-agent shim and its channel to the proxy (phases 1, 2 and M1′ implemented; local mode deferred)     |
| [CLIProxyAPI-Comparison.md](CLIProxyAPI-Comparison.md)                     | How CLIProxyAPI impersonates and rotates each agent, compared with this design                              |
| [Credential-Substitution-Review.md](Credential-Substitution-Review.md)     | ACS-M1: every place the proxies change an agent's credential or identity, against ACS-AREQ1 and CLIProxyAPI |
| Each agent's `Credential switching` section                                | Measured results per version range, method by method, and the strategy selected for each range              |

## Milestones

From the operator's decision Q4 (2026-11-03).

- **ACS-M1: Review.** Every substitution the proxy performs today (Q4's
  list), and the start-up credential of every agent
  ([Unified-Capture-Path.md](../Unified-Capture-Path.md#decisions) UCP-Q4),
  checked against the amended ACS-AREQ1 and compared with how CLIProxyAPI
  handles the same agent
  ([CLIProxyAPI-Comparison.md](CLIProxyAPI-Comparison.md)). The result is,
  per agent and version range, the rule of ACS-AREQ1 that applies and what
  is missing for it: a source study, a blessing, or stop and resume.
  ✓ Done 2026-11-03:
  [Credential-Substitution-Review.md](Credential-Substitution-Review.md).
- **ACS-M2: Flags.** What the proxy does today, put behind configuration flags:
  agent-side switching, substitution under a source study or a blessing,
  cloaking (off by default, with its disclaimer, Q3), and stop and resume.
  ✓ Done: the remote proxy host's part (`ac993d8e0f`, 2026-11-05) and the
  device's part (2026-11-06, § Configuration flags (ACS-M2)).
- **ACS-M3: The gaps.** Whatever ACS-M1 finds missing, so that every
  combination the flags allow works: the source studies, the blessings
  (Q5), the account identity fields a substitution rewrites with the
  credential (Claude Code's `metadata.user_id`, which today keeps the
  account the session started on: review Finding 2), stop and resume, and
  the cloaking opt-in (with its host default and
  per-account override, Q8). When stop and resume works, the default of
  `substitution` becomes `recorded` (Q7). ☐ The designs of stop and resume
  and of the per-account cloaking override are proposed (§ Stop and resume
  (ACS-M3, proposed), § Cloaking per host and per account (ACS-M3,
  proposed)) and await the operator's approval; no ACS-M3 code before it.
- **ACS-M4: The matrix under test.** Each agent's rows in
  `agent-credential-switching/strategy.toml` carry their rule and evidence,
  and `just check-agent-credential-switch-coverage` fails for a version
  with neither.

### Handoff (2026-11-06)

For the session that continues ACS after the one that wrote ACS-M1 and the
remote part of ACS-M2.

**Done.**

- ACS-M1: [Credential-Substitution-Review.md](Credential-Substitution-Review.md)
  (`7626401ae8`).
- ACS-M2, remote proxy host (`ac993d8e0f`): `[credentials.interventions]`
  `substitution`, `borrowed-logins`, `answer-auth` (§ Configuration flags
  (ACS-M2)); the `intervention` field of
  `agent-credential-switching/strategy.toml` (`kind` source-study or
  blessing, `record`), recorded on no row yet. Tests:
  `crates/llm-api-proxy/tests/remote_interventions.rs`, and unit tests in
  `ah_credentials::switch_strategy`, `remote::switch_coordinator` and
  `remote::selection`.
- The operator's decisions Q6, Q7 and Q8 (`34bc6c0076`, § Decisions).
- The nested-shim fix that the session's tests needed (`0d108c7e86`,
  stackable-hooks; issue
  `issues/2026-11-02-a-second-command-trace-shim-preloaded-under-an-agent-harbor-session-overflows-the-stack-so-mitm-tests-run-from-a-session-fail.org`,
  closed 2026-11-09 and removed, in git history).
  The operator decided there (2026-11-05) that a nested launch reuses the
  command-trace shim already loaded instead of adding a second copy; built
  first for `ah tui acp-client` (`59900c94a6`), then for every launcher
  through one shared lookup (`shim_artifact::loaded_in_process`;
  `specs/Command-Execution-Tracing.md`, "Several copies of the shim"), which
  closed the issue.

**Next, in order.**

1. ~~ACS-M2, the device's part~~ — done 2026-11-06 (§ Configuration flags
   (ACS-M2)): header forwarding (Q6, row 10), cloaking behind the opt-in
   (row 9), and both cloaking keys in
   `ah_config_types::policy_floor::SecurityCriticalKey`.
2. ACS-M3 (source studies, blessings, stop and resume, the cloaking opt-in's
   host default and per-account override, then the `recorded` default).
   The stop-and-resume and per-account cloaking designs are proposed
   (2026-11-06, P1 to P8 and C1 to C5) and wait for the operator.
3. ACS-M4.

Each milestone: a failing test first, an independent adversarial reviewer,
then a push to `agents`.

**Open tests and their issues.**

- `llm-api-proxy::remote_claude claude_api_keys_and_setup_tokens_are_presented_without_custody`
  and `llm-api-proxy::remote_cursor an_unrouted_exchange_is_refused_by_the_outbound_guard`
  fail on `agents` with or without ACS-M2:
  `issues/2026-11-02-two-remote-proxy-tests-fail-on-agents-for-reasons-older-than-q111.org`.
- `llm-api-proxy::codex_overload_absorption`, run from inside an `ah`
  session: ✓ 25 of 25 passed on 2026-11-06 in a 16 GB-capped unit with the
  session's preload (recorded in the nested-shim issue above). Keep running
  it only in a memory-capped unit: before `0d108c7e86` it exhausted the
  host's memory twice.
- `ah-command-trace-e2e-tests::transparent_capture_ahr amp_launch_reports_capture_capability_truthfully`
  failed once in a full run of that package on 2026-11-03 (claim `true`,
  zero captured requests). Baseline on plain `origin/agents` (`99d38376bb`,
  2026-11-06, with `just test-rust-package`, which builds `fake_agent_cli`):
  it passed three focused runs and one full package run, so it does not
  fail on `agents`. The full run found a sibling test,
  `capture_wrapper_unavailable_records_degraded_capability`, failing from
  inside a session because the launch inherits the session's `AH_BIN`
  (`issues/2026-11-06-transparent-capture-tests-inherit-an-enclosing-sessions-ah-bin-so-the-ah-under-test-hands-its-launch-to-the-installed-one.org`).
  The 2026-11-03 amp failure had another cause, the test's stale assertion
  after G6, resolved by `2954ecaa50`.

**On xps-nixos**, run builds and tests in memory-capped `systemd-run`
units with `CARGO_BUILD_JOBS=4` (infra `docs/dossiers/xps-nixos.md`
§ 3.4).

## Configuration flags (ACS-M2)

_Serves: ACS-AREQ1, decisions Q3 and Q4. Design for ACS-M2; the rows are
those of [Credential-Substitution-Review.md](Credential-Substitution-Review.md#inventory)._

```toml
[credentials.interventions]
substitution = "unrestricted"      # unrestricted (default until ACS-M3) | recorded
borrowed-logins = true             # OpenCode and Goose on held Codex and grok logins
answer-auth = true                 # answer the agent's auth requests for held and served logins
cloaking = "off"                   # off (default) | on
cloaking-risk-acknowledged = false # must be true for cloaking = "on" to take effect
```

- **`substitution`** (the remote proxy host and the device's base-URL
  proxy; review rows 1, 7, 8 and the switch of row 10, Q6).
  `unrestricted` is today's behaviour (Q4). With `recorded`, a proxy
  substitutes only for an agent version whose row in
  `agent-credential-switching/strategy.toml` records an
  `intervention` (`kind = "source-study"` for an open-source agent,
  `"blessing"` for a closed-source one, with `record`, the path of the study
  or of the captured requests and their review, Q5). On the remote proxy
  host the version is the one the session's credential shim reported; on
  the device it is the version the launch resolved. A session with no known
  version counts as unrecorded. Where substitution is not
  allowed, a switch is not made by substitution: the pending request gets
  the provider's own answer, and the session keeps its account until rule 4
  (stop and resume, ACS-M3) can move it. The shim reports the version only
  after the agent started, so the capture session is still issued (and its
  account counts toward the cap); each request whose credential needs
  substitution is then refused with `403`
  `remote_proxy_intervention_not_recorded`, naming the agent and version.
- **`borrowed-logins`** (remote proxy host; row 3). `false` stops OpenCode
  and Goose sessions from being served by held Codex and grok logins
  (decisions Q39, Q57); they are served by their own agent's accounts only.
  A session naming one is refused with `remote_proxy_borrowed_login_disabled`.
- **`answer-auth`** (remote proxy host; rows 4, 5). `false` turns off the
  proxy's answers to the agent's own auth requests (refresh grants,
  token-info, OIDC discovery and JWKS, Cursor's key exchange). Accounts that
  need them (held logins, Google logins, Cursor) are then not served:
  `remote_proxy_auth_answers_disabled`, and the proxy's auth hosts answer
  discovery and JWKS requests with the same refusal. M1′'s `401` (row 6) is not covered:
  it is the approved Q1.
- **`cloaking`** (the device; row 9, the local base-URL proxy). Off by
  default. `on` takes effect only with `cloaking-risk-acknowledged = true`,
  and `ah` then prints the disclaimer once per launch: a provider can tell
  an impersonated client by behaviour other than its headers, cloaked
  requests may be refused or the account restricted, and the operator
  accepts that risk for the accounts the session uses. Off, a session whose
  credential is a Claude or ChatGPT subscription login is refused before the
  agent starts (`llm_proxy_cloaking_disabled`), because the base-URL proxy
  cannot send that login without cloaking. Both keys are honoured only from
  trusted configuration layers (user, system, DB), never from a
  repository's `.agents/config.toml`, like the other security-critical
  credential keys ([Configuration.md](../Configuration.md)).

  How it is applied. Both keys are security-critical keys of the policy
  floor: `cloaking` is a ladder `on` < `off` and `cloaking-risk-acknowledged`
  a boolean whose safe value is `false`, each with its safe value as its
  default, so a repository's or workspace's value can only turn cloaking
  off. The invoking user's own input (the `AH_*` environment layer) is
  trusted for the user's own session, as for every security-critical key.
  Under a third-party grant the accounts are not the invoking user's: both
  keys are pinned to their safe values, and a request for either from any
  layer refuses the launch with `third_party_cloaking_forbidden`. A
  subscription login is one whose credential the launch reads as
  `OAuthSubscription`. The disclaimer is printed only by a launch that
  cloaks, so a launch whose credential is an API key prints none, whatever
  the configuration says. `ah` asks the proxy for the permission per
  provider (`cloaking: true` in the provider's `/prepare-session`
  definition, absent by default), and the proxy refuses a subscription
  request of a provider without it with `403` `llm_proxy_cloaking_disabled`
  before anything is sent. That check guards against a client that does
  not ask for the permission; it is not an authorization, since
  `/prepare-session` takes the field from whoever prepares the session.

- **Forwarding the agent's headers** (the device; row 10, decision Q6). The
  base-URL proxy forwards the headers of the agent's request to the
  provider, and replaces only the credential: it drops the agent's
  `authorization`, `x-api-key`, `api-key`, `x-goog-api-key` (the agent's
  key is the session key), the account it claims (`chatgpt-account-id`,
  `openai-organization`, `openai-project`), its `cookie`, and the proxy's
  own control headers (`x-ah-*`, `x-scenario-*`, which the proxy also
  strips from every request it receives, so only the proxy sets them),
  then sets the provider's configured headers and the account's credential
  over them, a same-named agent header giving way, so each credential
  header is sent once and with the account's value (before ACS-M2 the
  proxy sent the configured credential header twice). It never forwards
  the connection's own headers (`host`, `connection`, `keep-alive`,
  `proxy-*`, `te`, `trailer`, `transfer-encoding`, `upgrade`, `expect`,
  `sec-websocket-*`), the body's framing (`content-length`,
  `content-type` and `content-encoding`: the proxy sends the body it
  parsed, uncompressed, with its own) or `accept-encoding`, which would
  stop the proxy's HTTP client decoding the answer. Headers are forwarded
  only where the request is the agent's own: the agent's wire format is
  the provider's (Anthropic to Anthropic, OpenAI Chat Completions or
  Responses to an OpenAI-format provider), on the HTTP Messages, Chat
  Completions and Responses routes. The routes whose request is not the
  agent's HTTP request (Gemini's `generateContent` and Cursor's run
  stream, which translate it, and the Responses WebSocket, whose headers
  are its handshake's) read only the few headers they always read (the
  session key, `user-agent`, `anthropic-version` and the conversation
  identity headers), so of the agent's own headers only those reach the
  provider there. A credential switch re-sends the same headers with the
  alternate's credential. The subscription path (row 9) sends its own
  forged identity instead and forwards nothing of the agent's. A request
  routed to a local inference backend keeps the session key it has always
  carried there, and drops the same claims, control and connection
  headers.

The remote proxy host reads the three keys at every capture session and
every request (cached by the file's modification time and length), so an
edit applies to tunnels already open. A file it cannot read or parse, or a
table that does not parse, is read as the strictest setting (`recorded`, no
borrowed logins, no auth answers).

✓ Implemented 2026-11-03 for the remote proxy host (`substitution`,
`borrowed-logins`, `answer-auth`; `crates/llm-api-proxy/tests/remote_interventions.rs`).

✓ Implemented 2026-11-06 for the device: the base-URL proxy forwards the
agent's headers and replaces only the credential (row 10, decision Q6), its
forged identities (row 9) run only under `cloaking = "on"` with the
acknowledgement, and both cloaking keys are honoured from trusted layers
only (`crates/llm-api-proxy/tests/local_base_url_interventions.rs`,
`crates/ah-cli/tests/acs_m2_base_url_cloaking.rs`). Rows 2, 6, 11 and 12
get no flag (see the review's § What ACS-M2 puts behind flags). The
default of `substitution` flips to `recorded` with ACS-M3 (Q7).

## Stop and resume (ACS-M3, proposed)

> **Status:** ☐ Proposed 2026-11-06, awaiting the operator's approval. Not
> implemented. Serves ACS-AREQ1 rule 4 and decision Q7. The choices that
> need a decision are P1 to P8 below; each names the options it rejects.

Rule 4 of ACS-AREQ1 moves a session to another account by restarting its
agent with the new account's start-up credential, so the proxy never
rewrites a header the agent's version has no study or blessing for. It is
the same restart Agent Harbor already specifies for agent upgrades
([Live-Upgrades.md § Stop and resume](../Live-Upgrades.md#stop-and-resume)),
with the account changed instead of the executable.

**P1: one restart mechanism.** A credential restart is a runner
replacement of Live-Upgrades.md, with `reason: "credential_switch"`, the
same executable as `from` and `to`, and the new account in the hand-off
file's account selection. It inherits that section's prepare, fence, stop,
hand-over, resume, confirmation, rollback and event numbering, the restart
capture and the resume summary (LU-AREQ9), and the per-agent
`## Live-upgrade declaration` (`resume`, `quit`, `resume_behavior`). The
session keeps its id, row, recording and hub identity.
_Rejected:_ a separate credential-restart path (two implementations of
the same hand-over to keep in step); killing the agent and starting a new
session seeded with the transcript (loses the native session and its
state, and the session's identity).

**P2: when rule 4 applies.** The switch coordinator (remote) or the
device's LLM proxy (local) decides a switch exactly as today: the RAR5
wait-out first (`wait-out-session-limit-up-to`), then the strategy row. A
switch is made by stop and resume when the switch is needed and the row
selects no agent-side method (M1, M1′, M2 or M4) that applies to this
session, and substitution is not allowed: `substitution = "recorded"` and
the version records no intervention, or the session has no known version
(no shim). The reasons are those of every switch the coordinator makes,
an account that left the pool or is no longer active among them
([Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](../Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets),
decision Q118).
_Rejected:_ restarting whenever a switch is needed (an agent-side method
keeps the turn and the prompt cache, and a recorded substitution is
allowed by rule 2 or 3); falling back to substitution when a restart is
not possible (that is what rule 4 exists to rule out).

**P3: the pending turn is interrupted, not waited out.** The request that
met the limit cannot complete on the old account, so the turn never
reaches a safe checkpoint (LU-AREQ8). The restart therefore takes the
`--now` path of Live-Upgrades.md: the proxy holds the pending request (as
the anti-halting hold does), the runner interrupts the turn with the
declaration's interrupt, then quits and resumes. The resume summary tells
the agent that its account was switched, that its last request did not
complete, and to continue the task; where the declaration's
`resume_behavior` says the agent continues an interrupted turn by itself,
the summary says only the first. The new account's prompt cache starts
cold; that is the cost ACS-AREQ1 accepts for rule 4.
_Rejected:_ waiting for a checkpoint (never comes); answering the pending
request with the provider's limit error and restarting at the next
checkpoint (the agent may give up the task on that error, and a 5-hour
or weekly limit leaves the session stuck until then); serving the
pending request by substitution and restarting afterwards (rule 4
forbids exactly that substitution).

**P4: the start-up credential is the one a new launch would get.** The new
runner is given the new account exactly as a new session of the same
agent and version would be: what UCP-Q4 decides per agent and version
([Unified-Capture-Path.md § UCP-Q4](../Unified-Capture-Path.md#ucp-q4-what-does-a-remote-mode-session-start-with-decided)),
a real login, a projected native file or an environment credential, or in
remote mode the new account's placeholder. Where that start-up credential
itself needs a substitution that `recorded` does not allow (a placeholder
login of an unrecorded version, review row 1), no launch of that version
can be served on that account at all: the coordinator does not pick such
an account for the session (it is not a permitted alternate for it), and
if none is left the session waits as P6 says.
_Rejected:_ resuming on the old start-up credential and substituting from
then on (rule 4 again); writing the new login into the running agent's
files before the restart (that is M1/M2, which the row ruled out).

**P5: the proxy asks, the runner restarts.** The proxy that decides the
switch sends the session's runner `CredentialRestart { session_id,
to_account, reason, request_id }` and holds the pending request until the
runner answers. In remote mode the message travels over the credential
shim's link to the device relay the runner hosts
([Credential-Switching-Shim.md § Remote mode](Credential-Switching-Shim.md#remote-mode));
in local mode the device's proxy reaches the runner through the daemon,
by the session binding it already holds (`SessionAccountBinding.session_id`).
The runner answers `accepted` (and restarts), or `refused { reason }`
(no resume declaration for the version, a restart already running, the
runner is not the session's). On a refusal the proxy answers the pending
request with the provider's own answer and the session keeps its account
(P6). No answer within 10 s is not a refusal: the proxy answers the
pending request the same way, but the outcome is unknown, and the switch
stays open under its `request_id` until the runner replacement's own
outcome settles it (the hand-off file carries the `request_id`): the
resume confirmed (`session.upgrade.completed`), the replacement failed or
was rolled back (`session.upgrade.failed`), or no replacement of that
`request_id` started within Live-Upgrades.md's stop and resume budgets.
The proxy reads that outcome from the session's events, never from the
missing answer, and starts no other switch of the session while one is
open. The new binding is recorded with
`SessionAccountSwitched(reason, method = "stop_and_resume")` when the
resume is confirmed, not before.
_Rejected:_ the proxy killing the agent itself (it holds none of what the
new runner must inherit, Live-Upgrades.md § Stop and resume); the
daemon deciding switches (the proxy is where limits and health are seen).

**P6: when a restart is not possible, the session waits.** An agent
version without a resume declaration (Amp today), a refused or failed
restart, or no admissible account leaves the session `Dormant`, as RAR5
parks a session whose policy permits no alternate, with one of three
reasons, each with what wakes it:

- `limit_reset`: its account is limited with a known reset time and may
  still serve the session. It is resumed on that account at the reset.
- `no_permitted_account`: its account may no longer serve it (removed from
  the pool, not active, unhealthy, or excluded by the session's policy),
  or its limit has no known reset time. It is woken when an account
  becomes admissible for the session (added, re-activated, healthy again
  or reset) and is moved to it as P2 says.
- `restart_failed`: the restart was refused, failed or rolled back. It
  needs an operator.

The event names the reason and why the restart was not made.
_Rejected:_ substitution as the fallback (rule 4); ending the session
(the work so far is kept by waiting).

**P7: rollback and limits.** If the resume is not confirmed within the
Live-Upgrades budget, the old runner's rollback restores the runner's
state. It resumes the agent on the old account's start-up credential only
when that account may still serve the session, checked again at the
rollback (in the pool, active, and permitted by the session's policy);
otherwise it leaves the agent stopped. The session then waits as P6. A session
is restarted for credentials at most once per 10 minutes and three times
per hour; past that it waits as P6, so two refusing accounts cannot make
it restart in a loop. Both numbers are configuration
(`[credentials.switching] restart-min-interval`, `restart-max-per-hour`).
_Rejected:_ no limit (a loop between two exhausted accounts); retrying
the rollback on a third account automatically (the rollback is the
signal that something other than the account is wrong).

**P8: Q7's default flip.** `substitution` changes its default to
`recorded` in the same change that makes stop and resume work for every
agent with a resume declaration, and that change lists the versions that
then wait (P6) instead of being switched.
_Rejected:_ flipping per agent as each gets its restart (two defaults to
explain for a while, for no gain the list does not already give).

## Cloaking per host and per account (ACS-M3, proposed)

> **Status:** ☐ Proposed 2026-11-06, awaiting the operator's approval. Not
> implemented. Serves decisions Q3 and Q8: a host default with a
> per-account override, either way. The choices are C1 to C5.

**C1: the host default is the ACS-M2 table.** `[credentials.interventions]
cloaking` and `cloaking-risk-acknowledged`, as implemented, are the
default for every account the device serves.

**C2: the override is its own table, keyed like `allowed-accounts`.**

```toml
[credentials.interventions.accounts."claude:work"]
cloaking = "off"                   # this account never cloaks, whatever the host says

[credentials.interventions.accounts.personal]
cloaking = "on"
cloaking-risk-acknowledged = true  # this account cloaks on a host whose default is off
```

The key is an account token of the RAR grammar: `<agent>:<label>` for one
agent's account, or a bare `<label>` for that label under every agent.
For each account the most specific table that sets a key wins (qualified,
then bare, then the host table), key by key, so an account's override of
`cloaking` alone keeps the host's acknowledgement.
_Rejected:_ the `[credentials.account-policy.<account>]` table (its
invariant is that it only ever narrows what an account may do,
Fleet-Account-Repo-Policy.md; an override that turns cloaking on would
break it); a field in the account registry (`accounts.toml`, which `ah
credentials` writes as data, is not a configuration layer and has no
policy floor or provenance).

**C3: one rule per account.** An account cloaks when its effective
`cloaking` is `on` and its effective `cloaking-risk-acknowledged` is
`true`. The account keys are security-critical keys of the policy floor
like the host's (`credentials.interventions.accounts.*.cloaking` and
`…cloaking-risk-acknowledged`, ladder and safe-boolean, safe default,
pinned off under a third-party grant), so a repository can turn an
account's cloaking off and never on.
_Rejected:_ requiring the acknowledgement in the same table as the `on`
(an operator who acknowledged the risk once for the host would have to
repeat it per account); letting an account's `on` take effect without any
acknowledgement (Q3 asks for the disclaimer to be accepted).

**C4: the decision is made per account, at launch, for every account the
session may use.** `ah` resolves the rule for the primary account and for
every permitted alternate, and sends the proxy the set of accounts that
may cloak (`cloaking_accounts` on the provider definition and on its
dynamic credential source, replacing ACS-M2's single `cloaking` flag).
The launch is refused (`llm_proxy_cloaking_disabled`) only when the
primary account needs cloaking and may not; an alternate that would need
it and may not is not a switch candidate for the session. An account
added to the registry mid-session is not in the set and is not used for
a subscription request. The disclaimer names the accounts that may cloak.
_Rejected:_ the proxy reading the configuration itself (it would need the
layer stack and the floor, which live in `ah`); deciding only for the
primary (a switch could then cloak an account that opted out).

**C5: where cloaking applies stays as in ACS-M2.** Only the device's
base-URL proxy cloaks (review row 9). Nothing in the remote proxy cloaks,
so the account override has no effect there; this design adds no
cloaking anywhere else.

## Decisions

- **Q1: the `401` of M1′ — approved.** _Decided by the operator on
  2026-10-28: "Approve M1′"._ The proxy may answer the pending request with
  a `401` (M1′) for Claude Code and grok, only after the shim's `switched`
  acknowledgement.

  The question, as it was put: ACS-AREQ1's design answers the pending
  request with a retryable error unrelated to credentials. Claude Code and
  grok keep their old login through every such retry (65 Claude Code
  versions, every grok version) but re-read it on a `401`. Rule 2 selects
  the `401` for them as their allowed alternative; the alternative was M6
  for the pending turn and, for Claude Code, M2 from the next turn.

  The risk the approval accepts is to the old account's token family. With
  the file unchanged, a `401` makes both agents refresh the old login: the
  UI-login runs, which leave the file as it was, show a refresh grant for
  account A (two of them per Claude Code run). Where the proxy holds the
  login and intercepts the agent's auth host
  ([Remote-LLM-Proxy-Held-Logins.md](../Remote-LLM-Proxy-Held-Logins.md)),
  the proxy answers that refresh and the provider never sees it. Where the
  agent holds the real login (a local launch without a held login), every
  subscription login named in [§ The problem](#the-problem) rotates its
  refresh token on use, so the refresh spends the old account's refresh
  token from inside the agent; if another holder still has that token and
  uses it later, the provider sees a reuse and may revoke the family. The
  `401` is therefore sent only after the shim's `switched` acknowledgement,
  which comes after the new file is in place
  ([Credential-Switching-Shim.md § Sequence](Credential-Switching-Shim.md#sequence)).
  With fake auth endpoints, no run whose file already held the new login
  showed a refresh grant. What is **not known** without real test accounts
  ([Credential-Switching-Measurement.md § What needs a real test account](Credential-Switching-Measurement.md#what-needs-a-real-test-account)):
  whether a real provider ever answers that path with a refresh or a
  revocation, whether its reuse detection then revokes the family, and how
  often a write and a `401` race in production. The probability of losing a
  token family through M1′ is unquantified; the approval accepts that risk,
  bounded by the acknowledgement rule.

  How it is applied (2026-10-28,
  [Credential-Switching-Shim.md § Implementation](Credential-Switching-Shim.md#m1-implemented-2026-10-28-remote-mode)):
  remote mode only, where the device holds a placeholder login and the proxy
  answers the agent's own refresh, so a refresh the `401` might cause never
  reaches the provider; on Linux only (the shim's placement on macOS and
  Windows is its open Q2, and on macOS Claude Code reads its Keychain item
  before the file); for the measured version ranges only. Without the
  acknowledgement (a refusal, a failed channel, the deadline) the request is
  substituted and no `401` is sent. The `401` is the proxy's own answer and
  never counts toward an account's health (decision Q95 of
  [Remote-LLM-Proxy-Account-Selection.md](../Remote-LLM-Proxy-Account-Selection.md#account-health)).
  The body is the credential error each agent was measured re-reading its
  login on (Claude Code: Anthropic's `authentication_error` "OAuth token has
  expired."; grok: `token_expired`), as the probe faulted with it.

- **Q3: cloaking — an opt-in with a disclaimer.** _Decided by the operator
  on 2026-11-03._ Cloaking (making an agent's requests look like another
  client or another version) is off by default. The configuration can turn
  it on, and doing so states a disclaimer: a provider can tell an
  impersonated client by behaviour other than its headers, and the
  operator noted that "Anthropic in particular has had hostile attitudes
  towards proxies in the past". The opt-in's scope is Q8: a host default
  with a per-account override.

- **Q4: the substitution that predates the amendment.** _Decided by the
  operator on 2026-11-03:_ "The current implementation has to be reviewed
  against the new requirements and compared to CLIProxyAPI which is widely
  used and thus known to work to some extent, then slotted behind the right
  configuration flags and then the remaining gaps must be filled to support
  the full matrix of configuration possibilities." The places it applies
  to: the M6 rows of Codex and Gemini CLI (open source) and of agy, Cursor
  Agent and Amp (closed source); OpenCode in remote mode
  ([Credential-Switching-Shim.md](Credential-Switching-Shim.md) Q4; open
  source); a Claude Code or grok version outside the measured ranges, and an
  M1′ switch whose acknowledgement does not arrive (closed source). The
  work is ACS-M1 to ACS-M4. Until ACS-M2 puts it behind its flags, the
  substitution runs as it does today.

- **Q5: who blesses a closed-source version — an agent, after review.**
  _Decided by the operator on 2026-11-03._ An agent may bless a version
  once that version's requests are captured and an independent reviewer has
  confirmed their wire shape. The blessing, with the captured requests and
  the review, is recorded in the agent's spec per version range.

- **Q6: the local base-URL proxy keeps working and forwards the agent's
  headers.** _Decided by the operator on 2026-11-05._ The base-URL proxy
  (`--llm-api-proxy-url` outside remote mode) today sends a request it built
  itself, with the key, `Content-Type` and its configured headers only, so
  no agent header reaches the provider
  ([Credential-Substitution-Review.md](Credential-Substitution-Review.md)
  row 10). It is kept, and changed to forward the agent's own headers and
  replace only the credential: substitution, allowed under ACS-AREQ1 rules
  2 and 3 like the remote proxy's. Its forged identities
  (`claude-cli/2.1.2`, `codex_cli_rs/1.2.3`, the rewritten tool names; row 9) are cloaking and run only under the opt-in (Q3, Q8). The routing policy
  of
  [AHR-Event-Fusion.md](../AHR-Event-Fusion.md#provider-routing-policy-normative-connect-redirect--ca-injection-never-base-url-override)
  still governs how capture reaches an agent's traffic; the base-URL proxy
  stays the explicit `--llm-api-proxy-url` choice outside it. Work: ACS-M2
  (the device's part).

- **Q7: `substitution` becomes `recorded` by default once ACS-M3 lands.**
  _Decided by the operator on 2026-11-05._ It ships as `unrestricted`
  (today's behaviour, Q4). When stop and resume (rule 4) works, the default
  flips to `recorded`, so a version with no recorded source study or
  blessing is switched by restarting the agent rather than by the proxy
  rewriting its headers.

- **Q8: the cloaking opt-in has a host default and a per-account override.**
  _Decided by the operator on 2026-11-05._ `[credentials.interventions]
cloaking` (with its acknowledgement) sets the default for every account
  the host serves, and an account's own setting overrides it either way.
  Designed in ACS-M3.

## Open questions

- **Q2: grok's documented file watcher.** grok's bundled user guide says it
  picks up a changed `~/.grok/auth.json` "on the next API call without a
  restart"; no measured grok version did, in a headless or a TUI session, with
  the file renamed over or rewritten in place. A run with a real `grok login`
  may differ.
