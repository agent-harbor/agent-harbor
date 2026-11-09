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
| agy 1.3.5 | `PreInvocation`, `Stop` (and `SessionStart`) | `~/.gemini/config/hooks.json` | **none ran**: agy logs `loaded 1 named hooks from 1 hooks.json file(s)` and the turn completes against the mock, but no hook command was executed, for `SessionStart`, `PreInvocation`, `PostInvocation` and `Stop` alike, with and without JSON on stdout. Not explained: the binary has an `enabled_hooks` agent-config field, which the mock gateway may not supply. The probe makes no turn-end check for agy: its turn-end signal is not exercisable on this lab, which is weaker than agy having none (its declaration still says `Stop hook`) |

A first attempt to read the opencode plugin from the installer's source
template picked up the rest of the Rust file and wrote broken JavaScript: the
probe uses the installer itself.
