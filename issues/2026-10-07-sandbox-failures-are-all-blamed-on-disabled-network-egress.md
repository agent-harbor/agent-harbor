# Every Linux sandbox launch failure is headlined as "network egress is disabled"

|             |                                                  |
| ----------- | ------------------------------------------------ |
| Status      | in-progress (branch `claude/session-cli-fixes`)  |
| Recorded    | 2026-10-07                                       |
| Observed in | agent-harbor @ 038405d69                         |
| Area        | `crates/ah-cli/src/agent/start.rs` (`sandbox_agent_execution_context`) |

## Observed

Two different failures of a default (sandboxed) `ah session new --agent claude`
launch, both with the same headline:

```text
Error: Failed to execute agent in sandbox; sandbox network egress is disabled. Retry with --allow-network true when the agent must reach an LLM provider, or use --no-sandbox only when host-level access is acceptable
Caused by:
    Process execution failed: sandbox network setup cannot be honoured: slirp4netns, needed for the requested internet access not found on PATH; refusing to run the command without the requested network setup
```

```text
Error: Failed to start TUI session
    1: Failed to spawn agent process: claude-code-acp
    2: No such file or directory (os error 2)
Error: Failed to execute agent in sandbox; sandbox network egress is disabled. Retry with --allow-network true …
Caused by:
    Process execution failed: Child process exited with code 1
```

In the first, egress was **not** disabled — the sandbox was setting up the
uplink to the agent's LLM endpoint and needed `slirp4netns` for it. In the
second the cause was a missing agent binary. Following the advice
(`--allow-network true`) fixes neither.

## Expected

`docs/contributors/how-to-drive-agent-harbor-agentically.md`:

> If output was literally accurate and you still drew a confident wrong
> conclusion from it, that is a defect.

Here the output is not even literally accurate: `sandbox_egress_plan` gives a
default launch `allow_internet: true` with the LLM host allowlisted, while the
headline is chosen from the raw `--allow-network` flag. The headline must
describe the failure, and may mention egress only when the effective plan
really had none.

## Evidence

`sandbox_agent_execution_context(allow_network)` is passed
`extras_effective_allow_network`, not the `SandboxEgressPlan` the sandbox was
actually configured with.
