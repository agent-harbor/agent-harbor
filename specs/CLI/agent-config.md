# AH CLI: Shared Agent Configuration

[← Back to CLI Overview](README.md)

---

<!-- cspell:words xhigh -->

## 26) Shared Agent Configuration (`ah agent-config`, `--show-agent-config`)

> **Status:** ☐ Implemented by SAC-M2 of
> [2026-12-04-Shared-Agent-Configuration.milestones.org](../../milestones/2026-12-04-Shared-Agent-Configuration.milestones.org)
> (`crates/ah-cli/src/agent_config_launch.rs`, translator
> `crates/ah-agents/src/agent_config/`); awaiting approval of the SAC-M2 spec
> changes.

Commands that show what the `[agent-config]` section
([Shared Agent Configuration](../Shared-Agent-Configuration/README.md)) delivers
to an agent. The keys themselves are set with [`ah config`](config.md); the
layer each item came from is shown by `ah config <key> --explain`, and the
consent state of each security-critical value by `ah config --explain-security`.

Both commands print the **launch report** the spec defines
([Capability facets and the launch report](../Shared-Agent-Configuration/README.md#capability-facets-and-the-launch-report)):
one line per item or setting, with `delivered`, `partial` and what is lost, or
`unsupported` and the reason, and the native name a command or subagent gets
in the agent (for example `/git:summary` in Gemini CLI). Values withheld for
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
                        one (whose `--version` is probed, except ZCode's,
                        which is never probed because a probe may open its
                        GUI); a capability facet is per agent version.
  --home-isolation <M>  `isolated` (default) or `host`: the home the launch
                        would run the agent with, which decides the delivery
                        locations (a `host` home is never written).
  --repo <PATH>         The repository whose layers are resolved. Default: the
                        repository of the current directory.
  --config <PATH>       An additional configuration file, as for every command.
  --json                The report as JSON: `{"agent", "agent_version",
                        "items"}`, one item object per line with `key`,
                        `kind`, `result` (`delivered` | `partial` |
                        `unsupported` | `withheld` | `ignored`), `detail`,
                        `native_name`, `layer` and `required`.
```

`--repo`, `--config` and `--json` are `ah`'s global options. A configured
`key` is `agent-config.<section>.<name>`; an Extension's piece is
`extensions.<extension>.<section>.<name>`.

Example:

```text
$ ah agent-config preview --agent gemini
agent-config launch report for gemini (0.68.0):
  command git:summary               partial      /git:summary  shell: the agent asks before running it unless the session auto-approves, and appends a `[Shell command … terminated by signal 0]` note to the output  (user layer (/home/u/.config/agent-harbor/config.toml))
  command review                    unsupported  missing feature `positional`: Gemini CLI has no positional placeholder  (user layer (/home/u/.config/agent-harbor/config.toml))
  permission deny shell(git push*)  delivered    toolName=run_shell_command commandRegex=git push  (user layer (/home/u/.config/agent-harbor/config.toml))
```

### `ah <agent> --show-agent-config`

```text
ah <agent> --show-agent-config [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Accepted by every direct launcher (`ah claude`, `ah codex`, …; see
  direct-launchers.md) and by `ah agent start`. Print the launch report of the
  [agent-config] section for this launch before the agent starts, then launch
  as usual. The same report is recorded with the session, and carried in the
  session's events when the launch has an event channel, whether or not the
  flag is given.
```

`--show-agent-config` changes nothing about the launch itself: the report is
the one the launch computes anyway, printed to standard error. With
`--non-interactive`, a launch whose report lists values withheld for consent
proceeds without them, as it does without the flag. Every launch with an
`[agent-config]` section or an Extension piece records the report, as the
`--json` object, in `agent-config-report.json` in the session's recording
directory, and a launch with a session event channel (a task manager socket)
also sends it as an `info` `log` session event with tool execution id
`ah-agent-config-report`. A launch with an undeliverable `required = true` item fails before
the agent starts, and its error carries the report.

### ah agent-config managed-home

> **Status:** ☐ Planned by SAC-M17 of
> [2026-12-04-Shared-Agent-Configuration.milestones.org](../../milestones/2026-12-04-Shared-Agent-Configuration.milestones.org);
> [status:proposed].

```text
ah agent-config managed-home sign-in <AGENT>
ah agent-config managed-home remove <AGENT>
```

Creates and removes the managed home of a GUI application
([Shared Agent Configuration § An opt-in managed home for the GUI applications](../Shared-Agent-Configuration/README.md#an-opt-in-managed-home-for-the-gui-applications)).
`<AGENT>` is `cursor` or `antigravity`, or one of their aliases; any other
agent is a usage error. Both commands are refused when standard input is not
a terminal or when they run inside an Agent Harbor session, as
`--managed-home` is, and on Linux and Windows (`unsupported-platform`).

- `sign-in` creates the agent's managed home
  (`<state root>/managed-homes/<agent>/`, owner-only; an existing one is
  reused) and opens the application on it with no workspace, for the user to
  sign in. It holds the managed home as a session does until that
  application instance quits, and is refused while the user's own instance
  of the application runs (`own-instance-running`) or another session holds
  the home (`busy`). For Cursor it prints the names of the extensions the
  user's own Cursor has, for the user to install by hand; it copies nothing.
- `remove` deletes the managed home without following a symbolic link, after
  the user confirms that they signed out in the application. It is refused
  while a session or a sign-in holds the home (`busy`), so the user signs
  out and quits the application before running it.

### ah agent-hook run

> **Status:** ☐ Implemented by SAC-M5 (`crates/ah-cli/src/agent_hook.rs`, the
> shim library `crates/ah-agents/src/agent_config/hooks/shim.rs`); awaiting
> approval of the SAC-M5 spec changes.

```text
ah agent-hook run --session <SNAPSHOT> --digest <SHA256> <HOOK-ID>

DESCRIPTION
  The hook shim of Shared Agent Configuration (../Shared-Agent-Configuration/Hooks.md).
  Agent Harbor registers it in the launched agent's own hook configuration,
  one entry per hook; the agent runs it, not the user. It reads the agent's
  native hook payload on standard input, translates it into the neutral
  payload, runs the hook's command with it, and answers in the agent's
  native form: exit status 2 with the reason alone on standard error for a
  deny, exit status 0 otherwise. Where an agent documents a JSON answer the
  shim writes it on standard output too: Cursor CLI's and Copilot CLI's deny
  beside exit status 2, and Antigravity CLI's deny and allow (`{}`) with
  exit status 0.

  The hook's command, matcher, timeout and on-failure policy are read from
  the session's hook snapshot, which the launch wrote after the consent gate,
  never from the live configuration. A snapshot whose digest is not DIGEST is
  refused (the answer is a deny), so an edit made during the session cannot
  change what a hook runs.

OPTIONS
  --session <SNAPSHOT>  The session's hook snapshot
                        (`<AH_HOME>/agent-config/sessions/<id>/hooks/session.json`).
  --digest <SHA256>     The snapshot's digest, `sha256:<hex>`, as the
                        registration carries it.
```

`HOOK-ID` is the hook's `id`. The command runs on the argv fast path, before
the configuration, logging and the runtime are set up, so nothing but its
answer reaches its standard error (`AH_HOOK_FAST_PATH=0` sends it down the
ordinary path, which runs the same code).
