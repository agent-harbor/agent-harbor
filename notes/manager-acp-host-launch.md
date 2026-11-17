# The long-lived ACP agent host: its launch command lines

These are the `ah agent start` command lines with which the Manager's
long-lived ACP host (`crates/ah-rest-server/src/manager_acp_host.rs`) starts
claude-code-acp and agy. They were agreed on 2026-11-16 between inbox6, which
builds the host, and proxy-acp-feed2, which builds the proxy's side, through
agent-upgrades (`specs/Manager-Agent.md` § "The long-lived ACP agent host",
"Start" and "The proxy's side").

## claude-code-acp

```sh
ah agent start \
  --agent acp \
  --acp-agent-cmd <manager.acp-command, e.g. claude-code-acp> \
  --acp-stdio \
  --manager-feed '{"role":"host","state_dir":"<server state>/manager-acp-host/<manager session id>"}' \
  <launch flags as for the proxy-fed baseline: no sandbox, --working-copy in-place,
   --cwd <workspace>, host home isolation, --non-interactive, --model <model>,
   the manager.account projection, request capture on>
```

- **`--agent acp --acp-agent-cmd`** is how `ah agent start` already runs
  claude-code-acp. `egress_agent_software(Acp, cmd)` maps a program whose file
  name starts with `claude` to Claude.
- **`--acp-stdio`** hands the agent's ACP stdio to the host
  (`specs/CLI/server.md`, "ACP stdio").
- **`--manager-feed`, role `host`**, follows the interface agreed with
  proxy-acp-feed (`specs/Manager-Agent.md` § "The proxy's side"). There is one
  state directory per process, and no `baseline_conversation`: the host
  registers the baseline itself after `session/new`.
- **No `--prefix-normalization`**, because claude-code-acp forks get their own
  session ids.
- **Local only.** Fleet mode stays refused for role `host`, because the
  registrations are files on the device.

The proxy's check, built by proxy-acp-feed2, accepts role `host` only with
`--agent acp` whose command maps to Claude. Roles `baseline` and `fork` stay
`--agent claude` only. On the host's side, ☐ role `host` needs `--acp-stdio`.
That check is added once the role lands.

## agy

```sh
ah agent start \
  --agent acp \
  --acp-agent-cmd 'agy acp --disable-telemetry --dangerously-skip-permissions --log-file <capture dir>/agy-acp.log' \
  --acp-stdio \
  --prefix-normalization '{"rules":["agy_conversation_id","agy_fork_notice"]}' \
  <the same launch flags>
```

- **No `--manager-feed`**, because agy's feeds are real model turns and it
  registers nothing.
- **`--log-file` is required.** The host finds agy's language server, which it
  needs for `ForkConversation`, from that log (`AgyLanguageServer::from_log`).
  The capture wrapper sets the endpoint.
- **The agy arm.** proxy-acp-feed2 adds an `agy` → `AntiGravity` arm to
  `egress_agent_software`, together with its `--prefix-normalization` check
  for this launch.
