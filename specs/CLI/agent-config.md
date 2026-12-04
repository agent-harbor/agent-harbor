# AH CLI: Shared Agent Configuration

[← Back to CLI Overview](README.md)

---

<!-- cspell:words xhigh -->

## 26) Shared Agent Configuration (`ah agent-config`, `--show-agent-config`)

> **Status:** ☐ Interface only (SAC-M1). The behaviour is implemented by
> SAC-M2 of
> [2026-12-04-Shared-Agent-Configuration.milestones.org](../../milestones/2026-12-04-Shared-Agent-Configuration.milestones.org).

Commands that show what the `[agent-config]` section
([Shared Agent Configuration](../Shared-Agent-Configuration/README.md)) delivers
to an agent. The keys themselves are set with [`ah config`](config.md); the
layer each item came from is shown by `ah config <key> --explain`, and the
consent state of each security-critical value by `ah config --explain-security`.

Both commands print the **launch report** the spec defines
([Capability facets and the launch report](../Shared-Agent-Configuration/README.md#capability-facets-and-the-launch-report)):
one line per item or setting, with `delivered`, `partial` and what is lost, or
`unsupported` and the reason, and the native name a command or subagent gets
in the agent (for example `/prompts:review` in Codex). Values withheld for
consent, refused under a third-party grant, or ignored (a `ui` key from a
repository layer) are listed with the reason.

### ah agent-config preview

```text
ah agent-config preview --agent <AGENT> [OPTIONS]

DESCRIPTION
  Resolve the [agent-config] section for a task in the current repository (or
  --repo) and print the launch report for AGENT, without launching anything:
  nothing is written, no agent home is created, and no consent is asked for or
  recorded. Exits non-zero when an item marked `required = true` cannot be
  delivered, as the launch would.

OPTIONS
  --agent <AGENT>       The agent, as `ah <agent>` and `--agent` spell it
                        (claude, codex, gemini, cursor-cli, …). Required.
  --agent-version <V>   Report for this agent version instead of the installed
                        one; a capability facet is per agent version.
  --repo <PATH>         The repository whose layers are resolved. Default: the
                        repository of the current directory.
  --config <PATH>       An additional configuration file, as for every command.
  --json                The report as JSON: one object per item with `key`,
                        `kind`, `result` (`delivered` | `partial` |
                        `unsupported` | `withheld` | `ignored`), `detail`,
                        `native_name` and `layer`.
```

Example:

```text
$ ah agent-config preview --agent codex
command review            delivered   /prompts:review        (user layer)
command git:summary       unsupported shell expansion        (repo layer)
subagent test-writer      partial     tools: no per-agent tool list
permissions.deny          delivered   2 rules
effort                    delivered   model_reasoning_effort = "xhigh" (max)
```

### `ah <agent> --show-agent-config`

```text
ah <agent> --show-agent-config [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Accepted by every direct launcher (`ah claude`, `ah codex`, …; see
  direct-launchers.md) and by `ah agent start`. Print the launch report of the
  [agent-config] section for this launch before the agent starts, then launch
  as usual. The same report is carried in the session's events whether or not
  the flag is given.
```

`--show-agent-config` changes nothing about the launch itself: the report is
the one the launch computes anyway. With `--non-interactive`, a launch whose
report lists values withheld for consent proceeds without them, as it does
without the flag.
