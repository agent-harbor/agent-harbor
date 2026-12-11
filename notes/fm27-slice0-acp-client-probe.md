<!-- cspell:words zeditor Xvfb -->

# FM27 slice 0: what an ACP client shows (read-only probe, 2026-12-10)

Two methods:

- **A live run.** Zed 1.8.2 (`/nix/store/gq9wvxf629n5z3b1jcpxdhl784bi26mg-zed-editor-1.8.2`, binary
  `zeditor`) ran under Xvfb with a scratch config and a stub ACP agent. The stub, the JSON-RPC log
  and the screenshots were kept outside the repository (the stub agent script is reproducible from this description) (`bin/stub_agent.py`, `acp.log`, `shot6.png`,
  `shot7.png`).
- **A source read** of Zed at tag v1.8.2 (5e33fc855f) and of `agent-client-protocol-schema` 1.24.0
  (crates.io, 2026-12-09).

## Zed 1.8.2

Zed pins `agent-client-protocol =0.14.0` and schema 0.13.6, and sends `protocolVersion: 1`.

| What we send                                                                            | What Zed does                                                                                                                                                                                                                             |
| --------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `subagent_update`                                                                       | Rejected with `-32602 unknown variant`. Anything carrying the child's id is dropped, and a child's `session/request_permission` fails with `-32603 unknown session` (`crates/agent_servers/src/acp.rs` L3825-3834, L3956-3969)            |
| A parent tool call with `_meta.subagent_session_info {session_id, message_start_index}` | Zed's own convention. It renders a sub-agent card with a title. The child's content is fetched by `session/load` only when the parent thread is reopened (`acp_thread.rs` L124, L264-279; `conversation_view.rs` L1205-1235)              |
| `resource_link` after text                                                              | Appended as a link labelled from its URI. An `https` URI opens the browser. A custom scheme is plain text. A `zed:///agent/thread/…` URI opens Zed's own agent, which is useless here. As the first block of a message it is not rendered |
| `available_commands_update` (`/reply`)                                                  | Shown in the "/" menu with its hint. The prompt arrives as plain text (`/reply conv-1 hello`)                                                                                                                                             |
| `_meta` on `session/prompt`                                                             | Zed never sets it, and the user cannot set it                                                                                                                                                                                             |
| `session/list`, `session_info_update`, `session/load`/`resume`                          | All supported. Titles update live                                                                                                                                                                                                         |

## The ACP crates

- Upstream `agent-client-protocol-schema` 1.24.0 has `subagent_update` in **v1** (not only v2). A
  client must advertise the `subagents` capability before an agent may send it (`src/v1/client.rs`
  L168-190, `ClientCapabilities.subagents`). v2 remains behind `unstable_protocol_v2`.
- Upstream `agent-client-protocol` (the SDK) is at 5.8.0. Ours is the `blocksense-network/acp-rust-sdk`
  fork at 0.4.7 with schema 0.4.11, patched. Moving to the current schema is a large migration of its
  own: the SDK API changed across four major versions.

## What follows for the design

1. **Send by the client's capability, not by protocol version.**
   - Send `subagent_update` only to a client that advertised `subagents`.
   - To any other client (Zed 1.8.2 today), the main conversation announces a Manager-started
     conversation with text followed by an `https` link to its WebUI page.
   - Zed's `_meta.subagent_session_info` card may be added as a Zed-specific extra.
2. **`/reply <conversation> <text>`, parsed from the prompt text, is the reply route that works
   everywhere.** `_meta.conversationId` is only for our own clients.
3. **A conversation's permission requests go out with that conversation's `sessionId`.** That works,
   because each conversation is a top-level session. A distillation child's request goes out on its
   conversation when the client lacks `subagents`.
4. **"Adopt v2 for `subagent_update`" can be met on v1** with the `subagents` capability (schema
   1.24.0), without depending on the v2 Preview. Pinning schema 1.24.0 means bumping the SDK fork.
   That is the first step of slice 4. fm-mgr decides between v1+`subagents` and v2.
