# LU-M5 lab measurements: `resume_behavior` per agent

The measurements behind the `resume_behavior` and `rearm` fields of the
per-agent live-upgrade declarations
([Live-Upgrades.md § Per-agent declarations](../../Live-Upgrades.md#per-agent-declarations),
`crates/ah-agent-activity/src/declaration.rs`).

Each agent ran in a scratch home and workspace (`<lab>` below), on a private
tmux socket with `TMUX` unset, against the scenario mock
(`llm-api-proxy test-server --agent-type <agent>`), which never reaches a real
provider. Each measurement has two parts:

- **Checkpoint stop**: one turn to its end, the agent quit at its idle prompt,
  then resumed. The model requests the resumed agent makes by itself in 40 s
  are counted.
- **Mid-turn stop**: the turn's first answer is a shell tool call that never
  ends (`tail -f /dev/null`). The agent is SIGKILLed while that command runs,
  then resumed. The model requests the agent makes by itself in 45 s are
  counted, and the survivors of the kill and what the resumed agent re-arms are
  recorded.

## Claude Code 2.1.312 (2026-11-03)

- Checkpoint stop (`/exit`, then `claude --resume <id>`): 0 unprompted
  requests in 40 s. The resume shows the prompt and waits.
- Mid-turn stop (`kill -9` during a Bash call `tail -f /dev/null`): 0
  unprompted requests in 45 s. The background `tail -f` processes survived as
  orphans (2), and the resumed agent did not re-arm them.
- Setup: `HOME` and `CLAUDE_CONFIG_DIR` under the lab, `ANTHROPIC_BASE_URL` to
  the mock, onboarding and trust pre-accepted in `.claude.json`. The harness
  hook blocks a standalone `sleep 600`, so the lab uses `tail -f /dev/null`.

## Codex 0.165.0 (2026-11-03)

- Checkpoint stop (`/exit`, then `codex resume <id>`): 0 unprompted requests in
  40 s. The resume shows the transcript and the prompt, and waits.
- Mid-turn stop (SIGKILL of the TUI during an `exec_command`
  `tail -f /dev/null`): 0 unprompted requests in 45 s. The
  `codex app-server --managed-daemon` child survived (reparented) with its
  `tail -f`; the resumed agent did not re-arm it, and its screen showed no
  background terminal.
- The app-server daemon outlives every TUI exit, `/exit` included ("Any running
  work continues").
- Setup: `CODEX_HOME` under the lab; `config.toml` with a `mock` provider
  (`wire_api = "responses"`), `approval_policy = "never"`,
  `sandbox_mode = "danger-full-access"`.

## Grok 1.0.70 (2026-11-03)

- Checkpoint stop (`Ctrl+q`, then `grok --resume <id>`): 0 unprompted requests
  in 40 s. The resume shows the prior turn and waits.
- Mid-turn stop (`kill -9` during `run_terminal_command` `tail -f /dev/null`):
  0 unprompted requests in 45 s. The `tail -f` and its shell were gone within
  about 2 s of the kill. On resume grok printed "Turn failed: Grok stopped
  before this turn finished … Committed tool results were kept." and waited.
- Setup: `GROK_HOME` under the lab; `config.toml` with the mock as each
  model's `base_url` (`api_backend = "responses"`); proxy variables unset.

## OpenCode 1.19.4 (2026-11-03)

- Checkpoint stop (`/exit`, then `opencode --session <id>`): 0 unprompted
  requests in 40 s. The resumed TUI shows the session and waits.
- Mid-turn stop (SIGKILL during a `bash` call `tail -f /dev/null`): 0
  unprompted requests in 45 s. The `tail -f` survived as an orphan; the
  resumed agent did not re-arm it and showed the stale tool part with a
  spinner.
- Setup: the XDG directories under the lab; a `mock` provider in the project's
  `opencode.json` (`@ai-sdk/openai-compatible`).

## AntiGravity 1.3.5 (2026-11-08)

- Checkpoint stop (`Ctrl+C` twice, then `agy --conversation=<id>`): 0
  unprompted requests in 40 s. The resume shows the earlier turn ("Lab reply.")
  and waits at the prompt.
- Mid-turn stop (SIGKILL while `run_command` runs `tail -f /dev/null` with
  `WaitMsBeforeAsync: 600000`, the screen showing "Running command..."): 0
  unprompted requests in 45 s. The `tail -f` (a direct child of `agy`) did not
  survive the kill. The resume shows the call as "Ran (tail -f /dev/null)",
  then "Interrupted · What should Antigravity CLI do instead?", and waits; it
  did not run the command again. The asynchronous path (a command that
  outlives `WaitMsBeforeAsync`) was not exercised.
- Setup: `HOME` under the lab, with the placeholder login files
  `~/.gemini/antigravity-cli/antigravity-oauth-token` and
  `~/.gemini/jetski-standalone-oauth-token` (without them agy stops at "not
  logged into Antigravity"), onboarding answered, `settings.json`
  `{"toolPermission":"always-proceed"}`; `AGY_LLM_GATEWAY_URL` to the mock and
  a dummy `AGY_LLM_GATEWAY_API_KEY`. The run directory was on tmpfs.
- What blocked the 2026-11-03 attempt:
  - agy's title request ("You are a conversation title generator…") was not
    recognised as the agent's own housekeeping, so it consumed a scripted step.
    The scenario then had to script a title answer, and the mock bundled the
    next scripted tool call into that answer, so the real turn never received
    it. Fixed in the mock (`agy_1_3_5_session_title_preserves_the_scripted_tool_call`).
  - The scripted call carried `Blocking` and `SafeToAutoRun`, which 1.3.5's
    `run_command` refuses ("missing properties 'WaitMsBeforeAsync',
    'toolSummary', 'toolAction'"), so agy reported a validation error instead of
    running it.
  - SQLite failed to open (`disk I/O error: bad address`) on one lab host, on
    ZFS and on tmpfs. It did not reproduce on 2026-11-08 (another host, tmpfs,
    the same agy build, command-trace shim 0.6.16 loaded).
  - The conversation store is `<id>.db` in 1.3.5; the earlier probe looked for
    a `.pb` trajectory and resumed no conversation.

## Amp 0.0.1793131239 (2026-11-08): not measured

- A turn runs against the mock when the scenario declares a role for it
  (`server.roles.<role>.promptContains`): amp's inference is server-side, and
  the mock plays only the role it can match. Without a role the mock falls back
  to a fixed proof-of-concept tool call, which was the 2026-11-03 blocker.
- A checkpoint stop works (`Ctrl+C` twice), but the resume cannot run against
  the mock. `amp threads continue <id>` needs a stored login
  (`~/.local/share/amp/secrets.json`; `AMP_API_KEY` alone answers "Log in with
  amp login before using saved threads or runners"). With one, it reads the
  thread back from the server, and the mock answers `getThread` with
  `thread-not-found` (`TypeError: null is not an object (evaluating
  'n.result.thread')`). Measuring the resume needs the mock to keep and serve
  amp threads.
- Amp has no turn-finished signal, so its sessions use `new-sessions` and reach
  no `eager` checkpoint either way (Live-Upgrades.md § Per-agent declarations).
