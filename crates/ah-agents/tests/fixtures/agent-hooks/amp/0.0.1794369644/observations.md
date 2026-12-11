# Amp 0.0.1794369644-gb4be3c — plugin hook capture observations (partial)

Recorded 2026-12-04 on a Linux workstation. **Real `amp` binary, scripted
backend**: `AMP_URL` pointed at Agent Harbor's scenario mock
(`llm-api-proxy test-server --agent-type amp`, which mounts an Amp protocol
backend) with a dummy `AMP_API_KEY`. The operator has no Amp login on this
host (no `~/.config/amp`, no `AMP_API_KEY`).

**Partial**: the payload shapes are real, but the deny was **not measured**.
The mock's tool profile for Amp emitted a tool named `Bash`, which this Amp
does not have (its shell tool is `shell_command`), so both calls failed with
`tool "Bash" not found` whatever the plugin answered. A second attempt with a
scenario naming `shell_command` produced no tool call and timed out.

## Setup

- `HOME` and the XDG roots inside a fresh `mktemp -d`; plugin
  `$XDG_CONFIG_HOME/amp/plugins/ah-capture.ts` (`registration.plugin.ts`):
  `export default function (amp) { amp.on(<event>, async (event, ctx) => ...) }`.
- `PLUGINS=all` was set in the environment; whether it is required was not
  tested.
- `amp --dangerously-allow-all --execute "<prompt>" --stream-json </dev/null`.

## Plugin events observed

`session.start` (`{thread: {id}}`), `tool.call`
(`{thread, toolUseID, tool, input}`), `tool.result` (adds `status`, `error`).
Each handler also receives a context object (`ctx`: `system.workspaceRoot`
as a URI object, `system.ampURL`, `system.user`, `thread`, ...), saved beside
the event. Registered but not fired: `agent.start`, `agent.end`,
`changes.prompt`.

## Deny

Not measured (see above). The capture plugin returned
`{action: "reject", message: ...}` for the first call; the binary's default
answer for `tool.call` is `{action: "allow"}`, so `reject` is a guess at the
spelling that this run could not confirm.
