# OpenSpec In Agent Harbor

This repository keeps its existing architecture and product documentation in
[`specs/`](/home/georgizlatarev/code/repos/agent-harbor-1/specs/).
OpenSpec is added here as a lightweight change-management layer for
feature-specific spec deltas and implementation plans.

The intended split is:

- `specs/`: broad, long-lived product and architecture docs
- `OpenSpec/specs/`: compact OpenSpec baselines for capabilities we actively
  want to evolve with OpenSpec
- `OpenSpec/changes/`: per-change proposals, design notes, tasks, and spec
  deltas

This means we do not need to migrate the full `specs/` tree into OpenSpec.
We only mirror the capability areas where structured change review is useful.

Initial brownfield scope:

- `manager-agent`
- `communication-channels`

Suggested next step for the current discussion:

- create `OpenSpec/changes/manager-chat-identity/`
- capture the delta that makes the Manager a conversational workspace identity across
  Telegram, Slack, CLI, and WebUI while remaining stateless per session
