# IRC production cutover runbook

This runbook is the operational guide for installing the **Agent
Harbor** IRC integration against a real IRC network (Libera.Chat,
OFTC, EsperNet, or a private corporate IRC daemon) and verifying the
end-to-end inbound PRIVMSG -> mention detection -> agent invocation ->
outbound reply path on production infrastructure.

It doubles as the verification artifact for the IRC-Channel M3
milestone's `irc_e2e_real_network_canary` entry (a manual,
operator-driven test - there is no corresponding automated test, by
design: M1-M3 ship hermetic ergo-subprocess coverage, and the
production cutover is the one path that exercises real IRC network
traffic).

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, IRC at the RFC 2812 + IRCv3 level (CAP
negotiation, SASL PLAIN, channel modes), and basic NickServ
operation on the target network.

## 1. Prerequisites

- An AH server with outbound TCP/6697 (TLS) or TCP/6667 (plain)
  reachability to the target IRC network.
- `chat_org_installs`, `chat_user_bindings`, `chat_room_bindings`,
  `start_token_uses` migrations have run (sanity-check via `sqlite3`
  or `psql`).
- The ergo subprocess used by the test fixture is **not** the
  production target - cutover always lands on a real IRC network or a
  hardened private ergo deployment.
- A reasonably stable nick for the bot (3-9 ASCII alphanumerics on
  most legacy networks; up to 32 on ergo). Many networks reserve
  nicks suffixed with `-bot`, `Bot`, `[bot]` or similar so other users
  can recognize automation; check the network's policy.

## 2. Register the bot at the target network

Most public IRC networks require account registration via NickServ
before SASL PLAIN authentication will accept the bot's credentials.

### 2.1 Libera.Chat (recommended for open-source projects)

1. Open a temporary client (e.g. `irssi`, `weechat`, or
   `tinyirc`) and connect to `irc.libera.chat:6697` with TLS.
2. Send `NICK <bot-nick>` (e.g. `acme-ah-bot`).
3. Send `USER <bot-nick> 0 * :Agent Harbor Bot for <org>`.
4. Once you see `001 RPL_WELCOME`, register the nick with NickServ:

   ```
   /msg NickServ REGISTER <strong-password> ops@<ah-domain>
   ```

5. Confirm registration via the verification email NickServ sends to
   `ops@<ah-domain>`. Click the verification link OR send the
   `VERIFY` command NickServ instructs you to run.
6. Disconnect the temporary client.

Notes:

- Libera.Chat has a [network policy for bots](https://libera.chat/guides/bots) that
  AH operators MUST read before installing. Specifically: declare the
  bot in the realname, set `+B` (see below), avoid joining `#libera`
  with the bot account.
- Channel-specific bot policy is set per channel; ask the channel ops
  before joining production channels with the bot.

### 2.2 OFTC

OFTC's NickServ flow is similar. Differences:

- Network address: `irc.oftc.net:6697`.
- OFTC's NickServ uses `REGISTER <password> <email>` followed by
  `IDENTIFY <password>` rather than email verification.
- OFTC does **not** support `usermode +B` (it ignores the flag).

### 2.3 EsperNet, Rizon, and similar legacy networks

For older / smaller networks the exact NickServ syntax may differ.
Consult the network's `/msg NickServ HELP REGISTER` output. Some
networks do not implement SASL at all - in which case AH falls back
to legacy NickServ identification (NOT recommended for production;
the credential is sent in the clear over the IRC channel rather than
during SASL CAP negotiation).

### 2.4 Private ergo deployment

If the deployment targets a private corporate ergo, run:

```sh
ergo initdb --conf /etc/ergo/ergo.yaml
ergo run --conf /etc/ergo/ergo.yaml
```

Then via a temporary client connected to the running daemon:

```
/msg NickServ REGISTER <strong-password>
```

ergo's modern REGISTER does not require email verification when
`accounts.registration.email-verification.enabled = false` in the
config.

## 3. SASL PLAIN configuration

AH's `RealIrcApiClient` always prefers SASL PLAIN over legacy
NickServ identification. The credential pair used is:

- `sasl_username` - the registered NickServ account name (often
  equal to the bot's nick).
- `sasl_password` - the password supplied during registration.

These are written to `install_metadata` in `chat_org_installs` and
envelope-encrypted by the install handler. Plain-text is NEVER
persisted at rest.

If the target network supports SASL EXTERNAL (TLS client-cert
auth), see the Future Work section at the bottom of this runbook -
M3 ships PLAIN only.

## 4. Bot user-mode flags

Most IRCv3 networks expose user-mode flags the bot SHOULD set so
other clients can render its messages with a "bot" marker.

- `+B` - "I am a bot." Supported on Libera.Chat, ergo,
  Inspircd-based networks. AH's `RealIrcConnection` does NOT
  auto-set this on M3 - run it post-handshake from a temporary
  admin client:

  ```
  /msg <bot-nick> MODE <bot-nick> +B
  ```

  OR (more reliably) set it directly via NickServ's `SET BOT ON`
  command on Libera.Chat.

- `+i` - "invisible" (don't appear in /WHO from outside joined
  channels). Optional; recommended for compliance.

These flags persist across reconnects when registered to the
NickServ account.

## 5. Install via the AH WebUI / API

The install row is created via:

```http
POST /api/v1/chat/irc/install
Content-Type: application/json
Authorization: Bearer <ah-api-key>

{
  "org_id": "<tenant>",
  "server_host": "irc.libera.chat",
  "server_port": 6697,
  "use_tls": true,
  "sasl_username": "<bot-nick>",
  "sasl_password": "<strong-password>",
  "bot_nick": "<bot-nick>",
  "bot_realname": "Agent Harbor Bot for <org>"
}
```

The handler:

1. Opens a real TCP connection to `(server_host, server_port)`.
2. Runs CAP LS 302 + SASL PLAIN against the live network.
3. On 903 RPL_SASLSUCCESS, inserts the `chat_org_installs` row with
   the envelope-encrypted password.
4. On 904/905/906/907 (SASL failure) OR connect timeout, returns
   `400 Bad Request` with body
   `"SASL authentication failed: <network-detail>"` and does NOT
   insert a row.

After the install, the `IrcGatewaySupervisor` (running inside
`ah-rest-server`) picks up the new row at its next `start_all` call.
For an existing AH server you may need to restart the server OR call
the (private) reload endpoint that triggers
`supervisor.spawn_for_install(install)` for the new row.

## 6. Validate via the canary

The canary verifies the round-trip works on the live network.

### 6.1 Smoke test (PM)

1. From a real IRC client, identify to NickServ:
   ```
   /msg NickServ IDENTIFY <your-nick> <your-password>
   ```
2. PM the bot:
   ```
   /msg <bot-nick> /bind <token>
   ```
   where `<token>` is a fresh user-bind token minted from the AH
   WebUI (Settings -> Chat networks -> IRC -> "Mint bind token").
3. Within a few seconds the bot should PM back:
   ```
   <bot-nick> | Bound. (Your binding key is account `<your-account>` on this server.)
   ```
   The key is the services account the server reports in the IRCv3
   `account` message tag, which the bot negotiates
   (`CAP REQ :account-tag`) along with `sasl`, and it is scoped to this
   install. Every later message is resolved by the `account` tag it
   carries, never by the nickname alone, so a user who takes the nick
   after you disconnect, or holds it on another installed server, is
   not you.
   ☐ Planned, this whole paragraph: a binding is keyed only by a
   services account together with the server it was made on, never by a nickname, and is checked against that rule each
   time it is used. On a server that doesn't offer `account-tag`, the bot
   refuses `/bind` with the reason, unless another verified signal
   (`extended-join` with `account-notify`) shows the sender's services
   account, and that signal is current for exactly this sender and
   message. An account that may be out of date, a private message from
   somebody who shares no channel with the bot, or any doubt about whose
   account it is counts as no signal. Without an account, the bot answers
   only in channels that are bound to a project. _Design choice, 2026-12-23._
4. If the PM does not arrive in 10s, check:
   - The `IrcGatewaySupervisor` log for `irc supervisor: connect
failed` errors (typical cause: SASL re-auth failure if the
     NickServ password was rotated since install).
   - `chat_org_installs.install_metadata.last_error` - the
     supervisor writes `"irc degraded"` after 3 consecutive reconnect
     failures and `"irc unreachable"` after 30.

### 6.2 Channel test (project bind)

1. Invite the bot into a test channel: `/invite <bot-nick> #ah-test`.
2. The bot's worker should auto-JOIN every channel listed in
   `install_metadata.join_channels`; for channels NOT in that list,
   the operator INVITEs the bot OR the bot ignores the channel.
3. In `#ah-test`, say:
   ```
   <bot-nick>: /connect <project-token>
   ```
   where `<project-token>` is a project-bind token minted from the
   AH WebUI (Settings -> Workspaces -> <workspace> -> "Bind
   channel").
4. Within a few seconds the bot should reply in-channel:
   ```
   <bot-nick> | Channel bound to workspace `<workspace-id>`.
   ```
5. Now mention the bot with a real prompt:
   ```
   <bot-nick>: please summarize what's in this channel.
   ```
   The agent should reply within ~30s with a summary. If it does
   not, check the AH server's `chat_messages` table for the inbound
   row + the agent-task-spawn logs.

## 7. Flood-protection notes

The flood limiter is a token bucket per connection (per install),
which every line the bot sends passes, protocol commands such as
`JOIN` included:

- Default: **2 lines / 2s**, burst 2. Configurable per AH server
  process via `ServerConfig::irc_flood_rate` +
  `ServerConfig::irc_flood_burst`.
- Bursts beyond the limit are **queued**, not dropped. Long replies
  the agent generates are split across multiple PRIVMSGs (IRC has a
  ~510-byte line limit) and the limiter paces them.
- Under the connection's bucket, each target (`#foo`, `alice`) has a
  queue of its own, served in turn, so a long reply in `#foo` does
  not hold up a workspace picker sent to `alice`. The connection's
  total stays within the configured rate however many targets are
  being answered at once.

Operator guidance:

- Libera.Chat tolerates ~4 lines / 4s before its flood-kicker
  triggers; the AH default of 2/2s, for the whole connection, leaves
  headroom.
- Aggressive-flood networks (some legacy Rizon-derived ones)
  enforce 1 line / 3s. For those, set
  `irc_flood_rate=0.33`, `irc_flood_burst=1.0` at the server level.
- If the bot is kicked for flooding despite the limiter, capture the
  kick reason from the `IrcEvent::Other(...)` log line + tighten the
  limiter further. The limiter is the LAST line of defense; agent
  prompts that produce 100-line replies should be answered via a
  pastebin link instead.

## 8. Multi-server supervisor

M3's `IrcGatewaySupervisor` supports multiple concurrent IRC
installs - one tenant can install on Libera.Chat + OFTC + a private
ergo simultaneously, each landing as a distinct `chat_org_installs`
row, each driven by its own `IrcGatewayWorker` task. User bindings
belong to one install: the same account name on two servers is two
different users.

Concurrency is capped globally via
`ServerConfig::irc_max_concurrent_connections` (default 50) - the
supervisor holds a semaphore permit per active TCP connection. At
the 50-permit default this comfortably handles a 50-tenant
deployment; raise for larger fleets.

## 9. Reconnect behaviour

Each worker has an exponential-backoff reconnect loop:

- Initial backoff: **1s**.
- Doubles on each consecutive failure.
- Capped at **5 minutes**.
- `+/-30s` random jitter applied per attempt.
- After **3** consecutive failures, the supervisor writes
  `install_metadata.last_error = "irc degraded"`.
- After **30** consecutive failures, the supervisor writes
  `install_metadata.last_error = "irc unreachable"`.
- On a successful reconnect, the failure counter resets and
  `last_error` is cleared.

Operators monitoring AH health should alert on
`chat_org_installs.install_metadata.last_error IN ('irc degraded',
'irc unreachable')`.

## 10. Rollback

To uninstall:

```http
DELETE /api/v1/chat/irc/install/{install_id}
Authorization: Bearer <ah-api-key>
```

The handler:

1. Marks the `chat_org_installs` row revoked.
2. Calls `supervisor.stop_install(install_id)` so the worker exits
   and releases its concurrent-connection permit.
3. The bot's TCP connection is gracefully closed (QUIT sent).

To also drop the NickServ account (so the nick can be reused by
another bot):

- Libera.Chat: `/msg NickServ DROP <bot-nick> <password>`.
- OFTC: `/msg NickServ DROP <bot-nick>` (operator-driven; varies).
- ergo (private): `/msg NickServ UNREGISTER <bot-nick> <password>`.

## 11. Future Work (post-M3)

The following are intentionally out of scope for M3 and may land in
later milestones:

- **SASL EXTERNAL** (TLS client-cert auth) - requires a per-install
  certificate-management story. Operators who need this today can
  drive a sidecar `inspircd`-style auth bridge in front of AH.
- **IRCv3 chathistory** - on reconnect the worker re-JOINs every
  configured channel but does NOT request the chat history covering
  the disconnect window. Networks supporting CAP `chathistory` MAY
  surface unseen messages on the next AH-internal inbound poll, but
  this is best-effort.
- **STARTTLS opportunistic upgrade** - M3 requires TLS at install
  time when `use_tls = true`; opportunistic STARTTLS on a plain port
  is not negotiated.
- **mIRC color stripping in outbound** - the agent's outbound is
  posted verbatim. Operators wiring agents that emit ANSI / mIRC
  control codes should strip them upstream of the dispatcher.
