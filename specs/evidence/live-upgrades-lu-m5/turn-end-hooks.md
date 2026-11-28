# Turn-end signals against the scenario mock (version probe)

Measured 2026-11-09 in the lab (`lab/idle-prompt-lab.sh`, scratch homes, private
tmux socket, scenario mock `llm-api-proxy test-server`), with a script that
appends its arguments to a marker file as the hook command. The probe wires the
same configuration Agent Harbor installs (`ah-agents`
`notification_capability::install_turn_hooks`, Claude Code's
`snapshot_hook_settings`) and codex's own `notify`.

| Agent | Signal | Where it is configured | Result |
| ----- | ------ | ---------------------- | ------ |
| Claude Code 2.1.312 | `Stop` hook (`--activity awaiting-input`) | `$CLAUDE_CONFIG_DIR/settings.json` | fires at the turn's end |
| codex 0.165.0 | `notify` (`agent-turn-complete`) | `$CODEX_HOME/config.toml`, top-level `notify = [program, ...]` | fires; also fires for codex's own title request, so the probe requires the line whose `last-assistant-message` is the scenario's reply |
| grok 1.0.70 | `Stop` / `UserPromptSubmit` | `~/.grok/hooks/agent-harbor-turns.json` | fires, but only when grok reads `~/.grok`: with `GROK_HOME` set the hooks are not read, so the lab keeps grok's config in the home. Hooks make grok ask "Do you trust the contents of this directory?", answered in advance in `~/.grok/trusted_folders.toml` |
| opencode 1.19.4 | root `session.status` plugin | `$XDG_CONFIG_HOME/opencode/plugin/agent-harbor-turns.js` | fires (started, then ended) |
| agy 1.3.5 | `PreInvocation`, `Stop` (and `SessionStart`) | `~/.gemini/config/hooks.json` | **none ran**: agy logs `loaded 1 named hooks from 1 hooks.json file(s)` and the turn completes against the mock, but no hook command was executed, for `SessionStart`, `PreInvocation`, `PostInvocation` and `Stop` alike, with and without JSON on stdout. Not explained there; see "agy: why no hook ran" below. The probe makes no turn-end check for agy: its turn-end signal is not exercisable on this lab, which is weaker than agy having none (its declaration still says `Stop hook`) |

A first attempt to read the opencode plugin from the installer's source
template picked up the rest of the Rust file and wrote broken JavaScript: the
probe uses the installer itself.

## agy: why no hook ran (measured 2026-11-09, lu-m5f)

Re-run on agy 1.3.5 against the mock with the lab's scratch home, once the
terminal had drawn (agy needs about ten seconds before it takes input; a prompt
typed earlier is lost and looks like a turn with no hook):

- `/hooks` in the TUI lists the configured hooks: `PreInvocation  1 hook` and
  `Stop  1 hook`. agy has five hook types (`PreToolUse`, `PostToolUse`,
  `PreInvocation`, `PostInvocation`, `Stop`) and no `SessionStart`, so the
  `SessionStart` entry of the earlier measurement was ignored by design.
- With the group's `"enabled": true` (what the installer writes), the turn
  completes (`Lab reply.` on screen) and no hook command runs. The script used
  only shell builtins and an absolute marker path, so a scrubbed `PATH` or
  environment does not explain it. The group without `"enabled"` was shown only
  to list in `/hooks`; no turn was run with it here.
- `strace -f -e trace=execve,execveat` over a whole run (with `"enabled": true`)
  shows one `execve`,
  agy itself. agy never tries to start the hook command, so the cause is a gate
  inside agy, not a failure to run the script (no sandbox or permission denial).
- The binary carries the fields `enabled_hooks` and `enable_json_hooks` in its
  agent configuration, which the mock gateway does not supply. The CLI shows
  `Enterprise Gateway` as its mode with `AGY_LLM_GATEWAY_URL` set. That a
  gateway-mode session gates hooks behind configuration the gateway sends is the
  best fit, but it is **not shown**: a run without the gateway needs a real
  login, which the lab never does.
- The comment of `~/dotfiles/bin/agent-state-hook` says the hook was checked
  on 2026-10-23 with agy 1.4.4 on a real login, with the same `hooks.json`
  shape for `PreInvocation` and `Stop`. That is a report, not a measurement
  made here (1.4.4 is not installed), but it points the same way: the format is
  right, and the lab's gateway session is what does not run hooks.

So agy's `turn_end_report` stays `ProbeUnavailable` for that check.
