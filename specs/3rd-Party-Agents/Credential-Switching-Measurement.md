# Credential Switching Measurement

> **Status:** ✓ Implemented — `scripts/probe_agent_credential_switch.py`, its
> `just` recipes and the coverage gate; measured 2026-10-26 for every pinned
> version of the agents below, and 2026-11-03 for Claude Code 2.1.287 – 2.1.316
> (its window refresh) and the methods of 2.1.312. _Serves:_
> [ACS-AREQ1](Credential-Switching.md#acs-areq1-the-proxy-touches-an-agents-auth-headers-only-where-that-agents-version-allows-it):
> the selected strategies of
> [Credential-Switching.md](Credential-Switching.md#selected-strategy) rest on
> these records.

## The question

During a live session, when an agent's login is replaced by a second
account's and the request it is waiting on fails with one retryable error
unrelated to credentials, does the agent's retry carry the new account, after
how many attempts, and what else changes? The same question for a `401`, for
the session's next turn, and for each other way of switching
([Credential-Switching.md § Methods](Credential-Switching.md#methods)).

## Protocol

These rules hold for every run; a run that breaks one says so in its record.

- **Vanilla agent.** The agent runs with its own default configuration and
  its native login file, written exactly as its own login writes it. No Agent
  Harbor helper, hook, wrapper or setting, and no credential projection other
  than the native file. Where the agent needs its own first-run state to start
  at all, the probe writes what the agent's own login or first run writes
  (Claude Code's `oauthAccount` in `~/.claude.json`, Gemini CLI's
  `security.auth.selectedType`, agy's keyring-unavailable marker), and
  answers its first-run screens as a user would (theme, trust, terms). A
  method that needs a documented hook (grok's external auth provider) marks
  its records not vanilla.
- **Least intrusive routing.** Standard `HTTPS_PROXY` / `HTTP_PROXY` and CA
  trust variables (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`,
  `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`) to the real
  `llm-api-proxy raw-tls-mitm` listener with a throwaway CA. Every measured
  agent honours them. One routing setting is needed: Cursor Agent's agent
  turn is an HTTP/2 bidirectional stream the listener cannot carry, so its
  runs set `network.useHttp1ForAgent` in `~/.cursor/cli-config.json`, the
  CLI's own HTTP/1.1 transport for the same turn.
- **Hermetic.** A temporary `HOME` per run; fake accounts A and B (JWT-shaped
  tokens, e-mails in `example.invalid`); the provider and auth hosts the agent
  reaches are answered by the probe's backend (fake OAuth token, device-code
  and discovery endpoints answer a login for account B), or by
  `llm-api-proxy test-server` for agy's and Gemini CLI's Cloud Code and
  Cursor's Connect RPCs. The run is inside `unshare -rnm` with only loopback,
  a private mount namespace that hides the caller's `/run/user/<uid>` (the
  D-Bus session bus and keyring sockets, which a network namespace does not
  hide), and an inner `unshare -U` mapping back to the caller's uid and gid;
  the proxy runs with `AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY=1`. The agent's
  environment starts from a short allowlist (`PATH`, locale, `TERM`), so
  nothing of the caller's shell reaches it. No real login, account or auth
  server is touched.
- **The switch.** The probe holds the first model request of the turn (not a
  parallel title or status request, which it answers normally), switches to
  account B by the method under test, waits one second, then answers the held
  request with the fault. Retries of that request (same model, message count
  and last message) are faulted again while they carry account A, up to four
  times, then answered; every request is recorded with the account its
  credential belongs to.
- **Faults.** The agent's retryable non-credential status (`529` for Claude
  Code, `503` for the others; agy does not retry `529`), `401`, and
  `next-turn`: no fault, a second prompt in the same session (the agent's
  TUI driven through a private tmux server, or its embedding interface for
  Codex's `app-server` and Claude Code's SDK stream).

## Recorded per run

`agent-credential-switching/<agent>.jsonl`, one JSON object per agent, version,
method and fault (newer replaces older):

| Field                                                                     | Meaning                                                                                                                      |
| ------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `agent`, `version`, `method`, `fault`, `fault_status`                     | What was measured; `version` is what the binary reports                                                                      |
| `date`                                                                    | When                                                                                                                         |
| `outcome`                                                                 | `switched-on-first-retry`, `switched-on-later-retry`, `kept-old-credential`, `no-retry`, `no-model-request`, `inconclusive`  |
| `switched_after_retries`, `retry_accounts`                                | The first retry (1-based) that carried B; the account of every retry in order                                                |
| `headers_changed_on_switch`                                               | Request headers (other than credentials and per-request ids) whose value changed between the faulted request and the B retry |
| `non_model_requests_with_b`, `auth_requests_after_switch`, `side_effects` | What else carried B; refresh grants (and whose), revocations, device authorizations                                          |
| `switch_report`, `switch_error`                                           | What the switch method did (a login's last output, which account each login file holds afterwards)                           |
| `agent_exit`, `timed_out`, `turn_completed`                               | Whether the session survived                                                                                                 |
| `configuration`                                                           | `settings` (vanilla or the extra variables), `routing`, `env_added`, `files_before_run`, `command`, `network`, `max_faults`  |

The full per-run detail (every request, the agent's screens, the login
process's output) stays in the run's work directory; `--keep-work` keeps it.

## The probe

```bash
just probe-agent-credential-switch claude                         # native file, 529, headless
just probe-agent-credential-switch claude --fault-status 401
just probe-agent-credential-switch grok --session interactive --fault-status 0     # next turn
just probe-agent-credential-switch codex --method programmatic --session app-server
just probe-agent-credential-switch claude --method second-session-login
just probe-agent-credential-switch opencode --method ui-login --session interactive
just probe-agent-credential-switch-versions claude pinned         # the whole window, missing records only
just probe-agent-credential-switch-methods claude                 # M3-M5 for the default version
just probe-agent-credential-switch-render claude                  # the version-range tables
just check-agent-credential-switch-coverage                      # the merge gate
```

`--binary` measures a binary outside the pinned window, `--keep-work` and
`--dump-bodies` keep the evidence, and `--extra-env` adds a variable for a
diagnosis (the record then says it is not vanilla). `--login-delivery env`
also hands the agent account A's login in its environment, the way an Agent
Harbor launch does (OpenCode's `OPENCODE_AUTH_CONTENT`); the result is not
vanilla and names the variable, and it is a diagnosis, not a record of the
coverage gate (`run` writes no record; only the matrix does). The probe's own tests:
`python3 -m unittest scripts/test_probe_agent_credential_switch.py`.

## Re-running on a pinned-version change

- `nix/agent-versions.nix` pins every agent's rolling window. When it changes,
  `just check-agent-credential-switch-coverage` (prek hook
  `credential-switch-coverage`, and the merge gate of
  `.github/workflows/agent-version-matrix.yml`) fails for every pinned version
  of Claude Code, Codex, grok, agy, OpenCode, Amp, Cursor Agent, Gemini CLI
  and Goose without its `native-file` records (`retryable`, `401`, and `next-turn`
  where the probe drives the agent's TUI), and names the remedy:
  `just probe-agent-credential-switch-versions <agent> <versions>`.
  The same gate fails for a pinned or recorded version that no row of
  `agent-credential-switching/strategy.toml` covers, and for a row whose
  methods differ from what the decision rules of
  [Credential-Switching.md § Decision rules](Credential-Switching.md#decision-rules)
  derive from that version's records or whose `retryable_status` is not the
  status that version was faulted with; the remedy is to measure the version
  and extend or add the agent's row. A running agent whose version no row
  covers is switched as
  [Credential-Switching.md § Selected strategy](Credential-Switching.md#selected-strategy)
  says for such a version.
- The pull request the `update-agent-versions` workflow opens lists that
  command for each added version in its merge checklist. The workflow's own
  commit skips the prek hook (it cannot run the agents), so the pull request
  opens and the merge gate holds it until the records are pushed to it.
- A version whose records change the version ranges of the agent's
  `Credential switching` section updates that section (and, if a range
  changes strategy, [Credential-Switching.md § Selected strategy](Credential-Switching.md#selected-strategy))
  in the same change.
- The other methods (M3-M5) are measured for each agent's default version
  (`just probe-agent-credential-switch-methods`) when its default moves, or
  when a version changes the native-file results.

## What needs a real test account

The fake auth endpoints accept any login, so these cells say what an agent
does with a completed login, not whether the provider would accept the flow.
An operator-run measurement with real accounts is needed for:

| Cell                                                               | Why the fake endpoints are not enough                                                                              | What the run needs                                                                            |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- |
| M3 / M5 for every agent with a browser login                       | The real authorize page, consent and second factor                                                                 | Two test accounts per provider, a browser on the measuring host, the probe's `--keep-work`    |
| M1′ side effects at the provider                                   | Whether the provider counts a `401`-triggered refresh against the family                                           | Two Claude Code and two grok test accounts; watch the token endpoint's answers                |
| `codex login`'s revocation of the previous login                   | The fake revocation endpoint accepts anything                                                                      | Two ChatGPT test accounts; check that the first account's refresh token is dead afterwards    |
| Amp's turn                                                         | Amp's turn runs over its thread gateway WebSocket, which the probe does not emulate; only its HTTP API is measured | An Amp test account and the real gateway                                                      |
| grok's documented `auth.json` watcher (Credential-Switching.md Q2) | Not seen with fake logins                                                                                          | A `grok login` test account, then the probe's native-file run with the real `auth.json` shape |

## Results

The per-agent, per-version tables are in each agent's `Credential
switching` section, generated by `just probe-agent-credential-switch-render`:
[Claude-Code.md](Claude-Code.md#credential-switching),
[Codex.md](Codex.md#credential-switching),
[Grok-Build.md](Grok-Build.md#credential-switching),
[AntiGravity.md](AntiGravity.md#credential-switching),
[OpenCode.md](OpenCode.md#credential-switching),
[Amp.md](Amp.md#credential-switching),
[Cursor-CLI.md](Cursor-CLI.md#credential-switching),
[Gemini-CLI.md](Gemini-CLI.md#credential-switching),
[Goose.md](Goose.md#credential-switching).

Summary, 2026-10-26 (every pinned version, plus the versions installed on the
measuring host; the per-version-range detail is in each agent's section). `B`:
the new account; `A`: the old one kept; "—": not available.

| Agent        | Native file, retryable | Native file, `401` | Next turn | Second-session login                       | Programmatic                                                  | UI login during the turn                         |
| ------------ | ---------------------- | ------------------ | --------- | ------------------------------------------ | ------------------------------------------------------------- | ------------------------------------------------ |
| OpenCode     | B, 1st retry           | not retried        | B         | `opencode auth login`: as the file         | — (`PUT /auth/:id` writes the same file)                      | `/connect` completes; the turn is lost           |
| Goose        | B, 1st retry           | not retried        | B         | — (inside `goose configure`)               | not measured (ACP)                                            | —                                                |
| Claude Code  | A                      | B, 1st retry       | B         | `claude auth login`: as the file           | SDK control requests: as the file                             | `/login` queued behind the turn                  |
| grok         | A                      | B, 1st retry       | A         | `grok login --device-auth`: as the file    | external auth provider: B only after a `401`                  | `/login` opens over the turn; needs a real login |
| Codex CLI    | A                      | turn fails         | A         | `codex login`: revokes the old login; A    | `app-server` login: next turn B; during a turn A or turn lost | — (`/logout` only)                               |
| Gemini CLI   | A                      | turn fails         | A         | —                                          | not measured (ACP)                                            | `/auth`: no dialog                               |
| agy          | A                      | turn fails         | A         | —                                          | —                                                             | `/logout` deletes the login; turn lost           |
| Cursor Agent | A                      | turn fails         | A         | `cursor-agent login`: A                    | —                                                             | `/login` queued                                  |
| Amp          | A                      | A                  | A         | `amp login`: new active account; session A | — (`amp account switch`, as the login)                        | `/login`: no dialog                              |

Not measured:

- **Qwen Code**: its OAuth login was discontinued (2026-04-15); it signs in with
  API keys only, which carry no client identity, so switching one is a key
  substitution that ACS-AREQ1 does not concern.
- **GitHub Copilot CLI**: its login is in the OS keychain unless the user
  agrees to a plaintext file whose format was not verified on a pinned
  release ([GitHub-Copilot-CLI.md § Credential switching](GitHub-Copilot-CLI.md#credential-switching)).
- **Goose's API-key providers** (keyring or `secrets.yaml`): only its ChatGPT
  login, a native login file, was measured.

### Login delivered in the environment

Credential-Switching-Shim.md Q4 asks whether OpenCode, handed its login in
`OPENCODE_AUTH_CONTENT` (as a remote-mode Agent Harbor launch hands it its
placeholder, G5), still adopts a rewritten `auth.json`. Measured 2026-10-27
with the host's OpenCode 1.19.0, the protocol above (a temporary `HOME` with
no `XDG_*` variables, vanilla settings otherwise, `unshare -rnm` with only
loopback up and an inner `unshare -U` mapping back to the caller's ids):

```bash
python3 scripts/probe_agent_credential_switch.py run opencode --binary "$(readlink -f "$(command -v opencode)")" --login-delivery env
python3 scripts/probe_agent_credential_switch.py run opencode --binary "$(readlink -f "$(command -v opencode)")"
```

| Delivery                                    | `auth.json` rewritten with B, `503` | Retries                 |
| ------------------------------------------- | ----------------------------------- | ----------------------- |
| `auth.json` only (vanilla)                  | B on the 1st retry                  | B                       |
| `auth.json` and `OPENCODE_AUTH_CONTENT` (A) | kept A (4 retries)                  | A, A, A, A; then served |

OpenCode reads `OPENCODE_AUTH_CONTENT` in place of its file for the whole
session: a rewritten `auth.json` is not read, so an M1 order would spend the
`503` and be `switch_not_adopted`. The strategy lookup therefore takes the
launch's delivery (`switch_strategy::LoginDelivery`): a login in the
environment is substituted (`login_in_environment`), and a remote-mode
OpenCode launch runs no shim until Q4 is decided. The real-agent checks of
Credential-Switching-Shim.md § Implementation (Phase 2) repeat both rows
through the real relay, shim and proxy.

## Implementation

- [scripts/probe_agent_credential_switch.py](../../scripts/probe_agent_credential_switch.py):
  agent profiles (native login writers, hosts, protocol answers, TUI dialogs),
  the fault-injecting backend and fake auth endpoints, the switch methods, the
  network namespace, the matrix, the renderer and the coverage gate.
- [scripts/test_probe_agent_credential_switch.py](../../scripts/test_probe_agent_credential_switch.py):
  classification, retry-versus-side-request detection, version parsing, the
  gate.
- `agent-credential-switching/<agent>.jsonl`: the records.
- `agent-credential-switching/strategy.toml`: the selected strategy per
  agent and version range, which the gate checks against the records and
  `ah_credentials::switch_strategy` embeds
  ([Credential-Switching-Shim.md § Implementation](Credential-Switching-Shim.md#implementation)).
- The older `scripts/probe_agent_credential_reload.py`
  ([Fault-Injection-and-Credential-Switching.md § Dynamic Credential Reread Experiments](Fault-Injection-and-Credential-Switching.md#dynamic-credential-reread-experiments))
  routes through `LD_PRELOAD` and projects Agent Harbor's own credential
  inputs (API keys, Claude Code's `apiKeyHelper`), so its results are not
  vanilla measurements.
