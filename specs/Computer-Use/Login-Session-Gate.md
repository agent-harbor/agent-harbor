<!-- cspell:words WebDriverAgentMac libproc xctestrun xcscheme CSPRNG prerun postrun -->

# Computer Use — the Login-Session Gate (SEC-828)

> **Status:** Approved design, implemented in part. Parent: [Computer-Use.md § Appium Topology](Computer-Use.md#appium-topology).
>
> - ✓ The secret store ([`secret_store`](../../crates/ah-cli/src/use_cmd/desktop/secret_store.rs)) and its place in the hidden state set ([`agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)).
> - ✓ The gate's request handling, rules 1–9, forwarding and the control route ([`gate`](../../crates/ah-cli/src/use_cmd/desktop/gate.rs)), as a library with its tests. No session starts it yet.
> - ☐ Target: the clients (§ How a client gets the secret), Appium behind the gate, the WebDriverAgentMac and Mac2 driver patches, the lifecycle and the self-check.

A macOS desktop session with the `local` backend drives the operator's own login session through an Appium server and the WebDriverAgentMac runner that Appium's Mac2 driver starts. Only Agent Harbor's own clients, which hold a per-session secret, may send either of them a WebDriver request. This document specifies how both servers enforce that: web pages open in the operator's browsers, other local users, sandboxed agents, and other processes that do not hold that secret are refused every WebDriver route of either server.

Scope: macOS `local` sessions, the only ones whose automation servers run in the operator's login session. Isolated sessions, Linux (`local` AT-SPI WebDriver: SEC-734) and the npm-installed Appium on Windows are out of scope.

## Terms

- **Gate.** An HTTP reverse proxy owned by Agent Harbor that runs inside the session's lifecycle host process. It is the only endpoint any Agent Harbor client addresses.
- **Client token.** 256 bits from the operating system's CSPRNG, written as 64 lowercase hex digits. Every request to the gate carries it in the `X-AH-Desktop-Token` header.
- **Gate base path.** `/ah-` followed by 64 hex digits (256 CSPRNG bits): the only path prefix the gate serves.
- **Upstream base path.** A separate `/ah-` + 64-hex base path that Appium serves under. Only the lifecycle host and Appium know it.
- **WebDriverAgent token.** 256 CSPRNG bits as 64 hex digits. WebDriverAgentMac requires it on every request in the `X-AH-WDA-Token` header.
- **Secret store.** The host-only directory that holds a session's client token, gate base path and WebDriverAgent token (§ Secret store).

## Topology

| Listener          | Address                                                                     | Who connects to it                                                                             | What it admits                                                                                                                                                                         |
| ----------------- | --------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Gate              | `127.0.0.1:<gate port>`, a port from the reserved range 47230–47245         | Agent Harbor clients: `ah desktop` verbs, the daemon (daemon-mediated input), `restart-appium` | The request rules below: client token, gate base path, local `Host`, no browser headers                                                                                                |
| Appium            | `127.0.0.1:<Appium port>`, a second port from 47230–47245                   | The gate, and the lifecycle host's readiness probe                                             | The interim SEC-828 guard (one `Host` of `127.0.0.1:<port>`/`localhost:<port>`, no `Origin`, no cross-site or same-site `Sec-Fetch-Site`), and only paths under the upstream base path |
| WebDriverAgentMac | `127.0.0.1:<WDA port>`, a port from 47250–47265 picked as SEC-764 specifies | The Mac2 driver inside the Appium process, and the lifecycle host's self-check                 | The WebDriverAgent token, a local `Host`, no browser headers (§ WebDriverAgentMac)                                                                                                     |

Each request travels this way: an Agent Harbor client sends it to the gate; the gate forwards it to Appium; the Mac2 driver inside Appium sends its own requests to WebDriverAgentMac. Requests never go from a client to Appium directly, and never from the gate or a client to WebDriverAgentMac.

**Why WebDriverAgentMac has no gate in front of it.** On macOS a loopback TCP listener cannot limit which local processes connect to it: no per-session network namespace exists, and the sandbox profile binds only processes inside Agent Harbor's sandbox. Admission to WebDriverAgentMac's port is therefore checked inside WebDriverAgentMac itself; a proxy placed between the Mac2 driver and WebDriverAgentMac could not enforce it. Such a hop would also require the driver's `webDriverAgentMacUrl` mode, in which the driver stops launching and supervising WebDriverAgentMac and the lifecycle of SEC-764 no longer applies. WebDriverAgentMac therefore checks its own token, and only the Appium process holds it. The same reasoning is why Appium keeps its own guard and its own secret behind the gate: the gate is the single door for clients, and each listener behind it still refuses requests that do not come through that door.

All three listeners use the sandbox-denied loopback ranges. A sandboxed agent that is allowed the network cannot connect to any of them ([Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md)). The secrets are the protection against everyone else.

## Secrets

| Secret                          | Created                                        | Lifetime                                                                          | Where it exists                                                                                                                                                                                                      | Who reads it                                                                          |
| ------------------------------- | ---------------------------------------------- | --------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| Client token and gate base path | When the session starts, by the lifecycle host | The desktop session. Kept across Appium restarts, never reused by another session | The secret store (`gate.json`) and the host's memory                                                                                                                                                                 | The lifecycle host and Agent Harbor clients running outside any sandbox (CLI, daemon) |
| Upstream base path              | At every Appium start                          | That Appium process                                                               | The host's memory, and Appium's config, which Appium reads once from a pipe (`--config /dev/fd/3`). Never on disk, in argv, in the environment or in a log                                                           | The lifecycle host and Appium                                                         |
| WebDriverAgent token            | At every Appium start                          | That Appium process and the WebDriverAgentMac it starts                           | The secret store (`wda.token`) and the memory of Appium and WebDriverAgentMac. Appium's environment and the WebDriverAgentMac runner's environment carry only the file's path (`AH_WDA_TOKEN_FILE`), never the token | Appium (the Mac2 driver) and WebDriverAgentMac                                        |

Every secret is read from `getrandom`. If the CSPRNG fails, the session does not start. No secret appears in argv, in the environment, in the session registry, in the session metadata, in `$TMPDIR`, in the artifacts directory, in a log, in an error message or in the JSON of any command. Values that carry a secret redact it in their `Debug` output.

### Secret store

✓ Implemented ([`secret_store`](../../crates/ah-cli/src/use_cmd/desktop/secret_store.rs)); not yet written by a session.

The secret store is `<state root>/desktop-sessions/<session-id>/`, where `<state root>` is Agent Harbor's state root (`ah_domain_types::ah_state_base_dir`): `~/Library/Application Support/agent-harbor` by default, `$AH_HOME` when that is set, with the development-channel suffix of a development build.

- **Hidden from every sandbox.** `desktop-sessions` is one of the sensitive state entries ([`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The profiles of `ah <agent>` and of both approaches of `ah sandbox` (the Seatbelt approach 2, and the chroot approach 1, whose profile hides it as well) therefore deny reading and writing it and pin its ancestors against renaming, in either network posture ([Local-Sandboxing-on-macOS.md §5.2](../Sandboxing/Local-Sandboxing-on-macOS.md)). The entry is in the hidden set whether or not it exists yet, so a store created after a sandbox started is hidden too. The same holds for the `desktop-sessions` entry of a development build's worktree directory (`<state root>/<worktree>-<8 hex>/`) that exists when the sandbox starts.
- **Outside every write allowance.** The store is not under `/tmp`, `/private/tmp`, `/var/folders`, `/dev`, `~/Library/Logs`, `~/Library/Caches`, or a write allowance granted to a workload. Its protection therefore does not depend on how `$TMPDIR` and the other temporary directories are hidden (SEC-829).
- **Private to the operator.** `desktop-sessions` and each session directory are `0700` directories owned by the operator. Their files are `0600` and created exclusively, never by following a symbolic link. A directory or file with another owner or wider permissions is refused rather than used.
- **Contents.** `gate.json` holds the gate's origin, the gate base path, the client token, and the lifecycle host's pid and start time. `wda.token` holds the current WebDriverAgent token. A restart replaces `wda.token` and leaves `gate.json` unchanged.

The session registry entry and the session metadata (`appiumEndpoint`) record only the gate's origin, `http://127.0.0.1:<gate port>`, which is not a secret. Commands print that origin as it is.

### How a client gets the secret

☐ Target.

Session resolution returns the gate origin from the registry, and the client token and gate base path from `gate.json`. Before a client sends any request that carries the token:

1. `gate.json` names the same lifecycle host as the registry entry (pid and start time), and that host is alive.
2. The listening socket on `127.0.0.1:<gate port>` belongs to that host. The check uses the operating system's per-process socket information. If another process holds the port, the session is refused.
3. The request goes to exactly the recorded gate origin. An `--endpoint` given on the command line, and an endpoint a caller sends the daemon in a daemon-mediated request, are refused for such a session when they differ from the recorded origin. The token is never sent anywhere else.

A client sends the token only on a connection to the gate port whose owner it verified in step 2.

If any of these checks fails, or the store is missing, unreadable or malformed, the verb is refused with an error that names the session and no secret. The client never falls back to a request without the token or to another endpoint. A process inside an Agent Harbor sandbox cannot read the store, so it drives a session only through the daemon, which reads the store on its behalf after its own consent and audit ([Computer-Use.md § Daemon-mediated desktop input](Computer-Use.md#daemon-mediated-desktop-input-dmi-areq1-statusapproved)).

Scripts reach a session through `ah` too. The JavaScript script engine that `ah` runs receives the token in its own process, never in its environment or argv. A user script is given only an endpoint that `ah` mediates, never the token. A WebDriver client that cannot send `X-AH-Desktop-Token` cannot drive the session.

## Gate request rules

✓ Implemented ([`gate`](../../crates/ah-cli/src/use_cmd/desktop/gate.rs)); not yet started by a session.

The gate answers HTTP/1.0 and HTTP/1.1 over plain TCP, on `127.0.0.1` only. It evaluates the rules in this order, using only the request line and the header block. A refused request gets its status, a short plain-text body, `Connection: close` and no CORS header. Nothing is forwarded, and the request body is never parsed: after the answer the gate discards at most 64 KiB of what the client still sends, for at most 100 ms, so the client can read the answer rather than a connection reset, and then closes the connection. The gate counts each refusal and logs its rule number, never its path, headers or body.

1. **Framing.** The header block must arrive within 10 s and be at most 16 KiB, and must name one way to find the body's end: no length, one `Content-Length` of plain digits, or one `Transfer-Encoding: chunked`, never both. Otherwise the connection is closed without an answer.
2. **Host.** The request carries exactly one `Host` header, equal (ASCII case-insensitive) to `127.0.0.1:<gate port>` or `localhost:<gate port>`. Otherwise: 403.
3. **No browser request headers.** The request carries no `Origin` header (whatever its value, `null` included), no `Sec-Fetch-*` header (`Sec-Fetch-Site`, `Sec-Fetch-Mode`, `Sec-Fetch-Dest`, `Sec-Fetch-User`), and no `Access-Control-Request-*` header (`Access-Control-Request-Method`, `Access-Control-Request-Headers`). Otherwise: 403.
4. **Method and upgrade.** The method is `GET`, `POST` or `DELETE`, and the request carries no `Upgrade` header. Otherwise (`OPTIONS` and WebSocket upgrades included): 403.
5. **Client token.** The request carries exactly one `X-AH-Desktop-Token` header, and its value equals the client token, compared in constant time. Otherwise: 403. A missing token and a wrong token get the same answer. The token is checked before the path, so a request without the right token learns nothing about which paths exist: 404 is given only after a valid token.
6. **Path.** The request target is in origin form, ASCII, without a fragment. Its path is the gate base path or starts with the gate base path followed by `/`. It contains no empty segment, no `.` or `..` segment, no backslash, and no percent-encoded `/`, `\`, `.` or NUL. Otherwise: 404. The gate serves nothing outside its base path: `/`, `/status`, `/welcome`, `/test/…`, static assets and every other path answer 404.
7. **Body.** A request body is at most 16 MiB. A larger declared `Content-Length` is answered with 413 before any of the body is read; a chunked body is read up to the cap and then answered with 413. The connection is then closed. A request that declares a body (a `Content-Length` other than 0, or `Transfer-Encoding: chunked`) carries exactly one `Content-Type`, which is `application/json` with no parameter or with only `charset=utf-8`, and no `Content-Encoding` other than `identity`. Otherwise (another media type, another charset, another parameter, a missing `Content-Type`, a content coding): 415. The media type and the charset are compared ASCII case-insensitively, the charset value may be quoted, and whitespace is allowed around `;`. The gate is the authority on the body's encoding: it forwards every non-empty body with `Content-Type: application/json; charset=utf-8` in place of the client's, and never forwards a `Content-Encoding`. A request without a body is not checked for either header, and neither header is forwarded with it.
8. **New-session capabilities.** The gate refuses every capability that points the driver at another server or port, or makes it run a command, a script or anything other than an installed application named by its bundle id. A `POST <gate base path>/session` (the path compared as Appium routes it: case-insensitively, after percent-decoding) is answered with 400 and is not forwarded when its capabilities:
   - set any of `systemPort`, `systemHost`, `webDriverAgentMacUrl`, `bootstrapRoot` (another server or port); `prerun`, `postrun`, `usePrebuiltWDA`, `prebuiltWDAPath` (a command, a script or another WebDriverAgent build); `app`, `appPath`, `arguments`, `environment`, `initialDeeplinkUrl` (an application by path or URL, or with arguments or environment); or `showServerLogs`;
   - set `automationName` to anything but `Mac2`;
   - set `serverStartupTimeout` to anything but a number of milliseconds from 0 to 300 000 (300 s).

   Agent Harbor's own Mac2 client sends only `platformName`, `automationName`, `noReset`, `skipAppKill` and `bundleId`, so refusing application paths, arguments and environment costs it nothing: a session launches or attaches to an installed application by bundle id only. Every key at every depth of `capabilities`, `desiredCapabilities` and `requiredCapabilities` is checked, not only `alwaysMatch` and the `firstMatch` entries, so nesting (`appium:options`, a key directly under `capabilities`) carries nothing past the rule. Names are compared ASCII case-insensitively, without any vendor prefix (`appium:` or another `<vendor>:`). Capabilities nested deeper than 32 levels are refused. A body that is not a JSON object, or whose `capabilities`, `alwaysMatch` or `firstMatch` entries are not of their W3C types, is answered with 400 too. WebDriverAgentMac's port is the server's default capability (SEC-764), and no client chooses it.

9. **Script and recording commands.** A request to a route of a session whose segment after the session id starts with `execute` (the path compared as in rule 8) is answered with 400 and is not forwarded, unless it is a `POST` whose `script` is allowed. No script is allowed: Agent Harbor's clients send no script command, and `mobile:` and `macos:` scripts such as `mobile: launchApp` reach what rule 8 refuses at session creation (an application by path, with arguments or environment). This covers `execute/sync`, `execute/async`, the legacy `execute` and `execute_async`, and `appium/execute_driver`. The Mac2 screen-recording commands, `appium/start_recording_screen` and `appium/stop_recording_screen` after the session id (the path compared as in rule 8), make the driver run a recorder process; they are answered with 400 and are not forwarded, whatever their body.

A request that passes every rule is forwarded to `127.0.0.1:<Appium port>`. The gate replaces the gate base path with the upstream base path and sets `Host` to `127.0.0.1:<Appium port>`. It removes `X-AH-Desktop-Token`, `Cookie`, `Authorization`, `Forwarded`, every `X-Forwarded-*` header, the method-override headers (`X-HTTP-Method-Override`, `X-HTTP-Method`, `X-Method-Override`) and the hop-by-hop headers, and it sends a body with `Content-Type: application/json; charset=utf-8` and no `Content-Encoding` (rule 7). In the response it replaces every occurrence of the upstream base path, in headers (`Location`) and in the body, with the gate base path, and it removes `Access-Control-*` and `Set-Cookie` headers. It asks Appium for an uncompressed answer (`Accept-Encoding: identity`), so the rewriting sees the base path. If Appium is not running or not answering, the gate answers 503. If Appium's answer is malformed or longer than 64 MiB, the gate answers 502, without detail. An exchange with Appium that takes longer than 120 s (330 s for a new session, which waits for WebDriverAgentMac to start within its `serverStartupTimeout` of at most 300 s) is abandoned and answered 504. When the host points the gate at a restarted Appium, every exchange still in flight with the previous one is abandoned and answered 503. Each connection carries one request (`Connection: close`). The gate serves at most 32 connections at a time; further ones wait until one closes. The last of the 32 serves only the control route: any other request that arrives on it is answered 503.

**Control route.** `POST <gate base path>/ah/restart-appium` is answered by the gate itself and never forwarded (§ Lifecycle). The same rules 1–7 apply to it. The restart runs as a task of its own, so a client that disconnects does not stop it halfway. Every other path under `<gate base path>/ah` answers 404 and is not forwarded. The gate answers 204 when the host restarted Appium, 500 when the restart failed, and 503 while the host has not given the gate a restart handler.

## Appium behind the gate

☐ Target.

Appium is the Nix-packaged Appium with the interim SEC-828 patch to `@appium/base-driver`, started by the single launcher (`appium_server::spawn_guarded`). It listens on `127.0.0.1:<Appium port>`. It admits only a request with one `Host` of `127.0.0.1:<Appium port>` or `localhost:<Appium port>`, no `Origin` header, and no cross-site or same-site `Sec-Fetch-Site`, and it serves only under the upstream base path. Appium logs at `warn`, and a log filter redacts base paths ([Computer-Use.md § Appium Topology](Computer-Use.md#appium-topology)). The upstream base path is generated at each start, and only the lifecycle host knows it, so Appium needs no further secret check. A process that does not hold the upstream base path gets 403 or 404 from every request.

Appium's environment carries `AH_WDA_TOKEN_FILE`, the path of the session's `wda.token`. Its config carries the SEC-764 default capabilities (`appium:systemPort`).

## WebDriverAgentMac

☐ Target.

WebDriverAgentMac is built by the Mac2 driver from the sources vendored in the Nix-packaged Appium. Those sources carry an Agent Harbor patch, and the Nix build fails when the patch does not apply exactly or has no effect, as with the `@appium/base-driver` patch. With the patch:

- **Token at start.** WebDriverAgentMac reads its token once, at start, from the file `AH_WDA_TOKEN_FILE` names. The scheme the driver runs (`WebDriverAgentRunner.xcscheme`) passes that variable to the runner. If the variable is unset, or the file is missing, unreadable or not exactly 64 hex digits, WebDriverAgentMac exits without listening. The driver then fails the session's creation.
- **Loopback only.** It listens on `127.0.0.1` only, whatever `USE_HOST` says.
- **Admission.** Before it routes a request or reads its body, it requires exactly one `Host` equal to `127.0.0.1:<its port>` or `localhost:<its port>`, no `Origin`, `Sec-Fetch-Site`, `Sec-Fetch-Mode` or `Sec-Fetch-Dest` header, and exactly one `X-AH-WDA-Token` header equal to its token, compared in constant time. Any other request gets 403, and its connection is closed. There are no exceptions: `/status`, `/health` and the shutdown route `DELETE /` are admitted under the same rule.
- **No CORS.** It sends no `Access-Control-*` header and answers `OPTIONS` with 403.

The Mac2 driver carries a matching patch. It reads the token from `AH_WDA_TOKEN_FILE` when it starts WebDriverAgentMac. It sends `X-AH-WDA-Token` with every request to WebDriverAgentMac, including its readiness probe and the request that stops a WebDriverAgentMac left on the port. It refuses the `webDriverAgentMacUrl` capability, so it never sends the token to any address other than the WebDriverAgentMac it started.

## Lifecycle

☐ Target.

**Start.** The lifecycle host, in this order:

1. Creates the session's secret store directory.
2. Generates the client token and the gate base path.
3. Binds the gate's listener on a free port of 47230–47245 and keeps it.
4. Generates the upstream base path and the WebDriverAgent token, writes `wda.token`, picks the Appium port and the WebDriverAgentMac port (SEC-764), and starts Appium through the single launcher.
5. Waits until Appium answers `/status` under the upstream base path.
6. Writes `gate.json`.
7. Registers the session, recording the gate origin as its endpoint.

If any step fails, the host stops whatever it started, removes the session's secret store directory, and registers nothing.

**Self-check.** After the gate forwards the first successful new-session request of each Appium process, the host sends WebDriverAgentMac a request without the token, and Appium a request outside the upstream base path. If either is answered with anything but 403 or 404, the host deletes the WebDriver session, stops the server, marks the session failed, and reports that the automation server lacks its guard. A build without the patches therefore cannot drive a login session.

**Restart.** Only the lifecycle host restarts Appium, because only it holds the upstream base path. `ah desktop session restart-appium` and the host's own crash recovery do this. `restart-appium` asks the host through the gate's control route. The host stops Appium and WebDriverAgentMac as SEC-764 specifies, generates a new upstream base path and a new WebDriverAgent token, and starts Appium again. The gate keeps its port, its base path and its client token, so clients that resolved the session keep working. Requests in flight during the restart get 502 or 503. `restart-appium` refuses when the host is not running: the session is then gone and must be started again.

**Rotation.** Each desktop session has its own client token and gate base path, and they are never reused. Each Appium start gets its own upstream base path and WebDriverAgent token. Ending a session revokes everything that session's secrets grant; it is how a client token that may have leaked is revoked. A command that rotates the client token inside a running session is a follow-up.

**Stop.** The session's teardown, `ah desktop session kill` and `ah desktop stop-all` stop the session in this order. First the gate closes its listener and every open connection, so no further request is admitted, even when Appium is slow to exit. Then Appium and WebDriverAgentMac are stopped as SEC-764 specifies. Last, the session's secret store directory is removed.

**Host death.** The gate runs inside the lifecycle host and ends with it, so a host killed without its teardown (SIGKILL, a crash) admits nothing more through the gate. Appium's host-death watcher stops Appium (SEC-498), and WebDriverAgentMac is cleaned up by the next server start or stop (SEC-764). The next session start or stop removes secret store directories whose `gate.json` names a host that is gone. Until then a client refuses such a store, because its host is not alive.

## Failure modes

Every failure closes access; none reopens it:

- The secret store is missing, unreadable, has the wrong owner or permissions, or is malformed: the verb is refused, and nothing is sent.
- The gate port is held by another process: session start fails. A client that finds the gate port held by a process other than the session's host refuses the session.
- The CSPRNG fails: session start or restart fails.
- Appium or WebDriverAgentMac is not running: the gate answers 503, and the driver reports a failed session.
- WebDriverAgentMac's token file is missing or wrong: WebDriverAgentMac does not listen, and session creation fails.
- A patch is missing from the packaged runtime: the Nix build fails. A runtime that was assembled another way fails the self-check.
- The gate's task fails inside the host: the host treats this as fatal and runs the session's teardown.

## Not covered

- **The operator's own unsandboxed processes.** A process running as the operator outside every Agent Harbor sandbox has the operator's privileges, the secret store included, and acts outside the daemon's consent, audit and kill switch. This is by design (SEC-776).
- **Other sandboxes.** A sandbox other than Agent Harbor's governs its own processes' access to `~/Library/Application Support/agent-harbor` (or `$AH_HOME`) and the reserved loopback ports.
- **Other local users and root.** Other local users are refused without the secrets, which only the operator can read. Root is not constrained.
- **Availability.** Denial of service by local processes is out of scope. A session that fails to start, or a request that is delayed, never sends or admits a request without the secrets. How the connection slots and the time of requests and answers are shared among clients that hold the client token is outside this design's guarantees.
- **Driver routes other than script and recording commands.** Rules 8 and 9 refuse the capabilities, script commands and recording commands that launch or run something. The gate does not otherwise filter the routes of an admitted session: a client holding the token drives the login session, which is what the token grants.
- **Temporary directories (SEC-829).**
- **Other platforms.** Linux `local` sessions (SEC-734) and the npm-installed Appium on Windows are out of scope.

## Tests

The first three items are implemented: `desktop_sessions_is_hidden_for_every_state_root` (`ah-domain-types`), `a_desktop_session_secret_store_is_hidden_in_both_network_postures` (`ah-sandbox-macos`, macOS, run with `--ignored`; it hides the entries `ah_domain_types::agent_harbor_state` names for a state root), and the `secret_store` and `gate` unit tests in `ah-cli`. The rest are ☐ target.

- `crates/ah-domain-types`: `desktop-sessions` is in the sensitive set of every state root, including roots that do not exist yet.
- `crates/ah-sandbox-macos`: a kernel-enforced test that a store under the hidden entry can be neither read, written nor renamed, in either network posture.
- `crates/ah-cli` gate unit tests: one refusal case and one passing control per rule; no upstream request and no body read for a refused request; the request as forwarded (token and method-override headers removed, `Host`, base path and `Content-Type` rewritten); responses rewritten.
- Client tests: the token is never sent to a port other than the recorded gate origin, nor to a listener held by another process; `--endpoint` and daemon `Target.endpoint` overrides are refused; secrets are absent from argv, the environment, the registry, the metadata, the artifacts directory, the logs and command JSON.
- Linux smoke test: the WebDriverAgentMac and Mac2 driver patches apply to the pinned sources.
- macOS runtime test (real Appium and WebDriverAgentMac): a session works through the gate. Direct requests to WebDriverAgentMac without the token, with an `Origin` or with a foreign `Host` get 403, and the same request with the token gets 200 (control). Responses carry no CORS header. WebDriverAgentMac refuses to start without its token file. The xctestrun files Xcode writes do not contain the token.
- Lifecycle tests: after `stop-all`, the gate refuses connections at once even when a fake Appium ignores SIGTERM; a restart keeps the client token and changes the upstream base path and the WebDriverAgent token; a killed host leaves nothing reachable through the gate, and its store is removed by the next start.
