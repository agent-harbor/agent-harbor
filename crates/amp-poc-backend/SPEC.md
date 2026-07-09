# Amp thread-actor WS protocol — reconstructed spec (first-hand from SEA binary JS)

Source binary (Bun SEA, not stripped):
`/nix/store/607rndf6wsav0kw17garp6wkhwhzsxsa-amp-cli-0.0.1782120930-g64087b/libexec/amp-cli/amp`
Extracted strings: `/tmp/amp-poc/amp.strings` (267k lines). The RivetKit client + amp
thread-actor protocol live on two giant minified lines (242400 = rivetkit client,
245277 = amp thread-actor Zod schemas), split for reading into
`/tmp/amp-poc/rivetkit_split.js` and `/tmp/amp-poc/threadactor_split.js`.

## Big picture (verified)

amp is a thin client. Inference + tool orchestration + approval state run in a
server-side RivetKit "thread actor". amp reaches it over a WebSocket. **Crucially,
amp uses RivetKit's RAW websocket path (`/websocket/`), NOT the engine `/connect`
path.** On the raw path the RivetKit guard/gateway is a transparent tunnel — the
wrapper class `wE$` just forwards frames (`send(H){this.#H.send(H)}` and re-emits
`open/message/close/error` unchanged). There is **no BARE engine framing** on amp's
thread path. The engine tagged-union decoder (`Init`/`ActionResponse`/`Event`/`Error`,
BARE-encoded, class near byte 0 of the threadactor line, methods `#y`/`#z`/`#k`) is a
*different, unused-for-thread* transport.

The amp thread-actor transport class is `jT` (byte 76552). It sets
`threadActorTransport ?? "json-rpc"` (default json-rpc). Its outbound path:
`send(H){ this.sendRaw(JSON.stringify(H)) }` and `sendRaw(H){ ... this.ws.send(H) }`.
Its inbound path: `handleWebSocketMessage(H,$)`:

```
if (typeof $ === "string") { if ($ === "pong") return; this.onRawMessage($) }
else if ($ instanceof ArrayBuffer) this.onRawMessage(new TextDecoder().decode($))
```

=> **Every thread-actor frame is UTF-8 JSON text.** App-level keepalive is the literal
string `"ping"` (client→server) answered by literal `"pong"` (server→client), NOT WS
control frames. `onRawMessage` parses JSON three ways (functions `cc$`/`Sc$`/`BS$`):

1. JSON-RPC response: `{ id, result?, error? }` (no `method`).
2. JSON-RPC notification: `{ method, params }` → normalized to `{ type: method, ...params }`.
3. Direct object: `{ type, ... }` (also accepts arrays of these).

So the server may send server→client events either as `{type:"delta",...}` directly
or `{method:"delta", params:{...}}`. Client→server messages are sent as JSON-RPC
requests `{ jsonrpc:"2.0"? , id, method, params }` when `request()` is used (needs a
response), or plain notifications otherwise.

## HTTP bootstrap (all under AMP_URL; Authorization: Bearer <any>)

1. `POST /api/internal?getUserInfo` → `{ ok:true, result:{ email, features, team, ... } }`
   (email/features/team TOP-LEVEL on result). Use `auth-bypass-user@example.com`.
2. `POST /api/internal?loadPlugins` → `{ ok:true, result:[] }`.
3. `POST /api/thread-actors` body `{executorType:"local-client",agentMode:"smart"}` →
   MUST return `{ threadId, wsToken, ownerUserId, threadVersion:<number>, usesDtw?,
   usesThreadActors?, executorType?, agentMode? }`. amp throws if threadId/wsToken
   missing or ownerUserId missing or threadVersion not a number.

## RivetKit engine endpoint / metadata / gateway URL

RivetKit client base endpoint = `<AMP_URL origin>` with `pathname="/actors"`. Then:

4. `GET /actors/metadata?namespace=default` → `{ clientEndpoint, clientNamespace?,
   clientToken? }`. `clientEndpoint` overrides where amp dials the gateway WS
   (`this.#H.endpoint = $.clientEndpoint`). Return `clientEndpoint` = the same
   AMP_URL/actors base so amp keeps dialing us.

5. Gateway WS upgrade (the raw path, built by `EE$`→`openWebSocket`→`yE$`):
   `GET /actors/gateway/threadActor/websocket/?rvt-namespace=default&rvt-method=get&
   rvt-key=<threadId>&rvt-skip-ready-wait=true`  (method=get; getOrCreate adds
   rvt-runner/rvt-input/rvt-crash-policy). Connection params (`{apiKey, threadId,
   executorClientId, transport:"json-rpc"}`) ride as WS subprotocols, not query on this
   path. `rvt-input` may also carry them base64url.

   **WS subprotocols requested by amp** (function `rlH`, constants confirmed):
   - `rivetkit`                              (NC$)
   - `rivet_encoding.bare`                   (wC$ + encoding; hardcoded "bare")
   - `rivet_skip_ready_wait`                 (kC$, present because skipReadyWait:true)
   - `rivet_conn_params.<urlencoded JSON>`   (bC$ + encodeURIComponent(JSON.stringify(params)))
   (target/actor/token subprotocols only added when directActorId is set — not here.)

   The server MUST accept the upgrade. Echoing the `rivetkit` subprotocol in
   Sec-WebSocket-Protocol is the safe choice. After upgrade the socket is a transparent
   JSON text channel — no engine Init required for `jT` (it has no Init logic; it
   becomes "connected" on socket open, then flushes its queued frames).

## Thread-actor message set (Zod schemas, decoded from line 245277)

Client→server (`client_*` and `executor_*`), examples:
- `executor_connect { type, clientId, handshakeSeq?, capabilities, executorType? }`
- `executor_tools_register { type, tools:[...] }`
- `executor_tools_bootstrap_complete { type, ok, error? }`
- `executor_environment_snapshot { type, environment }`
- `executor_tool_lease_ack { type, toolCallId }`
- `executor_tool_result { type, toolCallId, run, workspaceChanged? }`
- `client_append_user_msg { type, content, messageId, agentMode?, ... }`
- `client_tool_approval_response { type, toolCallId, accepted, input? }`  ← the approval answer

Server→client events (union `Nl`), examples we care about:
- `tool_approval_queue { type, approvals:[ approval ] }`  ← triggers the native TUI
- `executor_tool_lease { ... }` / `executor_tool_lease_revoked { type, toolCallId, reason }`
- `executor_tool_approval_response { type, toolCallId, accepted, input? }`
- `delta { type, messageId, role:"assistant", blocks?, state, ... }`
- `message_added` / `message_updated { type, message, seq }`
- `executor_status { type, status, ... }`
- `inference_tools { type, ... }`
- `agent_state`, `thread_settings`, `error`, `queued_messages`, `observers`, etc.

The client's approval-answer path once the local TUI resolves is
`client_tool_approval_response { toolCallId, accepted, input:{askAnswers?, denyFeedback?} }`.

## POC round-trip plan (to make the native "Approval Required" TUI render)

The local approval dialog (`ui.select` → title "Approval Required") fires when the
client observes `pendingApprovals`/`toolApprovalQueue$`, populated by a server→client
`tool_approval_queue` event carrying an approval whose permission resolves to "ask".
So the POC server must, after the client sends its user message and the mock-LLM turn
yields a tool_use, push `tool_approval_queue`. When the client answers with
`client_tool_approval_response {accepted:true}`, the server continues the turn (runs
the tool / marks the marker) and emits the resulting message/delta so amp shows it.

Exact shape of the `approval` object (YlH) and the executor tool-lease dance still need
to be pinned during live iteration by logging amp's first frames; the schemas above give
the field names. Iteration is driven against a real PTY amp with `--log-level debug` and
`AMP_LOG_FILE` so amp's own `[thread…]`/rivetkit debug lines reveal any shape mismatch.

## UPDATE — findings from live iteration against real amp (build g64087b)

This amp build is NEWER than the earlier probe and adds a **userActor** gate:

1. **Two-actor architecture.** Before any thread actor, amp connects to a
   per-user **userActor** via the RivetKit engine **`.connect()`** path
   (`GET /actors/gateway/userActor/connect?rvt-namespace=default&rvt-method=get&rvt-key=<userId>`),
   which is **BARE-framed** (NOT the raw JSON `/websocket/` path). This is a hard
   gate: amp retries forever (`ThreadClientConnectionError` / code 1006) until it
   succeeds, and never creates the thread actor while it's down.

2. **RivetKit engine wire (fully reconstructed & IMPLEMENTED).** Each frame is
   `serializeWithEmbeddedVersion`: **`[u16 LE version][BARE body]`** (version 1 here).
   Body is a tagged union:
   - ToClient: 0 `Init{actorId:str,connectionId:str,connectionToken:str}`,
     1 `Error{group,code,message,metadata:opt<data>,actionId:opt<u64>}`,
     2 `ActionResponse{id:u64,output:data}`, 3 `Event{name:str,args:data}`
   - ToServer: 0 `ActionRequest{id:u64,name:str,args:data}`,
     1 `SubscriptionRequest{eventName:str,subscribe:bool}`
   BARE primitives: tag/bool = 1 byte; string/data = uvarint(len)+bytes; u64 = LEB128
   varint; `args`/`output`/`metadata` are BARE `data` blobs (app-level CBOR — an
   empty array is CBOR `0x80`). Implemented in `src/bare_engine.rs` (unit-tested).
   The WS subprotocol constant is **`rivet`** (not "rivetkit"): amp requests
   `[rivet, rivet_encoding.bare, (rivet_skip_ready_wait), rivet_conn_params.<urlenc JSON>]`.
   On connect: server sends `Init`; amp then sends `SubscriptionRequest
   threadStatusUpdated` and `ActionRequest getRecentThreads` — reply with
   `ActionResponse{output: cbor []}` and amp proceeds.

3. **First-run welcome.** Interactive amp shows a "Welcome to Amp / Space to
   continue" splash that must be dismissed (Space) before the prompt is usable.

4. **Thread actor = raw JSON** (as originally decoded): amp creates it via
   `POST /api/thread-actors` (still present) then `threadActor.get([tid],{params}).webSocket("/")`
   with `transport:"json-rpc"`. Frames are UTF-8 JSON. Confirmed live: amp sends
   `executor_connect` (JSON-RPC request), `client_update_thread_settings`,
   `client_resume`, `executor_environment_snapshot`, and (after bootstrap)
   `executor_tools_register`, `executor_guidance_snapshot`, `executor_skill_snapshot`,
   `executor_tools_bootstrap_complete`, and finally **`client_append_user_msg`** with
   the user's text.

5. **Server→client frames MUST carry `jsonrpc:"2.0"`.** JSON-RPC *responses* without
   it are dropped ("Failed to decode received server message") and the executor
   bootstrap stalls. The response to the `executor_connect` REQUEST *is* the
   `executor_connected` payload (`{executorId, registeredToolCount, guidanceInventory,
   resumeBootstrap, rejectedTools}`) — amp reads `C.guidanceInventory`/`C.resumeBootstrap`
   off the RPC result.

6. **Approval object schema (YlH), corrected & schema-valid live:**
   `{ id:str, toolCallId: "TU-<...>" (template literal!), toolName:str,
   args:record, reason?:str, context: "thread"|"subagent", timestamp:number }`.
   Sent inside `tool_approval_queue{approvals:[...]}`. With the wrong shape amp
   silently drops the whole frame (Zod). We got this accepted with zero decode
   failures.

### RESOLVED — how the native dialog is actually rendered (verified first-hand)

The earlier "observer-readiness" theory was a RED HERRING. The single shared
thread-client resolves `role="executor"` and `oc$` (`transport.state==="connected"
&& role===requiredRole`) → `ready=true`; the `[observer]` logger is just the UI's
`Kg` callbacks subscribed to that ONE session — there is no second observer WS, and
`connectionReady` does become true. The dialog never rendered for THREE separate
reasons, each fixed:

1. **Wrong surface.** `tool_approval_queue`→`toolApprovalQueue$`/`pendingApprovals`
   feeds the OBSERVER's read-only view of a *remote* executor's approvals; it does
   NOT drive the native modal. The native `ui.select({title:"Approval Required",
   options:["Allow Once",…]})` (`T$L`) is fired by amp's LOCAL executor permission
   gate `B$L`, registered as `H.on("tool.call", …)`. So the server must make amp's
   executor RUN a tool. The correct server→client event is **`tool_lease`** (schema
   `U1$`: `type`, `toolCallId`=`TU-`+22 alnum, `toolName`, `args`, `messageId`=`M-`+
   22 alnum). amp then `handleToolLease`→`invokeTool`→`tool.call`→permission gate.

2. **Events were dropped by the inbound parser.** amp's `onRawMessage` runs `cc$`
   FIRST: any frame WITHOUT a `method` field is treated as a JSON-RPC *response* and
   dropped (no matching pending id). Raw `{type:…}` events therefore never reach
   `handleServerMessage`. Server→client events MUST be JSON-RPC **notifications**
   `{jsonrpc:"2.0", method:"<type>", params:{…}}` so `Sc$` routes them through
   `Nl.safeParse({type:method, …params})`.

3. **amp auto-runs tools by default.** "Amp runs tools and commands without asking."
   The permission must resolve to `ask`, so the driver's amp settings add
   `amp.permissions:[{tool:"Bash", action:"ask"}]`.

With all three fixed, real amp (build g64087b) renders the native
`╭─ Approval Required ─╮` box (`Bash: touch <marker>`, options `‣ Allow Once` /
`Reject with feedback` / `Allow All …`); answering "Allow Once" makes amp RUN the
gated Bash tool itself (the marker lands) and send `executor_tool_result
{status:"done"}`. Reproduce: `direnv exec . bash crates/amp-poc-backend/run.sh`
(then inspect `/tmp/amp-poc/amp.cap` + `framelog.jsonl`). The e2e that asserts the
whole round-trip from the decoded recording is
`crates/amp-poc-backend/tests/real_amp_approval_roundtrip.rs`.
