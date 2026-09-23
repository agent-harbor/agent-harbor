---
title: Agent Hook Composition Evidence for Active Proxy
status: Official documentation reviewed; implementation experiments pending
last_updated: 2026-08-25
---

# Agent Hook Composition Evidence for Active Proxy

## Question

What can Active Proxy learn from agent-native hooks about subprocess protocols,
multiple interested extensions, command and content rewriting, failure behavior,
and configuration authority?

This is a documentation and source-inspection result. It does not claim that
undocumented conflict behavior is stable. The normative design remains in the
standalone public Active Proxy specification.

## Decision summary

The hook systems support the proposed JSON-over-stdio subprocess model, but none
of the reviewed contracts is sufficient as the semantic composition model for
multiple worldview-preserving mutators:

- Codex and Claude Code run matching command hooks concurrently. That is useful
  for independent checks, but one mutator cannot intentionally consume another
  mutator's output.
- Claude Code defines a precedence lattice for permission decisions. This is a
  decision merge rule, not a mutation-order rule.
- Gemini CLI exposes sequential and parallel groups and documents merge rules
  for specific fields. This demonstrates that scheduling and field merge
  semantics must both be explicit.
- Cursor defines configuration-source precedence. This is a useful authority
  model, but source priority should not silently select between two semantic
  rewrites of the same field.

Active Proxy should therefore separate immutable observation, ordered
feed-forward mutation, final validation, and authority enforcement. Its item
transaction should commit once or roll back completely.

## Codex

Primary source: [Codex hooks](https://learn.chatgpt.com/docs/hooks), reviewed
2026-08-25.

Documented:

- matching hooks from multiple files all run;
- multiple matching command hooks for the same event launch concurrently, so
  one cannot stop another from starting;
- `PreToolUse` may allow and provide `updatedInput` for supported tools;
- `PostToolUse` cannot undo an action that already ran;
- hosted tools and some specialized paths do not share complete hook coverage,
  and the documentation describes tool hooks as a guardrail rather than a
  complete enforcement boundary;
- background hooks cannot block, approve, or rewrite.

Not established by the documentation:

- a stable merge rule for multiple concurrent `updatedInput` values;
- complete interception of every agent action surface.

Lesson: use concurrent Codex-style execution only for immutable advisory work.
Active Proxy mutators need a host-owned sequence and cannot delegate its
enforcement boundary to native hooks.

## Claude Code

Primary source: [Claude Code hooks](https://code.claude.com/docs/en/hooks),
reviewed 2026-08-25.

Documented:

- all matching hooks run in parallel and identical handlers are deduplicated;
- `PreToolUse.updatedInput` replaces the entire input object, so unchanged
  fields must also be returned;
- multiple permission decisions use `deny > defer > ask > allow` precedence;
- `PostToolUse` occurs after execution and cannot undo side effects;
- `CwdChanged` may persist environment changes for later Bash commands through
  `CLAUDE_ENV_FILE`, and the documentation calls out direnv-style directory
  environment management.

Not established by the documentation:

- a feed-forward order or stable semantic merge for multiple concurrent
  `updatedInput` objects.

Lesson: copy the explicit blocker-precedence idea, but keep it distinct from
mutation order. A `CwdChanged` integration may replace the direnv wrapper for a
qualified Claude Code profile; both mechanisms must not rewrite the same action.

## Gemini CLI

Primary source:
[Gemini CLI hooks reference](https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/reference.md),
reviewed 2026-08-25.

Documented:

- command hooks exchange JSON on stdin/stdout and reserve stderr for diagnostics;
- exit code 2 blocks, while other nonzero exits warn and continue;
- a hook group chooses sequential or parallel execution;
- `BeforeTool.hookSpecificOutput.tool_input` merges with and overrides model
  arguments;
- `BeforeToolSelection` unions multiple allowlists and explicitly makes `NONE`
  dominate other modes;
- `AfterModel` runs per response chunk and a replacement changes only that chunk.

Not established by the reference:

- whether a later hook in a sequential group receives the earlier hook's
  rewritten tool input, rather than the same original event input;
- a generic merge algebra applicable to every modifiable field.

Lesson: protocol framing and selectable scheduling are useful precedents. The
explicit allowlist-union rule is the stronger lesson: every multi-contributor
field needs its own merge algebra. Active Proxy avoids per-chunk plugins because
it must validate and re-encode one complete logical item.

## Cursor

Primary source: [Cursor hooks](https://prod.cursor.com/docs/hooks), reviewed
2026-08-25.

Documented:

- hook commands are spawned processes that exchange JSON;
- all matching hooks from all configuration sources run;
- conflicting responses merge by source priority: Enterprise, Team, Project,
  then User;
- `preToolUse` may provide `updated_input`;
- `postToolUse` may replace MCP output and add context, but does not expose a
  general post-execution rewrite for every tool output;
- `afterFileEdit` is a separate post-write lifecycle surface.

Not established by the documentation:

- a safe semantic merge for two same-authority or same-target `updated_input`
  transformations.

Lesson: use configuration precedence to enforce the policy floor and ownership,
not as a last-writer-wins algorithm. An `afterFileEdit` formatter is visible
post-execution automation; it cannot establish that the model emitted the
formatted bytes before the write.

## Existing Agent Harbor hook overlap

The current
[Claude Code hook handler](../../../crates/ah-agents/src/claude_code/hooks.rs)
builds an observed timeline from `PostToolUse` and `SessionEnd`; it recognizes
`PreToolUse` but does not parse it into a mutation path. The current
[Codex rollout hook handler](../../../crates/ah-agents/src/codex_session/hooks.rs)
is likewise an observation/capture integration. These paths are complementary
to Active Proxy and should stay non-mutating unless a separate design explicitly
changes their contract.

| Desired behavior                                          | Preferred owner                                        | Native-hook relationship                                                                       |
| --------------------------------------------------------- | ------------------------------------------------------ | ---------------------------------------------------------------------------------------------- |
| Correct provider-emitted command before the agent sees it | Active Proxy                                           | Equivalent `PreToolUse` rewrite disabled or audit-only                                         |
| Enforce direnv for one qualified client session           | Exactly one of Active Proxy or a native lifecycle hook | `CwdChanged` may be better for Claude Code, but not simultaneously with command wrapping       |
| Format complete content before a whole-file write         | Active Proxy                                           | Native post-write formatter disabled for the same target or recorded as a separate side effect |
| Audit actual tool input/result                            | Native hook or command router                          | Compare with the committed Active Proxy ledger; mismatch demotes correction                    |
| Approval, deny, or environment lifecycle policy           | Native hook and host policy                            | Must not silently mutate an Active Proxy-owned field                                           |

## Open empirical work

Before qualifying any client profile:

1. Install two native mutating hooks and capture their actual input, completion
   order, merged result, transcript, and next request. Do not infer the result
   from documentation that specifies only scheduling or permission precedence.
2. Verify whether the client transcript records model-original, native-rewritten,
   or effective tool input for each hook surface.
3. Verify whether Active Proxy can observe and bind the final effective input
   before execution.
4. Exercise Active Proxy and an equivalent native hook together and prove the
   ownership conflict is rejected or demoted rather than double-wrapped.
5. Exercise a native post-write formatter and prove it is recorded as a separate
   action instead of attributed to the provider response.
