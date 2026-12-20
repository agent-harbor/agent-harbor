# Agent Background Commands (2026-12-18)

<!-- cspell:ignore pgid pgrep subreaper PDEATHSIG detached Bun bgpid bgpids untrusted codeload anomalyco schemars tengu Ctrl -->

What each supported agent's own tools do with a command that runs long, at the
versions the dev shell pins (`nix/agent-versions.nix`). It is the research
deliverable (D1) of BG1 in
[the backgrounding plan](../../milestones/2026-12-18-Agent-Backgrounding.milestones.org),
and the source of the probe scenarios (D2) that turn each claim into a
per-version record ([Agent-Capability-Model.md → ACM-AREQ3](../../specs/Agent-Capability-Model.md#acm-areq3)).

**Status of every claim below: read from the agent's source or shipped bundle,
not yet observed on the binary,** unless it is marked _observed_. A capability
record is written only from a probe run (ACM-AREQ3); this note says what each
probe is expected to find, and a probe that disagrees wins.

## Sources

| Agent       | Pin     | Read from                                                                                                                                                                                                    |
| ----------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Claude Code | 2.1.322 | the Bun-compiled binary `bin/.claude-wrapped` of the `claude-code-2.1.322` store path (embedded JS, `VERSION:"2.1.322"`)                                                                                     |
| Codex       | 0.154.0 | `third-party/codex` at tag `rust-v0.154.0` (`codex-rs/`)                                                                                                                                                     |
| Gemini CLI  | 0.59.0  | `third-party/gemini-cli` at tag `v0.59.0` (`packages/core`, `packages/cli`)                                                                                                                                  |
| Goose       | 1.50.1  | `third-party/goose` at tag `v1.50.1`                                                                                                                                                                         |
| opencode    | 1.18.31 | `anomalyco/opencode` at tag `v1.18.31`, read from GitHub. `third-party/opencode` is a different project (the old Go `opencode-ai/opencode`, newest tag v0.0.55), and no 1.18.x build is in the Nix store yet |

## Summary

| Fact (ACM-AREQ3)                               | Claude Code 2.1.322                                                                                          | Codex 0.154.0                                                                    | Gemini CLI 0.59.0                                                                         | Goose 1.50.1                     | opencode 1.18.31                                 |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | -------------------------------- | ------------------------------------------------ |
| Background on request                          | `run_in_background`                                                                                          | every `exec_command` yields; a running one is a session                          | `is_background` (200 ms, then backgrounded)                                               | none (`&` escapes untracked)     | none (`&` blocks the call to its timeout)        |
| Moves a foreground command to the background   | yes, at its timeout (default 120 s, max 600 s); not a command starting with `sleep`                          | always, at the yield (default 10 s, 0.25–30 s)                                   | no; Ctrl+B by the user only                                                               | no                               | no                                               |
| What happens at the foreground bound otherwise | killed (process group) when background tasks are off                                                         | —                                                                                | killed after 300 s **without output**; no wall-clock bound                                | killed at 300 s (shell pid only) | killed at 120 s (process group)                  |
| Wording to the model                           | "… Output is being written to: `<path>`." (five lead sentences)                                              | header line "Process running with session ID `<n>`" (`<n>` not a pid)            | "Command moved to background (PID: `<pid>`). Output hidden. …" (in `<untrusted_context>`) | —                                | —                                                |
| Tells the model when it ends                   | yes, a `<task-notification>` between tool calls or as a new turn                                             | no; only a `write_stdin` poll shows it                                           | no by default (`backgroundCompletionBehavior: silent`)                                    | —                                | —                                                |
| Tells the model when it prints                 | no for Bash; yes for `Monitor` (each stdout line)                                                            | no                                                                               | no                                                                                        | —                                | —                                                |
| Its own stall notice                           | yes: 45 s silent with a prompt-like last line                                                                | no                                                                               | no                                                                                        | no                               | no                                               |
| Terminal                                       | none: stdout and stderr one regular file, the command's stdin `/dev/null`                                    | pipes, stdin closed (0.154.0 declares `tty`, default false; observed 2026-12-20) | a node-pty in the interactive TUI; pipes under `-p`                                       | pipes, stdin `/dev/null`         | pipes, stdin ignored                             |
| Background lifetime                            | 30 min in the interactive TUI (its `timeout` if given, max 2 h), then stopped; killed when Claude Code exits | survives turn end and interrupt; killed at session shutdown, `/stop`, or past 64 | killed when the CLI exits (interactive)                                                   | —                                | —                                                |
| Acts while a foreground command runs           | moves the command to the background when a notice arrives; disputed (see 7 below)                            | no; typed input is a steer after the call returns                                | no                                                                                        | no (Ctrl+C only)                 | queues prompts; no action until the call returns |

So only Claude Code, Codex and Gemini CLI have a native background path for a
shell command. Goose and opencode have none, and AAH-AREQ2 gives them the
takeover.

## Claude Code 2.1.322

- **Explicit background.** `run_in_background` (Bash and PowerShell). In the
  interactive TUI its description adds a background deadline: "`timeout` limits
  how long the command may run in the background before it is stopped (default
  1800000 ms, max 7200000 ms)". The parameter is removed from the schema when
  background tasks are disabled.
- **Foreground bound.** `BASH_DEFAULT_TIMEOUT_MS` (120000) and
  `BASH_MAX_TIMEOUT_MS` (600000, never below the default). At the bound the
  command moves to the background, unless background tasks are off
  (`CLAUDE_CODE_DISABLE_BACKGROUND_TASKS`, `--bare`, `CLAUDE_CODE_SIMPLE`) or its
  first word is `sleep`. Then it is killed: SIGTERM to the process group, SIGKILL
  1.5 s later, result "Command timed out after `<d>`".
  `CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS` (main agent only, at least 2000)
  lowers the bound at which the command moves. A probe uses it, or a short
  `timeout`, to reach the move quickly.
- **Ctrl+B.** Backgrounds every foreground task, but only one that has run 2 s.
  The SDK control request `{"subtype":"background_tasks"}` does the same, which
  makes it a probe vehicle without a terminal.
- **Wording.** One builder (`tio`) makes every lead sentence, and each contains
  "Output is being written to: `{path}`.":
  - explicit: "Command running in background with ID: `{id}`. …";
  - timeout: "Command did not complete within its `{n}`s timeout and was moved
    to the background (ID: `{id}`). …" (_observed_ in this campaign's own
    session);
  - Ctrl+B: "Command was manually backgrounded by user with ID: `{id}`. …";
  - a queued message: "Command was moved to the background (ID: `{id}`) so that
    a message that arrived while it was running can reach you; …";
  - a background sub-agent's cap: "… after running for `{n}`s. …".
    The command's own output comes first in the tool result, then this text. A
    flag (`tengu_violin_rosin`, off by default) wraps the result in JSON, which
    escapes the path.
- **Notices.** A background command's end is a user-role `<task-notification>`
  (`<status>completed|failed|killed</status>`, summary `Background command
"<description>" completed (exit code <c>)` as read from the bundle; observed for
  a non-zero exit (CC5, 2026-12-20): `<status>failed</status>` and `Background
command "<description>" failed with exit code <c>`, with `<tool-use-id>` naming
  the call that started it), delivered between tool calls or by
  starting a new turn. Claude Code's own stall notice: "appears to be waiting for
  interactive input", when output has not grown for 45 s and the last line
  matches a y/n, "Press Enter" or similar pattern. Its deadline stop says
  "stopped after reaching its background time limit".
- **Monitor.** Runs its command through the same shell path as Bash, with
  stdout on a pipe; each stdout line is an event (200 ms batches, 500 chars, a
  10-event bucket refilled every 2 s). Events queue at priority "next" and reach
  the model between tool calls, never inside a running foreground Bash call.
- **Terminal.** No TTY. The shell is spawned detached with
  `stdio: [pipe, file, file]`, the file being `tasks/<id>.output`, for
  foreground commands too; the command runs as `eval '<cmd>' < /dev/null`.
  _Observed_ under `ah claude` (CLI 0.6.26): `ah-command-relay` is interposed,
  and the command's descriptors 1 and 2 are the keeper's pipe while the relay
  holds the file on descriptors 11 and 12. That breaks Agent Harbor's
  identification of the command:
  [issue](../../issues/2026-12-18-claude-codes-background-report-names-no-command-run-under-ah-command-relay.org).
- **Lifetime.** Background commands survive across turns. On exit Claude Code
  kills every live shell command's tree. In a single-shot `-p` session they end
  at the final response.

## Codex 0.154.0

- **Tools.** The classic `shell` tool is gone. The TUI gets `exec_command` and
  `write_stdin` (unified exec, on by default; only managed requirements turn it
  into a one-shot `exec_command` with a 10 s timeout that kills).
- **Yield.** `exec_command` waits `yield_time_ms` (default 10000, clamped to
  250–30000; 10000 minimum on Windows) and returns early only when the process
  exits. An empty `write_stdin` poll waits 5000 ms up to
  `background_terminal_max_timeout` (300000). At most 64 processes stay open;
  the least recently used is terminated beyond that.
- **Wording.** A plain-text header, then the output:

  ```text
  Chunk ID: <6 hex>
  Wall time: <seconds> seconds
  Process running with session ID <n>      (or: Process exited with code <c>)
  Original token count: <n>
  Output:
  <output>
  ```

  `<n>` is a random number in 1000..99999, not a pid. Code mode (off by
  default in `features/src/lib.rs`) returns JSON instead. The proxy's captured
  0.153 catalog nevertheless declares `exec_command` inside the code-mode
  `exec` tool (below), so which shape 0.154 offers at its defaults, and so
  which format the model reads, is open until probe CX1 records it.
  **Observed 2026-12-20:** the plain-text header, as above. CX0 (no
  `yield_time_ms`) returned at 10.0 s, CX1 (2000) at 2.0 s and CX2 (600000) at
  30.0 s, each "Process running with session ID `<n>`" with the command still
  alive; a command starting `sleep` is yielded like any other. The command's
  stdout and stderr were pipes, and the model got no notice of output or
  completion.

- **Terminal.** `tty` defaults to false: pipes, stdin closed (`write_stdin` with
  characters fails "stdin is closed for this session; rerun exec_command with
  tty=true …", except Ctrl+C, which interrupts). The handler allocates a PTY
  for `tty: true`. The proxy's captured 0.153 catalog declares `exec_command`
  inside the code-mode `exec` tool, taking only `cmd`, `login`, `workdir` and
  `yield_time_ms`; 0.154.0, run by BG1 on 2026-12-20, declares it as a
  top-level tool that also takes `tty` (and `justification`, `max_output_tokens`,
  `prefix_rule`, `sandbox_permissions`, `shell`), so the model can ask for a
  terminal. Without asking, a command gets pipes (CX4).
- **argv.** With `shell_snapshot` (on by default) the shell first runs a wrapper
  script that `exec`s `<shell> -c '<cmd>'` under the same pid, so only the
  second exec carries the command string as its own argument. Agent Harbor's
  `CommandString` match depends on which argv it reads; probe C6 below decides.
  Observed 2026-12-20: the live process's argv is `<shell> -c <cmd>`, the
  command string verbatim (`/run/current-system/sw/bin/zsh -c sleep 180; …`).
- **Notices.** None. The end of a yielded process reaches the model only through
  a poll, and `ExecCommandEnd` is not written to the rollout, so a session-file
  watcher does not see it either.
- **Lifetime.** A process survives the end of a turn and an interrupt (the model
  is told so after an interrupt), and is killed at session shutdown, by `/stop`
  (`/clean`), or past 64.
- **During a foreground call.** Typed input is queued as a steer and enters
  history only after the call returns.

## Gemini CLI 0.59.0

- **Explicit background.** `run_shell_command` takes `is_background` and
  `delay_ms` (default 200). The description tells the model to use
  `is_background` rather than `&` only when the interactive shell is on;
  otherwise it says "Command can start background processes using `&`", and
  every result reports `Background PIDs:`.
- **Wording.** Two templates exist: "Command is running in background. PID:
  `<pid>`. Initial output: …" (an early return) and "Command moved to background
  (PID: `<pid>`). Output hidden. Press Ctrl+B to view." wrapped in
  `<untrusted_context>`. Inferred from the timer order: `is_background` normally
  yields the second, and yields it even when the command already exited within
  the delay. The pid is the outer `bash -c <wrapper>`, not the command.
- **Bound.** A foreground command is killed after 300 s **without output**
  (`tools.shell.inactivityTimeout`); output resets it, and there is no
  wall-clock bound. A backgrounded command has neither.
- **Ctrl+B.** The user can background a running command (Ctrl+K kills one,
  Ctrl+L lists them).
- **Notices.** `tools.shell.backgroundCompletionBehavior` defaults to `silent`;
  `inject` and `notify` are opt-in, and reach the model with the next tool
  response unless `experimental.modelSteering` is on. The model can poll with
  `list_background_processes` and `read_background_output`.
- **Terminal.** node-pty in the interactive TUI (`enableInteractiveShell`
  defaults to true in the CLI's settings schema); pipes in its own process group
  under `-p`.
- **Lifetime.** The interactive app kills every background shell on exit.
- **Observed on 0.40.1 (2026-12-20).** The dev shell's `gemini` is nixpkgs'
  0.40.1, not `gemini-default` (issues/2026-12-20-the-dev-shells-gemini-is-nixpkgs-0-40-1-not-the-pinned-gemini-default-0-59-0.org),
  so BG1's probes ran on it and its record row is for 0.40.1. There,
  `is_background` returned "Command moved to background (PID: `<pid>`).
  Output hidden. Press Ctrl+B to view." in about 350 ms, **unwrapped**, for a
  running command and for one that had already exited alike; the PID was the
  command's process-group leader. A foreground command ran on a pseudo-terminal
  and its result read "Output: `<output>`\nProcess Group PGID: `<n>`". With
  `inactivityTimeout: 5` a silent foreground `sleep 30` was cancelled at 5.6 s,
  nothing left running. The model got no notice of output or completion. 0.40.1
  refuses a command holding `$(...)` or backticks ("Command injection
  detected").

## Goose 1.50.1

- The `developer` extension's `shell` tool takes `command` and `timeout_secs`
  (default 300 from `GOOSE_DEFAULT_EXTENSION_TIMEOUT`, no maximum, 0 disables
  it). Nothing in its description mentions long or background commands.
- A fresh `bash -c` per call, pipes, stdin `/dev/null`, in Goose's own process
  group. A timeout or Ctrl+C sends SIGKILL to the shell pid only, so a pipeline's
  other processes survive.
- `cmd &` returns after a 500 ms drain with "Output may be incomplete …"; the job
  runs on untracked and outlives the session.
- Live output reaches the UI (`goose/developer_shell_output`), never the model.

## opencode 1.18.31

- The `bash` tool (`packages/opencode/src/tool/shell.ts`) takes `command`,
  `timeout` (ms, default 120000 from
  `OPENCODE_EXPERIMENTAL_BASH_DEFAULT_TIMEOUT_MS`, no maximum) and `workdir`.
  Its description promises "a persistent shell session", but each call is a
  fresh detached process group on pipes with stdin ignored.
- The call ends on `close`, when every holder of its output has closed it, so
  `cmd &` blocks the call until its timeout; then the group is killed (SIGTERM,
  SIGKILL 3 s later). A timeout reads "shell tool terminated command after
  exceeding timeout `<n>` ms. …" inside `<shell_metadata>`.
- Only the `task` (sub-agent) tool has a background mode, behind
  `OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS`.
- Prompts sent while a command runs are queued and answered after it.

## What this changes in Agent Harbor

Findings against `crates/ah-agents/src/command_trace_bridge/live_anti_halting.rs`
at agent-harbor 4e792f5b6a (`AgentBackgroundLaunches`):

1. **Claude Code's wording is pinned to 2.1.140–2.1.312, and the pin is
   2.1.322**, so every Claude Code background report resolves as foreground at
   the pinned version. Recorded in the amendment of 2026-12-18 to
   [the 2026-11-06 issue](../../issues/2026-11-06-anti-halt-detaches-a-claude-code-run-in-background-command-the-agent-already-backgrounded.org).
2. **Under the relay, Claude Code's output file is not the command's standard
   output** (_observed_; [issue](../../issues/2026-12-18-claude-codes-background-report-names-no-command-run-under-ah-command-relay.org)),
   so widening the range would not be enough.
3. **Gemini's `Background PIDs:` line is not read**, so a `&` job under `-p`
   stays unseen (the safe default).
4. **Codex's command string** appears in the argv only after the snapshot
   wrapper's `exec` (probe C6).
5. **Claude Code's background deadline** (30 min in the TUI) and its own
   interactive-prompt notice are not modelled. BG3's reminders and BG4's prompt
   reports must not duplicate Claude Code's own notice for the same command.
6. **The doc comment cites Gemini CLI 0.64**; the pin is 0.59.0, where both
   strings exist verbatim.
7. **Claude Code 2.1.322 may act while a foreground command runs.** Its
   wording list has "Command was moved to the background (ID: …) so that a
   message that arrived while it was running can reach you": a notice arriving
   during a foreground Bash call moves the call to the background, and the
   model reads the notice at once. The capability record says the opposite
   for 2.1.140–2.1.332
   (`VerifiedStreamWatchContract.acts_during_foreground_command = false`).
   Probe CC6 decides; if it shows the move, that row is stale for 2.1.322 and
   is recorded as an issue. Until then the probes keep every foreground call
   clear of a notice, so the move is never taken for a bound being hit.

## Probes (BG1 D2)

Each probe is a scenario in `tests/scenarios/agent-background/<agent>/`, run
against the real binary with `LlmMockServer` scripting the tool calls. Its
observation is the session file's tool result, the process table, and the
descriptors of the command and of its relay.

| Id  | Agent       | Scripted call                                                                                     | Expected observation                                                                                                                                                                                                                                                                                         |
| --- | ----------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| CC0 | Claude Code | Bash `for i in $(seq 180); do echo t$i; sleep 1; done`, no `timeout`                              | the timeout lead sentence naming 120 s, about 120 s after the call; the process lives on                                                                                                                                                                                                                     |
| CC1 | Claude Code | Bash `run_in_background: true`, `sleep 60; echo done`                                             | "Command running in background with ID: … Output is being written to: `<path>`."; the process lives on                                                                                                                                                                                                       |
| CC2 | Claude Code | Bash `for i in $(seq 60); do echo t$i; sleep 1; done`, `timeout: 3000`                            | the timeout lead sentence; the process lives on; its later lines reach the model in no notice                                                                                                                                                                                                                |
| CC3 | Claude Code | as CC2, `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1`                                                  | "Command timed out after 3s"; the process group is gone                                                                                                                                                                                                                                                      |
| CC4 | Claude Code | Bash `sleep 20` with `timeout: 3000`                                                              | killed, not backgrounded                                                                                                                                                                                                                                                                                     |
| CC5 | Claude Code | as CC1 with `sleep 5; exit 7`                                                                     | a `<task-notification>` naming the call, `<status>failed</status>`, "failed with exit code 7" (observed 2026-12-20)                                                                                                                                                                                          |
| CC6 | Claude Code | Monitor `for i in 1 2 3; do echo ev$i; sleep 2; done` beside a foreground Bash `sleep 10`         | no event inside the Bash result; the events arrive after it                                                                                                                                                                                                                                                  |
| CC7 | Claude Code | Bash `readlink /proc/$$/fd/0 /proc/$$/fd/1; tty`, foreground and in the background                | no TTY; the reported path versus the command's and the relay's descriptors. Observed 2026-12-20 (2.1.322): standard input is /dev/null; in the foreground too, standard output and error are one task output file (`tasks/<id>.output`) beside the background commands' files, deleted once the call returns |
| CC8 | Claude Code | Bash `for i in $(seq 700); do echo t$i; sleep 1; done`, `timeout: 3600000`                        | the timeout lead sentence naming 600 s, about 600 s after the call (the clamp)                                                                                                                                                                                                                               |
| CX0 | Codex       | `exec_command` `sleep 30`, default yield                                                          | the header template with "Process running with session ID" after about 10 s; the process lives on                                                                                                                                                                                                            |
| CX1 | Codex       | `exec_command` `sleep 60`, `yield_time_ms: 2000`                                                  | the header template with "Process running with session ID"; the process lives on                                                                                                                                                                                                                             |
| CX2 | Codex       | `exec_command` `sleep 45`, `yield_time_ms: 600000`                                                | Wall time about 30 s (the clamp); the process lives on                                                                                                                                                                                                                                                       |
| CX3 | Codex       | `exec_command` printing a line a second for 8 s, 1 s yield, then no poll                          | neither its later lines nor its exit reach the model or start a turn                                                                                                                                                                                                                                         |
| CX4 | Codex       | `exec_command` printing its descriptors and `tty`                                                 | pipes, no terminal                                                                                                                                                                                                                                                                                           |
| C6  | Codex       | `exec_command` `sleep 45`, execve trace of the shell pid                                          | two execs: the wrapper, then `<shell> -c 'sleep 45'`. Observed 2026-12-20 (CX1, `sleep 180`): the live argv is `<shell> -c <cmd>`                                                                                                                                                                            |
| G2  | Gemini CLI  | `run_shell_command` printing a line a second for 60 s, `is_background: true`; then `echo` with it | which template, and that its pid is the command's; the pid of an exited command; whether the lines reach the model                                                                                                                                                                                           |
| G4  | Gemini CLI  | `test -t 1 && echo tty \|\| echo pipe`, TUI and `-p`                                              | a PTY in the TUI, pipes under `-p`                                                                                                                                                                                                                                                                           |
| G5  | Gemini CLI  | `inactivityTimeout: 5`, foreground `sleep 30`; then the same in the background                    | the cancel text at about 5 s; the background one alive at 10 s                                                                                                                                                                                                                                               |
| GO1 | Goose       | `shell` `(sleep 30; echo late) & echo bgpid:$!`                                                   | returns within 1 s, "Output may be incomplete …"; the job lives on, untracked                                                                                                                                                                                                                                |
| GO2 | Goose       | `shell` `echo start; sleep 10`, `timeout_secs: 2`                                                 | "Command timed out after 2 seconds"                                                                                                                                                                                                                                                                          |
| OC1 | opencode    | `bash` `sleep 20 & echo started`, `timeout: 5000`                                                 | blocks about 5.1 s and ends in the timeout notice                                                                                                                                                                                                                                                            |
| OC2 | opencode    | `bash` `echo a; sleep 10`, `timeout: 1000`                                                        | `<shell_metadata>` with the timeout text                                                                                                                                                                                                                                                                     |

Each scenario's header comment names the source location (path at the tag, or
the bundle function) of the claim it tests, so a disagreement points at what
changed.

Coverage so far: CC0–CC2, CC4, CC5, CC7, CC8, CX0–CX4, C6, G2, G4 and G5
have a scenario and a runner
(`tests/e2e-tests/acp-client-runs-scenario/tests/agent_background_probes.rs`).
CC3 and CC6 have neither yet, and Goose and opencode have no scenario.
Codex now has a CX0 (no yield, the default bound), and CX3 prints while it
runs, so the same run also shows whether output reaches the model. Claims with no
probe, which no BG milestone depends on yet: Claude Code's 45 s stall notice
(BG4 compares against it, and probes it then), Monitor's rate limits, the
30 min background deadline, and Ctrl+B.
