# OpenCode 1.19.5 — plugin hook capture observations

Recorded 2026-12-04 on a Linux workstation. Real agent, real model: the free
`opencode/big-pickle` model, which needs no credential. Nothing was copied
from the operator's home.

OpenCode has no command hooks: hooks are functions exported by a JS/TS
plugin. The fixtures here are the **arguments OpenCode passed to the plugin
functions**, serialized as `{"input": ..., "output": ...}` (the plugin logged
each call as one compact JSON line, pretty-printed when the log was split
into these files; for `event` there is only `input`). There is no exit
status: a `tool.execute.before` handler denies by **throwing**.

## Setup that worked

- `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`,
  `XDG_STATE_HOME` inside a fresh `mktemp -d`.
- Plugin `$XDG_CONFIG_HOME/opencode/plugins/ah-capture.ts`
  (`registration.plugin.ts`), loaded with no registration in `opencode.json`
  and no trust step.
- On first use OpenCode installed `@opencode-ai/plugin@1.19.5` into the
  config directory (`package.json`, `node_modules/`); that first run spent
  about two minutes loading config and then made no progress before the 180 s
  timeout. Every
  later run started in about a second.
- `opencode run -m opencode/big-pickle --format json "<prompt>"`.

## Hooks observed

`chat.message` (user prompt; `output.message` + `output.parts`),
`tool.execute.before` (`input: {tool, sessionID, callID}`, `output: {args}`) x2,
`shell.env` (before the allowed bash call), `tool.execute.after`
(`input` adds `args`; `output: {title, metadata, output}`), and the `event`
bus: `session.created`, `session.status`, `message.*`, `session.diff`,
`session.idle`, `catalog.updated`, `plugin.added`, ... (only
`session.created` and `session.idle` are saved). `permission.ask` and
`command.execute.before` were registered and did not fire.

Tool name is OpenCode's native `bash`; `args` is `{"command": ...}`.

## Deny (throw in tool.execute.before)

- The tool did **not** run.
- The tool part moved to `status: "error"` with `error` equal to the thrown
  Error's message (`event.message.part.updated.tool-denied.json`).
- The model saw the message, quoted it, and ran the fallback command.
