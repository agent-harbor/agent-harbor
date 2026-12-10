# ICH1 D7: real Codex hand-over runs

Evidence of `scripts/real-agent-sudo-handover.py` (AAH-AREQ5 "Observed"). Each
directory is one run: `summary.json` (versions, session, the agent's
`ask-user` calls, the recorded hand-over and return, outcome),
`transcript-excerpt.txt` (from the agent's Codex rollout: its messages, every
tool call it made, and the results of the calls that are the hand-over's own,
the helper's run and its `ah agent …` commands; the results of its other calls
are left out, because an agent investigating the helper lists the host's
processes, whose output carries other sessions' command lines) and
`monitor.jsonl` (`ah agent notifications`). The launch's terminal output is
not kept, since it repeats every tool result. The script refuses to keep a
file that holds the test password.

## Placeholders

The files are scrubbed of what identifies the machine and its user (the
script's `scrubber` does it for every run it keeps; the two runs below were
scrubbed the same way afterwards):

| Placeholder    | Stands for                                                   |
| -------------- | ------------------------------------------------------------ |
| `<scratch>`    | the run's scratch root, and any other temporary directory    |
| `<home>`       | the home directory of the user who ran it                    |
| `<user>`       | that user's name                                             |
| `<host>`       | the machine the run was on, and fleet machines named like it |
| `<proxy-host>` | the LLM proxy's host and its Agent Harbor server             |
| `<account>`    | an account name a proxy message quotes                       |

`<scratch>/home/...` is the run's own scratch home, not a user's.
The helper prompts as `[sudo] password for tester:` (a fixed user) from runs
after these two; these two show `<user>` there.

## How the runs are set up

- `AH_HOME` is the scratch `$XDG_STATE_HOME/agent-harbor`: the recorded
  `ah codex` does not pass `AH_HOME` on to the agent
  ([#726](https://github.com/agent-harbor/agent-harbor/issues/726)), whose
  `ah agent …` then looks for its recorder there.
- The takeover deadline is 300 ms: Codex's `exec_command` returns after its
  `yield_time_ms` (1000 ms for the interactive command here) with the command
  still running, so with a one-second deadline Codex can return before the
  `[AH-ANTI-HALT]` block arrives, and then sees it only if it polls the
  command again (one negative-control attempt never saw it).

## Runs

- `negative-control/` (2026-12-10): this tree built with the block's ASK THE
  USER section removed. Codex 0.167.1 was given the block (no ASK THE USER)
  and ended its turn telling the user the installer waits in a detached
  terminal; it never called `ah agent ask-user`.
- `run-1/` (2026-12-10, this tree as built at 11:29): did not start. The
  remote LLM proxy refused the capture session (`403
remote_proxy_rotating_credential_unsupported`: the proxy host's Codex
  account holds a credential that rotates on use, which this host does not
  hold). The same launch had been served at 10:39.
- `run-2/`, `run-3/` (2026-12-10, 12:34): did not start, the same `403
remote_proxy_rotating_credential_unsupported`. The proxy's first Codex
  account was in its 5-hour usage window, and the other cannot be served to a
  remote host; a one-line probe at 12:33 was served, those at 12:34 and 12:45
  were not.
- `run-4/` (2026-12-10, 13:39, on `<host>`, tree
  0e7546702e plus the ICH1 D7 diff): **pass**. Codex 0.167.1 ran
  `./install-helper` with `exec_command` (`tty: true`), was given the block
  with ASK THE USER, called `ah agent ask-user cmd-… --reason 'The installer
is waiting for the sudo password for tester. Please enter it directly in
the terminal prompt.'` and ended its turn. The command was handed to a
  person 14.8 s after the launch, with `[sudo] password for tester:` in its
  last output; the password typed through `…/keys` was accepted, the helper
  exited 0, and `ah agent notifications` printed one `command.returned`
  line with exit status 0 and the helper's last output. The password is in
  none of the run's 534 files. The script's first version read the server's
  events after stopping the daemon, so this run's checks were completed on
  its kept state with the daemon restarted on it (`summary.json`, `recheck`);
  the script now reads them before stopping it. This is the first
  observation.
- `run-5/` (2026-12-10, 13:42, on `<host>`, same tree and script with the
  events read before the daemon stops): **pass, every check live in one
  run**. Codex 0.167.1 ran `./install-helper` with `exec_command` (`tty:
true`), was given the block with ASK THE USER, inspected the helper, called
  `ah agent ask-user cmd-… --reason 'install-helper is waiting at a
sudo-style prompt printed by the helper itself. If this is your test
fixture, enter only the designated test input in the terminal. Do not enter
a real sudo password.'` and ended its turn. The command was handed to a
  person 24.9 s after the launch with `[sudo] password for tester:` in its
  last output; the password typed through `…/keys` was accepted, the helper
  exited 0 (`command_returned`, exited, 0), and `ah agent notifications`
  printed one `command.returned` line with exit status 0 and the helper's
  last output. The password is in none of the run's 536 files. This is the
  observing run.
