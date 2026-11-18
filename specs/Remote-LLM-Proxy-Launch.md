# Remote LLM Proxy: Launching Agents in Remote Mode

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: what `ah <agent>` does on a device in remote mode,
> which agents it applies to, and which launches it refuses.

## Client side

> ☐ **To be replaced.** How the agent's traffic reaches the proxy (the device
> relay and `HTTPS_PROXY`, steps 3-5 below) is replaced by the local capture
> listener with the remote proxy as its upstream
> ([Unified-Capture-Path.md](Unified-Capture-Path.md), UCP-AREQ1). The rest of
> this section (the token, the CA, the capture session, the placeholders)
> describes what runs today.

```toml
[llm-proxy]
url = "https://proxy.example.internal:18443"
server = "home"            # the Agent Harbor server that vouches for the proxy
# ca-sha256 = "…"          # optional pin; otherwise taken from the server
```

When `[llm-proxy] url` is set (or `--llm-api-proxy-url` is given), `ah <agent>`:

1. obtains a device proxy token and the verified CA certificate;
2. builds the per-process trust environment exactly as for the local proxy
   (the augmented bundle plus the agent-specific variables);
3. points the agent at the proxy (`HTTPS_PROXY` or the agent's base-URL
   variable) with the token, and gives it a placeholder credential when the
   agent requires one to start;

   _Implemented as (decision Q6):_ the agent is pointed at a loopback
   **device relay** (`HTTPS_PROXY`), and only the relay holds the token: it
   adds `Proxy-Authorization: Basic base64(capture_session_id:token)` on its
   own connections to the proxy, and tunnels non-provider `CONNECT` targets
   from the device directly (Q8). The token is never in the agent's
   environment, argv or files
   ([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)).
   Every provider credential the operator exported is removed from the
   agent's environment and the placeholder is set instead (Q12). Under the
   default Linux namespace sandbox the relay runs inside the sandbox with the
   agent, as the local capture wrapper does, and the sandbox's egress
   allowlist admits the proxy as the agent's LLM endpoint, at the address
   `ah` resolved its host to on this host, which the relay dials (Q93,
   [§ The default Linux sandbox](#the-default-linux-sandbox-decision-q93)).
   `--account` names an account of the proxy host's registry; it travels in
   the capture-session request and is never resolved against the device's
   registry (Q2).

4. records the proxy's capture session id in the session record, so capture
   from the remote proxy can be correlated with the local AHR recording.

**Every mode, not only `ah <agent>` (approved 2026-11-12 by Zahary
Karadjov).** Steps 1-3 run before Agent Harbor starts any third-party agent
process, whatever started it: a launcher, the ACP client
([§ The ACP client](#the-acp-client-decision-q96)), a REST or daemon task (its
executor runs `ah <agent>`), and an ACP server's adapter
([ACP.md § Credentials](ACP.md#credentials)). An ACP server's adapter is served
as the agent it bridges to, by the same table and refusals as the ACP client's
bridged agent; the relay wraps the adapter process itself, which inherits
`HTTPS_PROXY`, the trust variables and the placeholder, and the device token
stays in the relay. The proxy host's choice is recorded on the session (step
4), or, for an access-point session that has no session record, in the
server's log. When `[llm-proxy]` does not apply, the local policy chooses
([Credentials-Management.md § Account Selection](Credentials-Management.md#account-selection-in-ah-agent-start)).

## Which agents remote mode applies to (decision Q31)

`[llm-proxy] url` turns remote mode on for every agent launch on the device.
Two keys of the same section scope it per agent. There is no per-agent
configuration section in Agent Harbor's configuration (agents are configured
by their own native files), so the scope is a list of agent names in the
section that turns remote mode on:

```toml
[llm-proxy]
url = "https://proxy.example.internal:18443"
server = "home"
direct-agents = ["cursor-cli"]   # never through the proxy
unserved-agents = "direct"        # agents the proxy has no account for
```

- **`direct-agents`** (agent names as `--agent` takes them, default empty):
  a listed agent launches as if `llm-proxy.url` were not set: with the
  device's own login and the local capture proxy, without contacting the
  remote proxy or its server. The launch prints one line on stderr,
  `ah: llm-proxy: <agent> is listed in llm-proxy.direct-agents; it launches
directly with this device's own login, not through <url>`. The device
  refusals of § Failure behaviour (Q11) do not apply to a listed agent,
  because it is not routed. An unknown agent name fails the configuration.
- **`unserved-agents`** (`"fail"`, the default, or `"direct"`): what a launch
  does when the proxy reports that it serves **no account of the agent**:
  the capture session is refused with `remote_proxy_no_account` (no
  `--account` was named and the proxy host has no active account of the
  agent). With `"direct"` the launch falls back to a direct launch, as for a
  `direct-agents` entry, and prints
  `ah: llm-proxy: <url> serves no <agent> account (remote_proxy_no_account);
llm-proxy.unserved-agents = "direct", so <agent> launches directly with
this device's own login`. With `"fail"` it fails as before.

  The capture session is requested before the agent is prepared, so the
  agent is prepared once, for the mode it runs in. A recorded launch makes
  the same decision before the recorder starts and again in the launch it
  records (which prints the line).

**What never falls back.** Only `remote_proxy_no_account` for a launch
without `--account` is "the proxy does not serve this agent". Everything
else still fails the launch, with or without `unserved-agents = "direct"`:
an `--account` the proxy does not have (`remote_proxy_account_not_found`;
the operator chose that account), an account the proxy has but cannot
present (`..._account_inactive`, `..._account_locked`,
`..._unsupported_credential`, `..._provider_not_routed`,
`..._rotating_credential_unsupported`; the proxy host's configuration
names the account, so the operator meant it to be served), a held or Google
login that cannot be refreshed, `remote_proxy_ca_rotation_required`, a
refused, revoked or expired device token, a plain-HTTP refusal, a
fingerprint mismatch or unconstrained CA, an unreachable proxy or server,
and the device refusals of § Failure behaviour. Each of these means the
operator's intent to route the agent is known and something is broken; a
direct launch would take the agent's traffic around the capture and the
account the operator chose.

_Rationale._ A silent fallback is what § Failure behaviour forbids: it would
send traffic, and the device's own credentials, around the controls the
operator configured. Both keys are explicit, per-device configuration, and
both print the line on every launch they apply to, so the choice is visible
where the session runs. `direct-agents` covers an agent the operator knows
the proxy cannot route; `unserved-agents = "direct"` covers a fleet where
the set of agents the proxy serves is decided on the proxy host (by which
agents have an active account there), so devices need no list that must be
kept in step with it. The fallback keys on the proxy's answer about the
**agent**, not about an account or the connection, because only that answer
says the operator did not ask for this agent to be proxied.

## The default Linux sandbox (decision Q93)

`ah <agent>` runs the agent in the Linux namespace sandbox unless
`--no-sandbox` is given, and in remote mode the relay runs inside it with the
agent. The sandbox has a network namespace of its own: its loopback is not
this host's, its uplink is slirp4netns behind a deny-by-default egress
firewall, and it resolves names only through its filtering resolver and
slirp's DNS forwarder. The agent's connection to the relay stays on the
sandbox's own loopback; the relay's connection to the proxy is the one the
sandbox must admit.

**Rule.** `ah` resolves the proxy's host on this host, with this host's name
service, before the sandbox starts, and the relay dials the address it
resolved to (`--remote-proxy-dial`), while its TLS handshake still verifies
the proxy for the URL's own host against the verified CA:

- a proxy on this host's loopback (`localhost`, a loopback address, or a name
  resolving to one) is dialled at the sandbox's gateway `10.0.2.2` for its
  one port, which the sandbox opens as it opens any host-loopback LLM
  endpoint;
- a proxy named by an address is dialled at that address;
- a proxy named by a host name is dialled at the first IPv4 address the
  name resolved to; one address only, however many the name has.

The egress allowlist admits that address as the agent's LLM endpoint, and,
for a host name, the name too, which keeps the sandbox on its filtering
resolver rather than opening its DNS. The allowlist admits an address whole,
so the sandbox narrows this one to the proxy's port
(`Sandbox::with_egress_port_restrictions`, an nftables chain that drops every
other packet to the address): the proxy host's other services stay out of
reach. Nothing else changes: no other host loopback port, no other
destination, and no direct route to a provider host is opened. A host name
that does not resolve on this host fails the launch, as it fails a
`--no-sandbox` launch.

**Limits.**

- The slirp uplink carries IPv4 only. A proxy at an IPv6 address, or named by
  a host name that resolves on this host to IPv6 addresses only, has no
  route from the sandbox: the launch fails saying so and naming
  `--no-sandbox`, instead of the relay answering `502`.
- The name is resolved once, when the launch starts. If the proxy host's
  address changes during the session (a DHCP renewal), the relay keeps
  dialling the old address and its requests fail until the agent is
  launched again. A proxy host on a reserved or static address avoids it.
- A name that also resolves through DNS inside the sandbox (a name of the
  public DNS rather than a `.local` one) has the addresses it resolves to
  there admitted by the filtering resolver, as any allowlisted name's are,
  without the port restriction. The relay never dials them; the name is
  kept on the allowlist only so the sandbox's DNS stays filtered.

Before Q93 the allowlist admitted the proxy by name and left the relay to
resolve it inside the sandbox. A name this host resolves by other means than
DNS through slirp (an mDNS `.local` name, an `/etc/hosts` entry, an answer of
the host's `nscd`) did not resolve there, or resolved without passing the
filtering resolver, so the firewall never admitted it: the relay answered
every agent request `502 Bad Gateway` (agy's `loadCodeAssist: Bad Gateway`,
Claude Code's `ERR_PROXY_TUNNEL`) on every enrolled device whose
`[llm-proxy] url` named its proxy host by a `.local` name, while
`--no-sandbox` worked (the FC8 report).

**Tests.** `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
`e2e_remote_proxy_named_by_this_hosts_name_service_works_under_default_linux_sandbox`
runs the real `ah claude` with its default sandbox, the real relay, proxy and
server, and the stand-in agent, with the proxy known by a name only `ah`'s
name service resolves (a private `/etc/hosts`, `nsswitch.conf` and an empty
`/run/nscd` in a user and mount namespace of `ah`'s own,
`tests/common/host_names.rs`). The agent's request reaches the provider
through the relay, the relay dials the address `ah` resolved, and from inside
the sandbox the agent can open a connection to the proxy's port only, not to
the simulated provider or the server on this host's loopback. Before Q93 the
request was answered `502` and the launch failed.
`e2e_remote_proxy_named_by_this_hosts_name_service_at_a_non_loopback_address_works_under_default_linux_sandbox`
does the same with the name resolving to a non-loopback address of this
host, as a fleet device's resolves to the proxy host's LAN address: the
relay dials that address, and a second service listening on it is out of the
agent's reach. `crates/sandbox-core/src/tests.rs`
`test_egress_port_restrictions_narrow_an_admitted_address_to_its_ports`
proves the narrowing in the sandbox alone, against the control of the
allowlist without it.
`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
`e2e_real_claude_code_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service`
and
`e2e_real_agy_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service`
run the real Claude Code and agy the same way (`AH_TEST_REQUIRE_REAL_AGENTS=1`
turns a missing binary into a failure). Unit tests of the route:
`linux_sandbox_route_admits_only_the_proxy` and
`linux_sandbox_route_dials_the_address_this_host_resolved`.

**macOS.** 🚧 Refused, not served. The Seatbelt sandbox has no egress
allowlist: without `--allow-network` its profile denies all network
(`(deny network*)`), the loopback included, for every agent in every mode,
and with it allows all. A default sandboxed remote launch on a Mac therefore
cannot work: the relay, which runs in the sandbox with the agent, can neither
listen on the loopback for the agent nor reach the proxy. Seatbelt's
`network-outbound` filter names a remote host only as `localhost` or `*`, so
it cannot admit the proxy's address alone; admitting `*:PORT` would admit
that port of every host. `ah` therefore refuses such a launch before the
relay is prepared, naming `--allow-network` (the sandbox then allows all
network) and `--no-sandbox`, instead of the agent failing with the relay's
`502` or a tunnel error (`macos_seatbelt_refusal`, unit test
`macos_seatbelt_refuses_only_a_sandboxed_launch_without_network`; not yet run on
a Mac: `ah claude -p hi` on an enrolled Mac must print the refusal). Serving
it needs the relay outside the Seatbelt sandbox, with the agent admitted to
the relay's loopback port alone (`(allow network-outbound (remote ip
"localhost:PORT"))`); that is gap G16 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps).

## The ACP client (decision Q96)

`ah agent start --agent acp --acp-agent-cmd "<command>"` (and `ah acp
client`, which is the same launch) runs Agent Harbor's ACP client,
`ah tui acp-client`, and the client spawns `<command>` as its child: the
**bridged agent**, which speaks ACP on the client's stdio
([ACP.md](ACP.md)). The client makes no provider request itself. The bridged
agent runs with the session home as its `HOME` (`--session-home`) and
otherwise with the client's environment, which it inherits.

**Served as the bridged agent.** In remote mode the launch is served as the
agent the command bridges to, resolved from `--acp-agent-cmd` (or
`AH_ACP_AGENT_CMD`) before anything is prepared:

| Bridged command                                     | Served as  |
| --------------------------------------------------- | ---------- |
| `claude-code-acp`, `claude-agent-acp`, `claude-acp` | `claude`   |
| `codex-acp`                                         | `codex`    |
| `opencode acp`, `opencode-local acp`                | `opencode` |
| `grok agent stdio`                                  | `grok`     |

Any of these may also be run by a package runner (`npx`, `bunx`, `pnpx`,
`pnpm dlx`, `yarn dlx`, `npm exec`, `bun x`), which names it by the command
or package it runs, its scope and version removed:
`npx -y @zed-industries/claude-code-acp@0.5` is `claude-code-acp`, and
`opencode-ai` is OpenCode's package. The program is matched by file stem,
so a path, a name on `PATH` and a Windows `.exe` resolve alike, and the ACP
client's own mapping of known bridges (the one that labels the session
`Codex (ACP)`) is reused. The
launch is then exactly `ah <served agent>`'s remote-mode launch with the ACP
client in the agent's place:

- the capture session is opened for the served agent, so the proxy host
  selects, switches and waits out that agent's accounts and attributes every
  request of the session to it;
- the device relay wraps the ACP client, whose bridged agent inherits the
  relay's `HTTPS_PROXY`, the served agent's trust variables
  (`TrustEnvFlags::for_agent`), the device token's absence, the removal of
  every exported provider credential and of the agent's routing variables
  (Q12, Q44), and its placeholder: the remote-mode key in its credential
  variables, or for a login the proxy holds, the placeholder login in a
  session-scoped directory under the session home (`CODEX_HOME`,
  `GROK_HOME`, Claude Code's secure-storage directory) or OpenCode's
  `OPENCODE_AUTH_CONTENT`;
- the default Linux namespace sandbox runs the relay and the client inside
  it, with the egress allowlist of Q93; the macOS Seatbelt refusal (G16) and
  the Windows rules of Q97 apply unchanged;
- the credential shim (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`)
  follows the strategy table for the served agent at its version. The
  version is asked of the agent's own CLI when the bridge runs it directly
  (`opencode acp`, `grok agent stdio`); an adapter (`codex-acp`,
  `claude-code-acp`) has a version of its own, and a package runner would
  fetch the package to answer, so for those the version is unknown and no
  shim runs: the session's switches are substituted, as for any agent of
  unknown version.

The ACP client's socket-forwarding path (an explicitly requested direct
task-manager route with `--no-sandbox`), which runs the bridged agent inside
`ah` itself and so outside the relay, is not taken in remote mode: the
launch takes the standard path, whose `ah tui acp-client` carries the same
direct route under the relay.

**`direct-agents`.** Listing `acp` launches every ACP client directly, its
bridge resolvable or not. Listing the served agent launches its ACP bridge
directly too (the line names the agent and the bridged command): the
bridge's traffic is that agent's, and an operator who keeps the agent off
the proxy keeps it off whichever way it is launched.
`unserved-agents = "direct"` falls back on the proxy's
`remote_proxy_no_account` for the served agent, as for `ah <agent>`.

**Refused.** Each of these fails the launch before anything is prepared,
naming the command and the bridged commands that are served, and the way to
run it without the proxy (`acp` in `direct-agents`):

- no bridged command, or one that does not parse;
- a command that names no agent Agent Harbor knows (a wrapper script, a
  stand-in agent, `env … <adapter>`, a package runner told to run a shell
  string with `-c` / `--call`): the proxy host could not choose an
  account for it, nor the relay give it placeholders;
- a command that runs `ah`, whose own launch decides remote mode for the
  agent it starts;
- a known agent whose remote-mode launch needs arguments or a configuration
  its own adapter builds, which the ACP client does not run: Goose (its
  provider and model, Q53), Gemini CLI (`gemini --experimental-acp`; its
  session-scoped home for a Google login, Q48), Qwen Code (its endpoint,
  Q54), Copilot CLI (`--disable-builtin-mcps`, Q55), cursor-agent (its
  session-scoped configuration directory, Q45) and agy (Q58). The diagnostic
  names `ah <agent>`, which serves each of them;
- the agents refused for every launch path: the Cursor and Antigravity GUIs
  and `cloud-*` (never ACP bridges);
- the ACP client in a devcontainer or VM guest, whose executor daemon builds
  the launch itself and is not given the bridged agent's placeholders
  (RLP-AREQ5).

**Known limits.** Behind `claude-code-acp` the Claude Code that runs is the
one the adapter bundles. A held claude.ai login reaches it only when that
Claude Code honours `CLAUDE_SECURESTORAGE_CONFIG_DIR` (2.1.146 and later,
Q40); an older one finds no login and fails, never reaching the provider
with a real credential. The empty `apiKeyHelper` that a held-login
`ah claude` passes with `--settings` (Q44) is the adapter's to pass, so a
helper in the working copy's project or local settings still runs; the key
it produces reaches the proxy, which replaces it, never the provider.

**Tests.** `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
`e2e_remote_proxy_serves_the_acp_client_as_its_bridged_agent` runs the real
`ah agent start --agent acp` in remote mode against the real server,
`serve-remote` and relay, with a stand-in `claude-code-acp` that sends one
provider request through the relay and then speaks ACP (the repository's
`mock-agent`): the provider receives the proxy host's key, the bridged agent
holds only the placeholder and the verified CA, and neither the device token
nor a real key is in its environment, argv or files.
`e2e_remote_proxy_refuses_an_acp_client_without_a_served_bridge` launches it
with an unknown bridged command and with Goose's, and both fail before the
agent starts, naming the command.
`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
`e2e_real_grok_behind_the_acp_client_runs_on_a_held_login` runs the real grok
in its ACP mode (`grok agent stdio`) behind the ACP client on the proxy
host's held SuperGrok login: its turn completes on the simulated xAI API
with the proxy's current access token, it never contacts `auth.x.ai`, and
no token the provider issued reaches the device
(`AH_TEST_REQUIRE_REAL_AGENTS=1` turns a missing grok into a failure). Unit tests of the resolution:
`acp_bridge::tests` and
`the_acp_client_is_served_as_its_bridged_agent`,
`the_acp_client_without_a_served_bridge_is_refused`,
`direct_agents_apply_to_the_bridged_agent`,
`the_acp_client_is_refused_in_a_guest`.

## 🚧 Native Windows devices (decision Q97)

🚧 Implemented, not yet run on Windows (gap G13 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps); the
verification is listed there, E36). Before Q97 every remote-mode launch on a
native Windows device was refused, because the device token reached the
relay only through a Unix FIFO.

**The hand-off.** The relay takes its credential (the capture session id,
the device token and, when a credential shim runs, the shim key) on a
**named pipe** that `ah` serves, in place of the FIFO:

- `ah` creates `\\.\pipe\agent-harbor-relay-credential-<32 hex digits, a
v4 UUID>` with `FILE_FLAG_FIRST_PIPE_INSTANCE` (a process that created the name
  first fails the launch instead of receiving the token),
  `PIPE_REJECT_REMOTE_CLIENTS`, one instance (a second client is refused
  `ERROR_PIPE_BUSY` while the first is connected, and the pipe is closed
  once served) and the security descriptor
  `O:<user SID>D:P(A;;GA;;;<user SID>)`: owned by the launching user, with a
  protected DACL that grants that user alone access. No handle of the pipe
  is inheritable. `ah` serves it from a thread of its own, writes the
  payload once to the first client, waits for it to close, and closes the
  pipe; a pipe no relay connected to in five minutes is closed unread.
- The relay is passed only the name, in the option that carries the FIFO's
  path on Unix (`--remote-proxy-credential-fifo`). It refuses any other
  name (a remote `\\server\pipe\` one included), opens the pipe read-only
  with identification-level quality of service (the pipe's server cannot
  impersonate it), checks that the pipe is owned by its own user and that
  its DACL is protected and allows that user alone, reads one JSON line
  within 30 seconds, and closes it before the agent starts.
- The payload is the FIFO's, byte for byte
  (`{"capture_session_id", "token"[, "credential_shim_key"]}` and a
  newline; `relay::credential_payload_line`), and the readers share its
  framing. The shim key would travel the same way, but no shim runs on
  Windows (below).

As on Unix, the token is never in the relay's or the agent's argv or
environment, nor in a file: a pipe's contents exist only in the kernel's
buffer. The name, which is in the relay's argv, is not a secret: a process of
the same user that reads it and connects before the relay takes the
credential, and the relay then fails the launch (`another process is
connected` or `does not exist`) rather than running without it. That is the
FIFO's exposure on Unix, where a same-user process can open the FIFO by its
path; neither guards against a hostile process with the user's full
privileges, which can read the device's token cache or the relay's memory
(§ Remote-mode launch in [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-mode-launch-device-relay)).

**Why a named pipe and not an inherited handle.** `std::process::Command`
starts every child with `bInheritHandles = TRUE` and has no stable way to
pass `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`, so an inheritable handle would reach
every process `ah` starts while it exists, and the relay would have to
un-inherit it before starting the agent. The relay is also started by more
than one substrate (`tokio::process` without a sandbox, the job-object
launcher with the default sandbox), each of which would need its own handle
list. A name survives every substrate unchanged, which is why Unix chose a
FIFO path over a descriptor too.

**Trust.** The agent trusts the proxy's CA per process, exactly as on Linux:
the relay sets the same trust variables (`NODE_EXTRA_CA_CERTS`,
`SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `CODEX_CA_CERTIFICATE`,
`GROK_EXTRA_CA_BUNDLE`, `GOOSE_CA_CERT_PATH`, per `TrustEnvFlags::for_agent`)
to the verified CA in the launch's directory. The research of Q41 found each
of those loaders platform-independent (Node and Bun's extra CA, Codex's
`CODEX_CA_CERTIFICATE`, grok's and Goose's own loaders); none has been run on
Windows. Nothing makes the proxy CA trusted in the Windows certificate store:
RLP-AREQ2 and [Remote-LLM-Proxy-Trust.md](Remote-LLM-Proxy-Trust.md) cover
macOS only, and that is a gap. An agent that verifies only against the
system's trust store is therefore refused on Windows (below).

**Agents.** Served: every agent remote mode serves on Linux whose trust is
per process, among them Claude Code, Codex, grok, OpenCode, Amp, Goose,
Gemini CLI, Qwen Code, Copilot CLI, cursor-agent and the ACP client bridged
to Claude Code, Codex, OpenCode or grok. Refused before anything is opened:

- `agy` (and the ACP client is never bridged to it), whose Go frontend
  verifies only against the Windows certificate store, as on macOS (Q11):
  `` `agy` verifies TLS only against the Windows certificate store, and
nothing on Windows makes the LLM proxy's CA trusted there yet (RLP-AREQ2
covers macOS only); the launch is refused rather than sent to the provider
directly. List `agy` in llm-proxy.direct-agents to launch it with this
device's own login``;
- the launches refused on every platform (the Cursor and Antigravity GUIs,
  `cloud-*`, an ACP client without a served bridge).

A held login's session-scoped configuration directory (`CODEX_HOME`,
`GROK_HOME`, Gemini CLI's and cursor-agent's directories) holds the
placeholder login, but on Windows the agent's other configuration entries are
not linked into it (the links are symbolic links, which Windows grants only
with Developer Mode or a privilege): the agent runs with its default settings
for that session.

**Sandbox.** The default Windows sandbox runs the relay as the first process
of its job object, with the interpose shim injected; without
`--allow-network` the shim's policy is `loopback_only`, under which the relay
could listen for the agent but never reach the proxy, and the policy has no
egress allowlist that could admit the proxy alone. Such a launch is refused
before the relay is prepared, naming `--allow-network` and `--no-sandbox`
(`windows_job_object_refusal`), as the macOS Seatbelt launch is (G16). With
`--allow-network` the relay runs in the job object and the pipe is opened
from inside it: the relay keeps the user's token there (the launcher uses no
AppContainer), so the owner-only DACL admits it. An AppContainer placement
would need the container's SID in the DACL and is not built.

**Credential shim.** Where the shim runs on Windows is the open Q2 of
[3rd-Party-Agents/Credential-Switching-Shim.md](3rd-Party-Agents/Credential-Switching-Shim.md#open-questions),
with or without the sandbox, so no shim runs on Windows
(`windows_placement_unsupported` without a sandbox,
`sandbox_placement_unsupported` in the job object) and the session's account
switches are substituted, as for an agent of unknown version.

**Tests.** Platform-neutral, run on Linux: `credential_pipe::tests` (the
pipe name and its refusals, the security descriptor and every way a
descriptor fails the owner-only check, SIDs compared in canonical form so
an SDDL alias such as `LA` matches), `relay::tests`
`credential_payload_line_round_trips`,
`credential_payload_line_refuses_invalid_credentials` and
`credential_line_frames_the_first_line` (the payload and framing both
platforms share), and in `ah-cli`
`windows_job_object_refuses_only_a_sandboxed_launch_without_network`,
`windows_refuses_only_the_agents_that_trust_only_the_system_store`,
`relay_placement_runs_no_shim_on_windows` and
`a_windows_host_falls_back_to_substitution`. Windows only
(`credential_pipe::windows_impl::tests`, compiled for
`x86_64-pc-windows-gnu`, not yet run): a round trip with the shim key, after
which the pipe is gone; a second server instance of the same name refused; a
second client refused while the first is connected; neither end inheritable
and the created pipe passing the owner-only check; `cmd.exe` unable to read
the pipe once the relay has; and a pipe that grants Everyone access refused
by the relay.

## The relay's tunnel log (decision Q104)

_Decision Q104 (2026-10-29; Q103 is taken by a change pending elsewhere)._

**Why.** An agent learns that a tunnel was refused, never by which hop or why.
Claude Code 2.1.312 reports any non-`200` answer to its `CONNECT` as
`Couldn't connect through your proxy (ERR_PROXY_TUNNEL) — the proxy refused
the tunnel: check its credentials and that it allows this host`, after retrying
(measured with `claude -p` and a stand-in proxy answering every `CONNECT`
`502`: about 50 `CONNECT`s to `api.anthropic.com` over three minutes before
that message; a `403` is retried the same way). OpenCode 1.19.4 behaves differently: it retries a `CONNECT` `502` nine times over 66 s and a `403` once, failing within 5 s, which is why the proxy answers its own policy refusals `403` since decision Q111 ([Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)). Before Q104 the device relay, which answers most of those
refusals itself, logged them only on its stderr, which in an interactive
session is the agent's terminal and is drawn over by the agent's screen, and
it did not log the most frequent ones at all (a target it could not dial from
the device, a proxy it could not reach). The fleet report behind Q104 (an
interactive `ai --ah-lite --no-tmux claude` that never got a reply, with no
`/v1/messages` in the proxy host's log) could therefore not say which tunnel
was refused.

**Rule.** Every request the relay answers is recorded once, on the relay, with
its method, its target (a `CONNECT`'s `host:port`; any other request's scheme
and authority, without user information, path or query), the host, the route (`remote_proxy`, `device` or `none`),
the status the agent was answered and, for a refusal, the reason code and a
detail:

| Refusal                                                             | Status              | Code                                                                                          |
| ------------------------------------------------------------------- | ------------------- | --------------------------------------------------------------------------------------------- |
| A non-provider target the device cannot reach (dial, timeout)       | `502`               | `remote_relay_tunnel_failed` (detail: the dial error)                                         |
| The remote proxy cannot be reached, or closes before answering      | `502`               | `remote_relay_proxy_unreachable`                                                              |
| The remote proxy's name does not resolve, and no last address works | `502`               | `remote_relay_proxy_lookup_failed` (Q112)                                                     |
| The remote proxy's certificate is not the verified CA's             | `502`               | `remote_relay_proxy_tls_failed`                                                               |
| A refusal of the remote proxy, passed on verbatim                   | proxy's             | the proxy's JSON `error` (`remote_proxy_capture_session_rejected`, …)                         |
| Not `CONNECT`; a malformed head or target; a guest without its key  | `405`, `400`, `407` | `remote_relay_connect_only`, `remote_relay_bad_request`, `remote_relay_guest_access_required` |

Where it is recorded:

- `relay-tunnels.jsonl` in the launch's output directory
  (`$AH_REQUEST_CAPTURE_OUT_DIR`, else
  `$TMPDIR/agent-harbor/request-capture/<agent>/<session>/`; owner-only, its
  path is in `launcher.json` as `tunnel_log`): one JSON line per request,
  `{"time", "method", "target", "host", "route", "outcome": "refused" |
"tunnelled", "status", "code", "cause", "detail"}` (`cause` since Q115). Opened tunnels are recorded too,
  so the file also says which hosts the agent reached and how. On Unix the
  file is opened without following a symbolic link, must be a regular file of
  the user with one link, and is made `0600` in a directory made `0700` (a
  directory of another user is refused, and the relay runs without the
  file). Since Q115 the directories above it, from
  `request-capture/` down, are `0700` too
  ([§ Q115](#refusals-that-say-why-and-the-address-a-lookup-leaves-out-decision-q115)). The file is bounded: past 4 MiB it records refusals only, and past
  8 MiB one `{"outcome": "log_full"}` line and nothing more; the `tracing`
  log and the end-of-session line still count every refusal (the tally keeps
  at most 256 distinct host and code pairs, the rest counted as one).
- The relay's `tracing` log (`warn` for a refusal, `device relay: refused a
request`; `debug` for an opened tunnel).
- Once the agent has exited, when the terminal is the operator's again, one
  line on the relay's stderr names what it refused:
  `[llm-api-proxy] device relay: refused N request(s) the agent made: <host>:
K <code> (<cause>), …; every tunnel is logged in <path>`, each host once,
  most frequent first (Q115; before it `<host> (<code>) xK` in the order of
  the codes' names).

Nothing recorded is secret: a target is a host and a port, a refusal of the
proxy is recorded by its status and code (the proxy never echoes the token),
and neither the device token nor the capture session id, nor any header,
query or body, is written. Every field is cut to 256 characters with control
and non-ASCII characters replaced by `?`, since the `tracing` log and the
end-of-session line reach a terminal. The relay
sees no path inside a tunnel: the remote proxy logs the paths it refuses
(`remote_proxy_path_refused`, with host, method and path), and since Q104 it
also logs, with the target and a code, the `CONNECT` refusals it answered
without a line before: a target outside its routes
(`remote_proxy_connect_unrouted`, now a JSON body), a malformed target
(`remote_proxy_connect_bad_target`), an auth host its CA does not permit
(`remote_proxy_ca_rotation_required`) and a request naming no capture session
(`remote_proxy_capture_session_required`).

**What the fleet reports show, read with this rule.** 🚧 The cause is not
established. Two reports, both Claude Code 2.1.312 under `ai --ah-lite`:

- Linux, interactive (`--no-tmux`): `ERR_PROXY_TUNNEL`, retried; the proxy
  host logged the capture session issued, the two path refusals above
  (answered `403` inside an open tunnel, not tunnel refusals) and no
  `/v1/messages`. One-shot `-p` on Linux answers.
- macOS, one-shot (`-p hi`, pin 52c70a86, proxy trust reported OK): no
  output until killed at 300 s; the proxy host logged `issued capture
session … agent=claude` and nothing after it. Codex on the same device
  answers through the same relay and proxy, so the device's path to the
  proxy works for Codex.

Every `CONNECT` refusal the remote proxy can give for `api.anthropic.com` once
a capture session is issued was already logged on the proxy host, and the
reports have none, so whatever stopped Claude Code happened on the device: a
refusal the relay answered itself (which the pin's relay did not log), or no
tunnel request reaching the relay at all. Open hypotheses, none favoured:

- something in how Claude Code 2.1.312 opens its tunnels or uses the proxy
  variables, which Codex does not share;
- how it reads its credentials (on macOS the Keychain before the file), so
  that it waits or fails before its first model request;
- the session's projection of its login or settings (the placeholder, the
  subscription type, the connector configuration);
- the relay's own refusals: `remote_relay_proxy_unreachable` (the relay
  opens a connection to the proxy per tunnel, and without the sandbox
  resolves the proxy's name each time) or `remote_relay_tunnel_failed` for a
  non-provider host Claude Code waits on. _Confirmed for the first one on
  2026-10-31 and 2026-11-02 by the tunnel logs of fleet sessions: a device's
  `.local` lookups failing for seconds at a time. Addressed by Q112
  ([§ Transient failures while the agent runs](#transient-failures-while-the-agent-runs-decision-q112))._

The same composition with the real Claude Code 2.1.312 and 2.1.300, on a
held claude.ai login and on a setup token, completes its turn through the
real relay and proxy on Linux here (§ Tests); it was not run on macOS. The
next occurrence is identified by `relay-tunnels.jsonl` (every request the
relay answered, or its absence if Claude Code never reached the relay) and
the relay's end-of-session line on stderr.

**Tests.** `crates/llm-api-proxy/tests/device_relay.rs`
`device_relay_logs_every_refused_tunnel_with_its_host_and_reason` runs the
real relay and `serve-remote` with the probe agent: a target the device cannot
reach is refused `502` and logged with its host, route, code and dial error, a
refusal of the proxy (an unknown capture session) is logged with the proxy's
code (and on the proxy), the provider tunnel is logged as opened, neither the
token nor the capture session reaches the file, and the relay names each
refusal on its stderr once the agent exits. Before Q104 the file did not
exist. `serve_remote.rs` `serve_remote_refuses_unrouted_connect_without_dialing`
checks the proxy's line for an unrouted target; `relay_log::tests` the file,
its mode and the summary line.

## Claude Code keeps the version it was launched at (decision Q104)

A remote-mode Claude Code launch sets `DISABLE_AUTOUPDATER=1` in the agent's
environment, as the last word over anything the operator exported. It is
Claude Code's documented switch
([settings, environment variables](https://code.claude.com/docs/en/settings#environment-variables));
read from the bundle of 2.1.312, it outranks `autoUpdates: false` in
`~/.claude.json`, which a native install ignores when
`autoUpdatesProtectedForNative` is set. Nothing is written to the user's
settings. `DISABLE_UPDATES`, which also disables `claude update`, is not set:
updating stays possible, by the operator.

_Rationale._ What the proxy does for a Claude Code session rests on the
versions it was read from and measured on: the placeholder logins (Q40, Q99),
the path allowlist (Q42), the credential-switching strategy, which is chosen
per measured version
([3rd-Party-Agents/Claude-Code.md § Credential switching](3rd-Party-Agents/Claude-Code.md#credential-switching)).
An update Claude Code installs itself, during a session or for the next one,
takes the device off the fleet's pinned version to one nobody checked: in the
fleet report the device's Claude Code updated itself from the pinned 2.1.300
to 2.1.312, whose new requests the allowlist refused. Which version runs is
the fleet's decision (its pin, the package manager, `claude update`), not the
agent's. Devcontainer and VM guests get the same variable (Q65's payload is
built from the same overrides).

_Which launches._ Only a launch of Claude Code in remote mode: `[llm-proxy]
url` is set and `claude` is not in `direct-agents` (Q5, Q31). `ai --ah-lite`
runs `ah claude …`, so on a device in remote mode it is covered; the device
of the fleet report was (the proxy host issued its capture session). A local
launch, `ai --ah-lite` on a device without a remote proxy among them, does
not set the variable, and Claude Code may update itself there as before. 🚧
Open: whether local launches should set it too is the operator's decision
(nothing in a local launch rests on a measured Claude Code version the way
the proxy does, but the fleet pin applies to them as well).

**Tests.** `remote_llm_proxy::tests::claude_remote_launch_disables_the_auto_updater`;
`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
`e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated`
checks the stand-in agent's environment (the device's own environment does
not set it); and the real Claude Code below runs with it although the
environment given to `ah` does not set it.

**The real Claude Code.** `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
`e2e_real_claude_tui_in_the_fleet_environment_reaches_its_connectors_and_logs_every_refusal`
runs the real Claude Code TUI through `ah claude --no-sandbox --working-copy
in-place --fs-snapshots disable --home-isolation host` (the `ai --ah-lite`
composition) in a private tmux pane, without the switches that turn its
non-essential traffic, telemetry and auto-updater off, on the proxy host's
held claude.ai login and on its setup token: each turn is answered through
the proxy with the account's credential, none of the claude.ai connector
requests of Q104 is refused (`POST /api/artifacts/mcp`, `GET
/mcp-registry/v0/servers` and `GET /api/frame/contract/latest` are
forwarded), every provider tunnel is in the tunnel log as opened and the only
refusals there are the hosts the test seam keeps off the network
(`downloads.claude.ai`, `github.com`, `raw.githubusercontent.com` with
2.1.312), each with its host and code, and Claude Code ran with
`DISABLE_AUTOUPDATER=1`. Run with Claude Code 2.1.312 and 2.1.300 in a
private network namespace; before Q104 it failed on the refused
`/api/artifacts/mcp`.

## Failure behaviour

An unreachable proxy, a fingerprint mismatch, or a rejected token fails the
launch with a diagnostic. There is no silent fallback to direct provider
access. A fallback would send traffic around the user's chosen controls.
The only direct launches in remote mode are the configured ones of
§ Which agents remote mode applies to (Q31), each announced on stderr.

A call that fails while connecting is first repeated within a bounded
budget ([§ Transient connection failures](#transient-connection-failures-decision-q103)).
Once the agent runs, each tunnel the relay opens to the proxy is repeated in
the same way within a budget of its own, and a failed lookup falls back to the
proxy's last working address
([§ Transient failures while the agent runs](#transient-failures-while-the-agent-runs-decision-q112)).
When the proxy closes the launch's capture session while the agent runs
(`403` `remote_proxy_capture_session_expired`, or `..._rejected` for a
session it no longer knows), the relay opens a new one with the launch's
own capture-session request and repeats the refused tunnel once, recording
it in the tunnel log
([LLM-Request-Capture.md § LRC-AREQ5](LLM-Request-Capture.md#lrc-areq5)).

Remote mode applies with or without `--no-monitoring`. It refuses, with a
diagnostic, the launches it cannot route: a devcontainer or VM guest without a
channel to the host's loopback, or running an agent a guest is not yet
served for (RLP-AREQ5,
[§ Devcontainer and VM guests](#-devcontainer-and-vm-guests)), an ACP
client whose bridged command names no agent it serves (Q96,
[§ The ACP client](#the-acp-client-decision-q96)), on a native Windows device
`agy` and a default-sandboxed launch without `--allow-network` (Q97,
[§ Native Windows devices](#-native-windows-devices-decision-q97)), browser-automation agents
and the Cursor GUI, whose window belongs to
the running Cursor application (Q47,
[Remote-LLM-Proxy-Cursor.md § The Cursor GUI](Remote-LLM-Proxy-Cursor.md#the-cursor-gui-decision-q47)),
and the Antigravity GUI, whose launch attaches to the running Antigravity
application (Q56,
[Remote-LLM-Proxy-Goose-Qwen-Copilot.md § The Antigravity GUI](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#the-antigravity-gui-decision-q56)). A Go-based agent on macOS (agy, Q11 as
amended by RLP-AREQ2) is launched only when the system trust settings trust
the verified proxy CA, which installation sets up; otherwise the launch fails
naming `ah health fix-proxy-trust`, and never changes the trust itself (🚧
implemented, macOS verification pending,
[Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)).
A session under a repository LLM policy is served: the capture session
carries the policy and the proxy host holds its account choice to it; the
launch fails before the agent starts only when no proxy-host account
satisfies it (`disjoint-repository-llm-policy`, never a direct launch;
RLP-AREQ6,
[Credentials-Management.md § Repository LLM policy in remote mode](Credentials-Management.md#-repository-llm-policy-in-remote-mode)).

### Transient connection failures (decision Q103)

Before its agent starts, a launch in remote mode makes a handful of network
calls: the server's proxy registration and, when the device holds no usable
token, a device-token registration (`/api/v1/llm-proxy/...` on the Agent
Harbor server); the proxy's CA certificate when the cached one is stale, and
the capture session (`/.well-known/agent-harbor/...` on the proxy); and, for
the Linux namespace sandbox, the lookup of the proxy's host name (Q93). A
call that fails **while connecting** is repeated before the launch is
refused:

- **Repeated:** a connection refused, reset or timed out while connecting,
  an unreachable host or network, a host that is down (`EHOSTDOWN`), a full
  file table (`ENFILE`, or `EMFILE` for the process's own limit; since
  Q115), and a failed name resolution (including a
  resolver that answers `EBUSY` or `EAI_AGAIN` for a `.local` name). These
  fail before the request is sent, so repeating a `POST` cannot open a second
  capture session or issue a second token. A name that does not resolve is
  repeated too: an mDNS responder that is busy can answer "no such name", so
  the device cannot tell a transient lookup failure from a permanent one.
- **Never repeated:** a TLS failure (an untrusted or mismatched certificate,
  a handshake the peer did not complete), every answer from the server or
  the proxy whatever its status (a refusal, a revoked token, `4xx`, `5xx`),
  and every failure after the request was sent.
- **Bounded:** each call to the proxy, and since 2026-11-07 each call to the
  server, retries included, gets 30 seconds. A server that accepts the
  connection and never answers (a database stall behind it) fails the
  launch as unreachable, naming the call, instead of holding it before its
  agent starts.

The delays are 250 ms, 500 ms, 1 s and 2 s, **3.75 s in all, for the whole
launch**: every call of one launch draws from the same budget, so a launch
whose server or proxy is really down fails within a few seconds of the
failures themselves, however many calls it makes. Each retry is logged
(`warn`, naming the endpoint, the attempt and the failure); nothing extra is
printed on stderr, because a retry that succeeds changes nothing the user
sees. When the budget is spent, the launch fails with the diagnostic of
§ Failure behaviour, which adds how often it retried, for example
`the Agent Harbor server <url> is unreachable: <failure> (retried 4 times
over 3.75 s as a transient connection failure)`.

_Rationale._ On a fleet, a `.local` lookup or a listener can be unavailable
for a moment, and a one-shot launch that refuses at once fails a run that
an immediate retry would have served. A short, bounded retry keeps the
refusal for a server or proxy that is really down, with the same diagnostic,
and does not repeat anything a retry could apply twice or that a retry
cannot fix. No flag, configuration key or environment variable is added.

### Transient failures while the agent runs (decision Q112)

Q103 covers the calls a launch makes before its agent starts. Once the agent
runs, the device relay opens a new connection to the remote proxy for every
provider `CONNECT`, and unless the launcher gave it an address
(`--remote-proxy-dial`, the sandboxed launch of Q93) it looks up the proxy's
host name for each one. Before Q112 a single failed lookup or refused
connection was answered `502` (`remote_relay_proxy_unreachable`) at once.
Claude Code reports that as `ERR_PROXY_TUNNEL`; a burst of them uses up its
own retries and ends the turn.

That is what the fleet saw. On 2026-10-31 a Claude Code session on xps-nixos
(Wi-Fi, `--no-sandbox`) had 94 refusals in 14 minutes. During the same
period, 3 of 40 lookups of the proxy's `.local` name on that device answered
"no such name", while TCP connections and TLS handshakes to the proxy
completed. On 2026-11-02 sessions on nixos-ci-bare-001 and xps-nixos stopped
with `ERR_PROXY_TUNNEL` while the proxy on macbook-2012 was up, with no
restarts and no warnings. On xps-nixos the device's mDNS was failing after a
system redeploy. The proxy was never the cause: no refusal in those windows is
an answer of the proxy.

**Why a long-running relay stays broken while a new launch works.** On a
NixOS device, a Nix-built program such as the relay resolves names through
`nscd`. It cannot load the host's mDNS module itself, so in-process it fails
every `.local` lookup with `EBUSY` (`Device or resource busy (os error 16)`),
while DNS names still resolve. After one failed or timed-out exchange with
`nscd`, glibc stops asking `nscd` for that process's next 100 host lookups
(`NSS_NSCD_RETRY`) and resolves them in-process. The count covers every host
lookup the process makes, including those for the non-provider targets it
tunnels from the device. So a single moment of
`nscd` trouble costs a long-running relay about 100 failed tunnels in a row,
while a process started meanwhile still asks `nscd` and resolves the name.

The tunnel logs of the device's relays show exactly this, before and after
the move of the proxy to macbook-2012:

- every long run of `remote_relay_proxy_unreachable` spans 100 to 104 tunnel
  log lines, or a multiple of 100 when the next attempt to use `nscd` failed
  too;
- runs in different relays start in the same second;
- the device's `nscd` (`nsncd`, 8 workers) logged "timed out waiting for an
  available worker" and restarted twice in the same hours.

Hiding `nscd` from a process on that device reproduces the lookup failure:
the `.local` name fails with `EBUSY`, and the `home.arpa` name of the same
proxy resolves. Repeating the lookup within a few seconds cannot help here,
because the next 100 lookups all fail; the remembered address below can.

**Rule.** For each provider `CONNECT`, the relay reaches the proxy as follows:

1. **It looks the name up.** When the launcher gave an address
   (`--remote-proxy-dial`), there is no lookup, and that address is used.
   Otherwise it tries each address the lookup returns, in order, with the
   remembered address (below) first when it is among them. A lookup that has
   not answered after 5 s counts as failed: an overloaded `nscd` can hold a
   lookup for that long while the agent waits on its `CONNECT`.
2. **It remembers the address that worked.** A connection whose TLS
   handshake completed against the verified CA records the address it was
   made to. When a later lookup fails (an error, or no address), the relay
   dials the remembered address instead. The handshake still verifies the
   URL's host against the verified CA, so this changes only the route, never
   what is trusted, as in Q93. A lookup that succeeds is tried first, so a
   proxy that moved to a new address is followed; when none of its addresses
   can be reached and it left the remembered address out, the remembered
   address is dialled too (Q115). Every completed handshake
   replaces the remembered address. Until one has completed, there is
   nothing to fall back to.
3. **It repeats a transient failure.** A lookup that failed (other than by
   timing out) with no remembered address to fall back to, or a connection
   that failed with one of Q103's transient I/O errors (refused, reset,
   aborted, not connected, an unreachable host or network, an address not
   available, a busy resource, an interrupted call, and since Q115 a host
   that is down and a full file table), is repeated
   after 250 ms, 500 ms, 1 s and 2 s (Q103's schedule). The budget belongs to
   **each tunnel**: a session runs for hours and opens thousands of tunnels,
   and one shared budget would be spent by the first blip. Each tunnel still
   adds at most 3.75 s, plus the time of its attempts, before it is refused.
4. **It repeats nothing else.** These are never repeated: a TLS failure (a
   certificate that is not the verified CA's stays untrusted, and a handshake
   the peer did not complete counts as one, as in Q103); a lookup that timed
   out; a connection or handshake that timed out, since it has already waited
   30 s, longer than the whole budget, and an attempt in which any of the
   looked-up addresses timed out; and every failure after the relay sent its
   `CONNECT` to
   the proxy, including every answer of the proxy, as in Q103. The agent's
   bytes are held until the tunnel is open, so a repeated dial never sends
   anything twice.

When the budget is spent, the tunnel is refused `502`, and the code says
which step failed:

| Failure                                                                             | Code                               | Detail                                                                                                                                                          |
| ----------------------------------------------------------------------------------- | ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The lookup failed, and no remembered address could be reached                       | `remote_relay_proxy_lookup_failed` | `name lookup of <host> failed: <error>` (and, when the remembered address was tried, `; its last working address <address> failed too: …`), plus the retry note |
| The connection failed or timed out                                                  | `remote_relay_proxy_unreachable`   | `no connection to <host>:<port> (<address>): <error>`, plus the retry note                                                                                      |
| The lookup answered, its addresses and the remembered one it left out failed (Q115) | `remote_relay_proxy_unreachable`   | `no connection to <host>:<port> (<address>): <error>; its last working address <address>, which the lookup left out, failed too: …`, plus the retry note        |
| The handshake timed out                                                             | `remote_relay_proxy_unreachable`   | `no TLS handshake with <host>:<port> (<address>): timed out after 30 s`                                                                                         |

The retry note is `(retried N times over S s as a transient connection
failure)`, as in Q103. It is left out when the tunnel was not retried. Each
retry is logged at `warn` (the proxy, the attempt, the failure and the next
delay). A dial that falls back to the remembered address logs it at `warn`.
A tunnel that opens after retries logs it at `info`. As in Q103, nothing
extra is printed while the agent runs, because a retry that succeeds changes
nothing the user sees. The tunnel log and the end-of-session line (Q104)
name the final refusals.

The same dial serves the credential shim's link (`ShimLink`, which has its own
reconnect back-off on top) and a guest relay (RLP-AREQ5).

**Recovery.** The relay never needs a restart to recover:

- While lookups fail, every tunnel goes to the remembered address at once,
  without spending its retry budget. The ~100-lookup stretch of glibc's
  in-process fallback therefore costs no tunnel.
- When the proxy really moved and its old address refuses, the tunnel is
  repeated within its budget. A lookup that works again is used at once,
  and the next completed handshake remembers the new address.
- Only a relay that has never completed a handshake has no address to fall
  back to. A relay starts with `nscd` in use, so its first lookup is the
  ordinary one.

_Rationale._ The proxy's address rarely changes, while a device's name
service fails for seconds or, through glibc's fallback, for a hundred lookups
at a time (a busy mDNS responder, an overloaded `nscd`, a Wi-Fi reconnect, a
redeploy that restarts the responder). The remembered address removes the
dependency on the name service for every tunnel. The retry covers the
moments when no address works, such as a reconnect or a restarted listener.

- **Pinning the address for the whole session** (resolving once, as Q93 does
  for the sandbox) was rejected. A proxy that moves to a new address would
  then break every tunnel until the session is relaunched, whereas a lookup
  that succeeds always wins here.
- **A longer budget** was rejected. The agent retries on its own, and a proxy
  that is really down must still be refused within seconds, so that the
  agent's error and the tunnel log say so.
- No flag, configuration key or environment variable is added.

**Tests.**

- `crates/llm-api-proxy/tests/device_relay.rs`
  `device_relay_rides_out_a_proxy_listener_that_is_down_for_a_moment` runs
  the real relay and `serve-remote` with the probe agent. The proxy's port
  refuses connections until about a second after the relay starts, then
  forwards to the proxy. The probe's provider request is served, the tunnel
  log records it as opened, and the relay's log shows the retries. Before
  Q112 the request was refused `502` (`remote_relay_proxy_unreachable`).
- The dial's unit tests in `crates/llm-api-proxy/src/remote/relay_dial.rs`
  run against real loopback listeners, with a scripted
  lookup standing in for a resolver that fails on demand, which the system
  resolver cannot be made to do:
  - a failed lookup falls back to the remembered address;
  - a lookup that fails for 150 dials in a row (glibc's fallback stretch)
    costs none of them: each goes to the remembered address on its first
    attempt, with no retry, and the dial follows the name as soon as it
    resolves again;
  - a successful lookup replaces the remembered address, and the remembered
    address is tried first when a lookup returns it among several;
  - a lookup that never answers falls back to the remembered address within
    the lookup timeout, and without one is refused at once, not repeated;
  - a timeout among an attempt's addresses is never repeated, in either
    order;
  - a failed lookup with no remembered address is repeated, then refused
    with `remote_relay_proxy_lookup_failed` and the retry note;
  - a refused connection is repeated within the tunnel's own budget;
  - TLS failures and timeouts are classified as never repeated.
- `crates/llm-api-proxy/src/remote/relay.rs`
  `dial_remembers_only_an_address_that_completed_a_verified_handshake` runs
  the relay's own dial against two loopback TLS listeners: an impostor with
  another CA's `localhost` certificate is refused and not remembered, the
  verified proxy is remembered, and a later failed lookup reaches it at that
  address with the handshake verified again.

#### Refusals that say why, and the address a lookup leaves out (decision Q115)

_Decision Q115 (2026-11-05)._

**Why.** A Claude Code session on a macOS device answered every request with
`ERR_PROXY_TUNNEL` for three and a half hours, until it was restarted. Its
tunnel log held 255 refusals: 254 `remote_relay_proxy_unreachable` (`No route
to host`, retried 4 times) and one `remote_relay_proxy_lookup_failed`, the
moment the device's system file table was full. The route to the proxy host
had failed, and from then on the proxy's `.local` name resolved, but only to
the host's other addresses, every one unreachable. The address the relay had
remembered, which had served its tunnels for two days, was no longer in the
answer, and Rule 2 used a lookup that succeeds as it was. Whether that address
was reachable during the outage is not known. The cause was also hard to read
from what the session showed: the agent was told only "the remote LLM proxy
could not be reached", and the end-of-session line named the single lookup
failure first, because it ordered entries by the codes' names, which read as
the cause of all 255.

**Rule.**

- **The address a lookup leaves out.** When every address a successful lookup
  answers fails to connect, and the remembered address is not among them,
  the attempt dials the remembered address as well before it counts as
  failed (logged at `warn`). The lookup's answer is still tried first, so a
  proxy that moved is followed, and the handshake still verifies the URL's
  host against the verified CA, so only the route changes. When the
  remembered address fails too, the refusal is `remote_relay_proxy_unreachable`
  with both failures in its detail. The attempt is repeated only when both
  failures are transient.
- **More passing errors.** `EHOSTDOWN` (a host that is down), `ENFILE` (the
  system's file table is full) and `EMFILE` (the process's own limit) are
  transient, for the relay's dial and for the launch's calls (Q103), next to
  the errors Q103 lists. Rust's `io::ErrorKind` leaves all three
  `Uncategorized`, so before Q115 a connection that failed with one was
  refused at once. A full table frees itself as other connections close.
- **A cause in every refusal.** Each refusal the relay makes itself carries a
  _cause_: the step that failed and the OS error class, with the error's
  symbolic name, and no address. Examples: `No route to host (EHOSTUNREACH)`,
  `proxy lookup failed: Too many open files in system (ENFILE); last working
address: No route to host (EHOSTUNREACH)`, `connection timed out after 30 s`,
  `the proxy's certificate is not the verified CA's`. The cause is used in
  three places:
  - the `message` of the relay's JSON answer to the agent's `CONNECT`, with
    the retries, for example `proxy unreachable: No route to host
(EHOSTUNREACH), retried 4 times`. The status stays `502 Bad Gateway`
    and the `error` field stays the code. What an agent shows of the answer
    is the agent's: Claude Code 2.1.312 shows `ERR_PROXY_TUNNEL` for any
    refused `CONNECT` (§ The relay's tunnel log);
  - a `"cause"` field in the tunnel log's line and in the `warn` event, next
    to the `detail`, which can be cut at 256 characters before its last
    failure;
  - the end-of-session line, which counts refusals by host, code and cause,
    and names each host once with its most frequent refusal first:
    `refused 255 request(s) the agent made: api.anthropic.com: 254
remote_relay_proxy_unreachable (No route to host (EHOSTUNREACH)), 1
remote_relay_proxy_lookup_failed (…); every tunnel is logged in <path>`.
    Hosts are named in the order of their totals.

  None of these carries a header, a token, the capture session or a path. A
  cause is built from an I/O error's class or a fixed sentence. Before Q115
  the relay answered `the remote LLM proxy could not be reached` for every
  failed dial.

- **Room for tunnels.** The relay raises its own soft descriptor limit
  (`RLIMIT_NOFILE`) at start, to the hard limit but at most 10240. macOS
  starts a process with a soft limit of 256 and refuses a soft limit above
  `OPEN_MAX` (10240), and every tunnel holds two of the relay's descriptors.
  The agent it starts gets the limit the relay was started with, so the
  relay changes nothing the agent sees. On the device two relays held 28
  descriptors each after 47 hours, so no leak was found. The raise is
  headroom for bursts of tunnels, and does nothing for a full system table
  (`ENFILE`).
- **The capture directories.** Every directory the launcher (`ah`) or the
  relay creates on the path of the launch's directory is created `0700`, and
  the existing ones of this user from `$TMPDIR/agent-harbor/request-capture/`
  down to the session's directory are made `0700` (best effort above the
  session's own). On the macOS device `request-capture/` and
  `request-capture/claude/` were `0755`, so any local user could list the
  session ids. `$TMPDIR/agent-harbor/` itself is shared with other features
  and is left as it is. A directory of another user, or a symbolic link, is
  never changed: each directory is opened without following a link, and its
  owner and mode are checked and changed through that descriptor. A launch directory given by `AH_REQUEST_CAPTURE_OUT_DIR` is
  made `0700`, and its parents are left as the operator made them.

**Recovery.** Nothing in the relay caches a failure. A dial looks the name up
again on every attempt, the remembered address changes only after a completed
handshake, and the accept loop goes on after a failed `accept`. So once the
cause clears, the next tunnel opens in the same relay. Not confirmed on a
device: the agents of the relays that outlived the outage were idle. One way
the relay could stay degraded is known but has not been observed. A lookup
runs on tokio's blocking pool (512 threads), and `LOOKUP_TIMEOUT` abandons the
wait, not the thread, so lookups that never return could fill the pool. Every
lookup would then time out, and only the remembered address would serve.

**Tests.**

- `crates/llm-api-proxy/src/remote/relay.rs`, the real relay with its
  listener, TLS and tunnel log, a loopback stand-in for the proxy, and an
  injected lookup and connect:
  - `the_relay_names_a_lookup_and_route_outage_and_recovers_without_a_restart`:
    after a working tunnel, lookups fail with `ENFILE` and then `EMFILE`
    while every connect fails with `EHOSTUNREACH`. Each tunnel is refused
    `502` with a message naming the lookup's errno, the remembered address's
    `EHOSTUNREACH` and the retries. With the lookup working again and the
    route still down, the message is `proxy unreachable: … (EHOSTUNREACH),
retried 4 times`, with no address or token. Once the faults clear, the
    next tunnel opens in the same relay, and the end-of-session line names the
    most frequent refusal first.
  - `a_lookup_that_leaves_out_the_proven_address_still_opens_the_tunnel`:
    the lookup answers only an address nothing listens on, and the tunnel
    opens through the remembered address. Before Q115 it was refused.
  - `the_relay_gives_back_every_descriptor_its_tunnels_open`: 26 rounds of a
    served tunnel and every refusal the relay makes (proxy unreachable,
    failed and timed-out lookup, untrusted certificate, the proxy's `403`, a
    device target that refuses, a request that is not `CONNECT`). The
    process's descriptor count is back at its baseline after the first round.
    It runs in a process of its own: nextest's, or a child of the test
    binary otherwise.
- `relay_dial.rs`: the remembered address serves a lookup that left it out,
  and the refusal names both when it fails too; `ENFILE`, `EMFILE` and
  `EHOSTDOWN` are repeated and the dial succeeds once they clear; the cause
  and the agent's message name the errno and the retries, with no address.
  `transient.rs`: the three errors are transient, and the error class names
  the errno.
- `relay_log.rs`: the summary orders by frequency (1 lookup failure and 254
  unreachable dials), and the file keeps the cause beside a long detail.
- `fd_limit.rs`: from a soft limit of 256 the relay raises its own limit
  (hard limit unchanged), and a child started with the restore still sees 256.
- `crates/llm-api-proxy/src/capture_dir.rs`: every created directory is
  `0700`, the existing `request-capture/` and `<agent>/` are tightened,
  `agent-harbor/` and a sibling session are left alone, an operator's
  parents are left alone, and a symbolic link's target is not changed.
- `tests/device_relay.rs`
  `device_relay_logs_every_refused_tunnel_with_its_host_and_reason` checks
  the end-of-session line's new form, `127.0.0.1: 1
remote_relay_tunnel_failed (Connection refused (ECONNREFUSED))`, from the
  real relay binary.

No flag, configuration key or environment variable is added.

## Several proxies and a slow or absent hub

_Serves: [RLP-AREQ8, RLP-AREQ9 and RLP-AREQ12](Remote-LLM-Proxy.md#high-availability-rlp-areq8-to-rlp-areq12)._
☐ Proposed 2026-11-13; waits for the operator's approval and for HA-Q1 to
HA-Q5. Nothing here is implemented: `[llm-proxy]` takes one `url`, and
`RemoteLlmProxy` has one address
(`crates/ah-config-types/src/llm_proxy.rs`).

### What fails today

A launch in remote mode makes the hub's `GET /api/v1/llm-proxy/registration`
the trust anchor even when the device holds a verified CA and a token
(`crates/ah-cli/src/llm_proxy_client.rs`, module comment, step 1; Q14: a pin
"can never replace it"). The call is bounded by the 30 seconds of
[§ Failure behaviour](#failure-behaviour) and then fails the launch: that is
what the operator saw on 2026-11-13, a hub that was up but too slow, with the
proxy healthy. Separately, the one proxy is one address, so the proxy's host
being down ends every session that went through it (`ERR_PROXY_TUNNEL` is
the agents' report of any refused `CONNECT`, § Failure behaviour).

### The proxy list

```toml
[llm-proxy]
# Ordered: the first healthy proxy serves a launch. A lone `url` stays valid
# and means a list of one.
proxies = [
  { name = "primary",  url = "https://<primary-host>:18443",  ca-sha256 = "…" },
  { name = "fallback", url = "https://<fallback-host>:18443", ca-sha256 = "…" },
]
```

Each entry has the keys of today's single proxy and its own state directory
(`<state>/<server key>/<proxy name>/`: verified CA, and the capture-session
record), because a CA is the proxy's own (§ Trust: [Two proxies](Remote-LLM-Proxy-Trust.md#two-proxies-tokens-cas-and-secrets)).
The device token stays one per device and vouching hub (Q28); every proxy
introspects it at the hub. Host names are written as infra's `Home-Network-Addressing.md` § 7 requires:
in the Nix configuration through its inventory accessors (`homeNet.nameOf`,
`netbird.addressOf`), never an IP literal or a `.local` name. Today
dotfiles' `config/llm-proxy.json` and `lib/hub-address.nix` name
`macbook-2012.local` and a NetBird address by hand, so HA-M3 generates the
list from the inventory. Agent Harbor's source names no host.

### Choosing and leaving a proxy

- **At launch**, the client probes `GET /.well-known/agent-harbor/health`
  (public, [Remote-LLM-Proxy.md § The proxy service](Remote-LLM-Proxy.md#the-proxy-service))
  of the proxies in order, each with a probe deadline of 2 seconds, and
  continues with the first that answers. It continues with a proxy whose
  probe failed only when none answered, so the failure names every proxy it
  tried.
- **While the agent runs**, the device relay (which already holds the token
  and the upstream address, Q6) counts a proxy as down after 3 consecutive
  failed probes at 2-second intervals or after the tunnel retries of Q112 are
  spent, whichever comes first: a failover budget of 10 seconds. It then opens
  a capture session on the next proxy with the binding it carries
  ([Remote-LLM-Proxy-Account-Selection.md § A binding the client brings](Remote-LLM-Proxy-Account-Selection.md#a-binding-the-client-brings))
  and sends later tunnels there. The agent's `HTTPS_PROXY` is the loopback
  relay and does not change, so the agent is not restarted. A request in
  flight when the proxy died fails and is retried by the agent as for any
  provider error.
- **Return** (RLP-AREQ12): the relay's own sessions stay on the fallback
  until it fails; a new launch goes to the primary once the primary's probe
  has passed for 60 seconds. This is the calm choice of HA-Q4; the
  alternative, immediate failback, makes a flapping primary move every
  session each time it flaps.
- **No proxy answers:** the launch fails with the proxies tried, each with
  its probe or tunnel error. The no-fallback-to-direct rule of
  § Failure behaviour is unchanged: going to another _proxy_ never goes
  around the chosen controls, and going direct is still refused.

### A launch without a live hub

The hub's report is still the trust anchor (Q14); what changes is that the
last report it vouched for is kept and used when the hub cannot answer.

- The client stores each report it receives in the per-hub state
  (`registration-report.json`, mode `0600`, with the time it was verified).
  The registration call gets its own deadline of **5 seconds**, shorter than
  the 30-second bound; the token issue and the proxy calls keep theirs.
- When the call times out, is refused or answers a server error, and a stored
  report exists, the launch uses it and prints one line on stderr saying the
  hub did not answer and the report of that date was used.
- The stored report is used only while all of these hold, and the launch
  otherwise fails closed in the same 5 seconds with a message that names the
  hub and the condition: the proxy's served CA fingerprint equals the stored
  report's (a rotation always changes it, so a rotation during a hub outage
  fails closed until the hub answers or the operator runs
  `ah servers proxy register`); the report is no older than
  `llm-proxy.report-max-age` (default 30 days); the CA's `not_after` has not
  passed. A hub that answers, even with an error code, is not "absent": an
  answered refusal fails the launch as today.
- A device with no stored token needs the hub once, to issue it. The fleet
  does that at provisioning (`ah servers proxy register` in `home-switch`),
  so a device is ready before an outage.

The hub's own slowness (370% CPU, #673) is fixed where it lives, in the pin
that carries that fix; this section exists so that a slow hub can no longer
stop a launch.

### The standby host: macbook-2009

_Decided 2026-11-18 (HA-Q3, HA-Q5): both fallbacks, the proxy and the
recordings hub, run on macbook-2009._ The host is a Core 2 Duo P7350 (2
threads, no AES-NI), 4 GiB of RAM (about 3.1 GiB free), one 5400 RPM disk at
about 55 MB/s, and its dossier forbids write-heavy SQLite/WAL and large heap
services. The design therefore keeps both services small and mostly idle, and
the acceptance is a measurement (HA-M4), not a hope.

- **The hub starts empty and stays bounded.** It does not copy the primary's
  20 GB database. It holds the recordings of sessions from the day it is
  named secondary (SR-AREQ5), and a retention window
  (`standby.retention-days`, default 14) after which a recording it holds is
  deleted, because the primary holds the history. The window is sized so the
  database stays under 4 GB, and the hub refuses new uploads with a clear
  error, rather than fill the disk, at 80 percent of its volume.
- **Writes are batched, not per frame.** The standby hub takes the frames the
  daemon uploads and commits them in groups, one commit every 2 seconds at
  most, with the database in WAL mode and `synchronous=NORMAL`; a crash can
  lose the last group, which the daemon re-sends because it resumes from the
  last acknowledged offset (AD-AREQ3), so no recording is lost. The target is
  fewer than 5 MB written per minute for 10 recording sessions.
- **No search, no fan-out, no analytics.** The standby hub runs with the
  features that read broadly off: no federated search index, no session
  analytics, no WebUI static assets beyond the health route. It exists to
  hold recordings and to answer `GET .../registration` and token introspection.
- **Memory is capped.** The hub's unit has `MemoryMax=1200M` and the proxy's
  `MemoryMax=800M`, leaving the host room for its exporters; the host's 8 GB
  swap and zram stay a last resort, and use of swap during the load run is a
  failed measurement.
- **The proxy writes almost nothing.** Capture logging is off (or on a
  bounded tmpfs of 64 MB). What it keeps on disk is what it must: the
  refresh state of the logins it holds, the affinity records and the
  capture-session records, a few small writes a minute.
- **TLS without AES-NI.** The proxy terminates TLS for each session and
  MITM-forwards it; on this CPU the cipher is ChaCha20-Poly1305, not AES-GCM.
  Its CPU cost is part of HA-M4's measurement.
- **Tokens with two hubs.** A device token is vouched for by the hub that
  issued it. The fallback proxy introspects at the secondary hub, so
  provisioning issues each device a token at both hubs
  (`ah servers proxy register` per hub); the primary's registration and the
  secondary's are independent authorities, as HA-Q2's recommended option
  states. HA-M1 reads how the proxy's verifier is configured and changes it
  to take its hub from its own configuration.
- **The dossier is amended** in `metacraft-labs/infra`
  (`docs/dossiers/macbook-2009.md` § 2): the two services join the live
  services, the hard placement constraint now names them as the exception with
  these budgets, and every other write-heavy service remains forbidden there.

If HA-M4's numbers miss, the finding goes to the operator with the numbers;
the placement is not loosened and no budget is relaxed to pass.

### Verification

See HA-M1 and HA-M2 of
[2026-11-13-LLM-HA.milestones.org](../milestones/2026-11-13-LLM-HA.milestones.org):
a hub that accepts and never answers, a hub killed, a proxy killed under a
streaming session, and a CA rotated during a hub outage.

## 🚧 Devcontainer and VM guests

_Serves: [RLP-AREQ5](Remote-LLM-Proxy.md#rlp-areq5-devcontainer-and-vm-guests-are-served-by-the-relay-on-the-host)._
🚧 Implemented for a host-network devcontainer and a local QEMU VM
(decisions Q63-Q66, gap G11 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps)); both
are verified in real guests, a container and a QEMU/KVM guest (§ Tests
below). Guests without a channel to the host's loopback, and some agents in a
guest, stay refused.

The proxy on the host serves the guest; the relay does not move into it. For
each guest session, the `ah` process that launches it starts a **guest
relay** on this host and keeps it serving for as long as it waits for the
session (`agent::remote_llm_proxy::guest::start_guest_relay`). The relay holds
the device token and the capture session, exactly as the relay of an agent on
this host does; the guest receives neither. One guest session, one capture
session, one relay listener, one guest key.

**How the guest reaches the relay (Q63).** The relay listens on this host's
loopback, on a port of its own, and the guest dials it over the channel its
executor already gives it for its callbacks to the host:

| Executor                                                      | Channel to the host's loopback                                                   | The guest's proxy host |
| ------------------------------------------------------------- | -------------------------------------------------------------------------------- | ---------------------- |
| Devcontainer, `--network host` (the default)                  | the container shares the host's network namespace                                | `127.0.0.1`            |
| Local QEMU VM (`--vm-orchestrator qemu`, `auto` on Linux)     | user-mode networking forwards the guest's gateway to the host's loopback         | `10.0.2.2`             |
| Devcontainer with `AH_DEVCONTAINER_NETWORK` other than `host` | none                                                                             | refused                |
| Tart and the other local VMs, remote and cloud VMs            | none (the fleet's `OpenTunnel` runs from the access point **into** the executor) | refused                |

A refused channel fails the launch before the guest boots, naming the network
and the channels that work. There is no fallback to direct provider access.

Both channels lead to the loopback of the host the guest runs on, which is the
host of the daemon that starts it. A launch whose `vm-sessions/launch`
endpoint is overridden to a daemon on another host (`AH_VM_SESSION_LAUNCH_URL`
naming anything but a loopback address or `localhost`) is refused the same
way. The launching `ah` decides the devcontainer's network from its own
`AH_DEVCONTAINER_NETWORK`, while the container is started by the daemon with
the daemon's; the launch request does not carry the network. When they
differ (a daemon started with `AH_DEVCONTAINER_NETWORK=bridge` serving an `ah`
without it), or when "host network" is not this host's (Docker Desktop on
macOS, whose host network is its Linux VM's), the guest's `127.0.0.1` is not
this host's loopback: its connection to the relay is refused and its agent
fails. That is fail-closed, not served: the guest holds only placeholders, the
proxy URL and the public CA, so it has nothing to send a provider directly,
and no other host's relay admits it without that relay's own guest key (Q64).
The diagnostic is the agent's connection error rather than a refusal before
boot; carrying the network in the launch request would turn it into one.

**How the relay knows its guest (Q64).** A host-network container shares the
loopback of every relay on the host, so a listener is not a capability by
itself. Each guest session therefore gets a **guest access key**: 256 random
bits generated on the host when the relay starts. The guest receives it as the
credentials of its proxy URL,
`HTTPS_PROXY=http://ah-guest:<key>@<proxy host>:<port>`, which HTTP clients
send as `Proxy-Authorization: Basic` (RFC 7617). The relay answers every
request without the key `407` (`remote_relay_guest_access_required`) before
it looks at anything else, compares the key in constant time, and never
forwards the guest's header: it builds its own `CONNECT` with the device
credential, as for any agent. The key is useless anywhere but at that one
listener: the remote proxy and the server never see it, and it does not
outlive the session.

**What the guest receives (Q65).** In remote mode the launch does not read
the host's credentials at all: the scoped credential payload that the session
ships to the guest (`credential_files` and `credential_env` of the
`vm-sessions/launch` request, delivered over the enrollment channel's
`ExecuteAgent`, never in the container's or VM's configuration) is the guest
relay's, and holds only:

- `HTTPS_PROXY` and `https_proxy` as above, and `NO_PROXY` limited to the
  guest's loopback;
- the verified CA certificate, and for OpenSSL-style clients a bundle of this
  host's public roots and the CA, as files under
  `.agent-harbor/remote-llm-proxy/` of the agent's home, with the agent's
  trust variables (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `CURL_CA_BUNDLE`,
  `CODEX_CA_CERTIFICATE`, `GROK_EXTRA_CA_BUNDLE`, per
  `TrustEnvFlags::for_agent`) naming them. The host cannot know the guest
  agent's home, so a value starts with `${AH_AGENT_HOME}`, which the guest's
  executor daemon replaces by the agent's home (and nothing else);
- placeholders in the agent's own formats: the remote-mode placeholder in the
  agent's credential variables, or for a login the proxy holds, its
  placeholder login file where the agent reads it by default
  (`.codex/auth.json`, `.grok/auth.json`, `.claude/.credentials.json`) and no
  credential variable, or OpenCode's `OPENCODE_AUTH_CONTENT`;
- `AH_REMOTE_LLM_PROXY_GUEST=1`, on which the guest's executor daemon starts
  no capture proxy of its own (`AH_IN_VM_MITM_ENABLE`), whose `HTTPS_PROXY`
  would take the agent around the relay.

No device token, no capture session id, no real credential and no credential
reference enters the guest. The guest's executor daemon builds the agent's
arguments itself, so a guest serves the agents whose remote-mode launch is
only variables and a login file: Claude Code, Codex, grok, OpenCode and Amp.
The others are refused in a guest with a diagnostic naming the agent (Copilot
needs `--disable-builtin-mcps`, Goose and Qwen Code their provider and
endpoint arguments, cursor-agent, Gemini CLI and agy a session-scoped
configuration directory). A login the proxy holds in another form (agy's and
Gemini CLI's Google logins, Goose's) is refused the same way.

**Teardown.** When the session ends (the launch's wait for it returns, or
fails), the relay is shut down: its listener closes and every tunnel it
carries ends. A guest that kept its proxy URL reaches nothing.

**What a compromised guest can and cannot do (Q66).** It _can_ use its own
session's scope while the session lives: send provider requests through the
relay, which the proxy serves with the account the host's capture session is
bound to, under the session's repository LLM policy and capture; and open
tunnels to non-provider hosts from this host, which its network already
allows (host network, user-mode networking). It _cannot_ obtain the device
token, a real provider credential or the CA's private key (none is in the
guest, and the relay sends the token only to the proxy, over TLS the guest
does not terminate); use the key after the session (the listener is gone) or
on another session's relay (each requires its own key); widen its scope
(the account, policy and session-scoped hosts are fixed by the capture
session the host opened, and a new capture session needs the token); or
reach the proxy's listener directly with anything it holds. A process on the
host that can read the guest agent's environment can use the session the
same way while it lives, as it could already use a host agent's relay; that
is no more than the key.

**Tests.** `crates/llm-api-proxy/tests/guest_relay.rs` (hermetic, real
`serve-remote`): a connection on guest A's relay is served under A's capture
session only with A's key, and B's key, no key, the device token or the
device credential are refused there; after A's session ends its endpoint is
gone and its open tunnel closed, while B keeps serving.
`crates/ah-cli/tests/remote_llm_proxy_e2e.rs` runs the real `ah agent start`
in remote mode with `--sandbox-type devcontainer` and with
`--sandbox-type vm --vm-orchestrator qemu` against the real server and proxy.
The guest's executor is stood in for by a test endpoint at
`AH_VM_SESSION_LAUNCH_URL` that installs the launch's payload as the guest's
executor daemon does and runs the agent in a real guest: a `--network host`
container (Docker or Podman, an image already present), and a QEMU/KVM guest
with user-mode networking booted from the host's kernel and an initramfs. In
each the guest's stand-in agent completes a request through the relay and the
proxy, and the guest's environment, files and filesystem, the container's or
VM's configuration, the guest console and the launch request hold neither the
device token, the capture session id, a real credential nor the CA's key; the
relay's port is closed once the launch returns. The same test runs the real
Claude Code (from the Nix store) in the container, whose request reaches the
provider through the relay with the guest key. A bridged devcontainer and a
Tart VM are refused before anything is opened. `AH_TEST_REQUIRE_DEVCONTAINER=1`,
`AH_TEST_REQUIRE_KVM=1` and `AH_TEST_REQUIRE_REAL_AGENTS=1` turn a missing
container runtime, KVM guest (QEMU, `/dev/kvm`, a static `busybox` on `PATH` or
in `AH_TEST_VM_BUSYBOX`, the running kernel and its e1000 module) or Claude Code
into a failure instead of a recorded skip.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q104) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Agents the proxy cannot serve.** With `[llm-proxy] url` set fleet-wide,
  every agent the proxy has no account for failed its launch, so remote mode
  could not be enabled for a fleet that also runs such agents.

  _Resolved (Q31, 2026-10-22):_ remote mode is scoped per agent by two keys
  of `[llm-proxy]` (the configuration has no per-agent section):
  `direct-agents`, agents that always launch directly, and
  `unserved-agents = "direct"`, which turns the proxy's
  `remote_proxy_no_account` answer (no `--account` named, no active account
  for the agent on the proxy host) into a direct launch. Both print a line
  on stderr naming the agent and the reason. No other refusal falls back:
  the refusals that say something is broken (token, CA, reachability,
  an account the proxy has but cannot present, a named account it lacks,
  `remote_proxy_ca_rotation_required`) still fail the launch
  ([§ Which agents remote mode applies to](#which-agents-remote-mode-applies-to-decision-q31)).
  No flag is added.

- **How a guest reaches the relay.** A devcontainer or VM guest starts its
  agent itself, away from this host's relay, so remote mode refused it.

  _Resolved (Q63, 2026-10-26):_ a guest relay on this host, one per guest
  session, run by the `ah` process that waits for the session and shut down
  (listener and tunnels) when it ends. It listens on the host's loopback and
  the guest dials it over its executor's existing channel to the host: the
  shared loopback of a host-network devcontainer, or `10.0.2.2` of a local
  QEMU guest's user-mode networking. Other channels (a bridged devcontainer,
  Tart, remote and cloud VMs) are refused before the guest boots
  ([§ Devcontainer and VM guests](#-devcontainer-and-vm-guests)). Moving the
  relay into the guest was rejected: it would put the device token there.

- **How the relay authenticates the guest.** A host-network container shares
  the loopback of every relay on the host, so a per-session listener alone
  would let one guest use another session's scope.

  _Resolved (Q64, 2026-10-26):_ a per-session guest access key (256 random
  bits) in the guest's proxy URL, sent as `Proxy-Authorization: Basic
ah-guest:<key>`, required on every request (`407`
  `remote_relay_guest_access_required` otherwise) and never forwarded. It is
  not a reusable secret: only that relay accepts it, the proxy and server
  never see it, and it dies with the listener. A Unix socket into the guest
  was rejected: neither QEMU's user-mode networking nor most agents'
  `HTTPS_PROXY` handling carries one.

- **What the guest receives.** The guest launch shipped the host's scoped
  credentials, real ones included.

  _Resolved (Q65, 2026-10-26):_ in remote mode the host's credentials are not
  read; the payload is the guest relay's: the proxy URL with the key, the
  public CA and a public-root bundle as files under the agent's home with
  trust variables naming them through `${AH_AGENT_HOME}`, which the guest's
  executor daemon expands, the agent's placeholders in its own formats, and
  `AH_REMOTE_LLM_PROXY_GUEST=1`, on which the guest starts no capture proxy of
  its own. Agents whose remote-mode launch needs adapter-built arguments or a
  session-scoped configuration directory (Copilot, Goose, Qwen Code,
  cursor-agent, Gemini CLI, agy) are refused in a guest.

- **What a compromised guest can do.** The guest is less trusted than the
  host.

  _Resolved (Q66, 2026-10-26):_ it can use its own session's scope through
  its relay while the session lives, and tunnel to non-provider hosts as its
  network already allows. It cannot obtain the device token, a real
  credential or the CA key, use its key after the session or at another
  session's relay, or widen its scope (account, policy and session-scoped
  hosts are fixed by the capture session the host opened; a new one needs
  the token) ([§ Devcontainer and VM guests](#-devcontainer-and-vm-guests)).

- **How the sandboxed relay reaches the proxy.** Under the default Linux
  namespace sandbox the relay, inside it, resolved the proxy's name itself,
  and a name this host resolves other than by DNS (a `.local` mDNS name)
  never reached the egress allowlist: every sandboxed launch on an enrolled
  device failed with `502 Bad Gateway` from the relay, and `--no-sandbox`
  worked (the FC8 report).

  _Resolved (Q93, 2026-10-26):_ `ah` resolves the proxy's host on this host
  before the sandbox starts; the relay dials that address
  (`--remote-proxy-dial`, the TLS handshake still verifying the URL's host),
  and the allowlist admits that address, with the name. A proxy on this
  host's loopback keeps the gateway route for its one port. No other
  destination, loopback port or provider host is opened, the proxy's address
  is admitted for its port only, and an unresolvable or IPv6-only name fails
  the launch
  ([§ The default Linux sandbox](#the-default-linux-sandbox-decision-q93)).
  Giving the sandbox this host's name service (its `nscd` socket, mDNS) was
  rejected: it would let every process in the sandbox resolve any name
  around the filtering resolver.

- **How the ACP client is served.** Remote mode refused `--agent acp`: the
  client bridges to another agent, and the relay could not tell whose
  provider traffic it carried, so neither the proxy host's account choice nor
  the placeholders could be the right agent's (gap G10).

  _Resolved (Q96, 2026-10-28):_ the launch is served as the agent its
  `--acp-agent-cmd` bridges to, resolved by the program's file stem, or for a
  package runner (`npx`, `bunx`, `pnpx`, `pnpm dlx`, `yarn dlx`, `npm exec`,
  `bun x`) by the command or package it runs. Claude Code, Codex, OpenCode
  and grok are served (`claude-code-acp`, `claude-agent-acp`, `codex-acp`,
  `opencode acp`, `grok agent stdio`): the capture session is the bridged
  agent's, and the relay wraps the ACP client, whose bridged agent inherits
  that agent's placeholders, trust variables and environment removals; the
  credential shim follows the bridged agent's strategy at its version, which
  is asked only of the agent's own CLI. An unknown command, a nested `ah`, the
  agents whose remote-mode launch needs their own adapter (Goose, Gemini CLI,
  Qwen Code, Copilot CLI, cursor-agent, agy) and a guest are refused, naming
  the command and the served set; `direct-agents` listing `acp` or the bridged
  agent launches the bridge directly
  ([§ The ACP client](#the-acp-client-decision-q96)). No flag is added.
  Running the bridged agent's own adapter inside the ACP client was rejected:
  it would move each agent's launch preparation into the client, for agents
  `ah <agent>` already serves.

- **How a Windows device hands the token to the relay.** Every remote-mode
  launch on a native Windows device was refused: the device token reached
  the relay only on a Unix FIFO (gap G13).

  _Resolved (Q97, 2026-10-28):_ a named pipe `ah` serves once, named
  `\\.\pipe\agent-harbor-relay-credential-<v4 UUID as 32 hex digits>`, created with
  `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS`, one
  instance, no inheritable handle and a protected DACL granting the
  launching user alone access (who also owns it). The relay gets only the
  name (`--remote-proxy-credential-fifo`), opens it read-only with
  identification-level quality of service, checks the owner and DACL, and
  reads the FIFO's payload, the shim key included, before the agent starts.
  The agents trust the CA per process as on Linux; `agy`, which trusts only
  the Windows certificate store, is refused, because nothing trusts the CA
  there yet (RLP-AREQ2 is macOS-only). A default-sandboxed launch without
  `--allow-network` is refused naming `--allow-network` and `--no-sandbox`
  (the job object's `loopback_only` policy cannot reach the proxy), and no
  credential shim runs on Windows (shim Q2), so switches are substituted
  ([§ Native Windows devices](#-native-windows-devices-decision-q97)). No
  flag is added. An inherited anonymous pipe with
  `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` was rejected: `std::process` cannot
  pass a handle list, so the handle would be inheritable by every process
  `ah` starts meanwhile, and each launch substrate (no sandbox, the job
  object) would need a handle list of its own.

- **A refused tunnel nobody could name; connector paths; a self-updating
  Claude Code.** An interactive `ai --ah-lite --no-tmux claude` on a fleet
  device never got a reply: Claude Code 2.1.312 (updated by itself from the
  pinned 2.1.300) retried `ERR_PROXY_TUNNEL` while the proxy host's log held
  only the refusals of `POST api.anthropic.com/api/artifacts/mcp` and `GET
/mcp-registry/v0/servers` and no `/v1/messages`.

  _Resolved (Q104, 2026-10-29; Q103 is taken by a change pending elsewhere):_
  1. every request the device relay answers is logged on the relay, with its
     method, target, host, route, status and, for a refusal, its code: in
     `relay-tunnels.jsonl` of the launch's directory, in its `tracing` log,
     and in one line on its stderr once the agent has exited; the remote proxy
     logs, with the target and a code, the `CONNECT` refusals it did not log
     before
     ([§ The relay's tunnel log](#the-relays-tunnel-log-decision-q104));
  2. the claude.ai connector requests Claude Code 2.1.312 makes on a
     subscription are on `api.anthropic.com`'s allowlist, each exactly:
     `GET|POST|DELETE /api/artifacts/mcp`, `GET /api/frame/contract/latest`,
     `GET /mcp-registry/v0/servers` and `GET
/api/oauth/organizations/*/referral/eligibility`
     ([LLM-Request-Capture.md § Remote proxy service](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote));
  3. a remote-mode Claude Code launch sets `DISABLE_AUTOUPDATER=1`, so the
     session keeps the version it was launched at
     ([§ Claude Code keeps the version it was launched at](#claude-code-keeps-the-version-it-was-launched-at-decision-q104)).

  Answering the connector requests locally with empty answers was rejected:
  the precedents forward a subscription's own connector traffic (`GET
/v1/mcp_servers`, ChatGPT's `POST /backend-api/ps/mcp`), and an empty
  `claude-artifacts` server would make Claude Code's artifacts fail in a way
  that names neither the proxy nor the rule. None of the four mints or
  reveals a credential or changes the account's keys, members or billing. A
  new `ah` flag was not needed. Every proxy-side refusal for that host was
  already logged and the reports have none, so what stopped Claude Code
  happened on the device; which device-side cause it was (a relay refusal,
  Claude Code's own tunnels or credentials, the session's projection) is not
  known from the reports
  ([§ The relay's tunnel log](#the-relays-tunnel-log-decision-q104), 🚧
  fleet confirmation pending).

  **The cause of the refused tunnel is not established, and this decision
  does not claim to fix it.** It was not reproduced: the same composition
  with the real Claude Code 2.1.312 completes its turn here on Linux (the
  macOS one-shot hang was not run). The allowlist
  change removes the two refusals the proxy host did log, which were not
  tunnel refusals (they are answered `403` inside an open tunnel), and the
  tunnel log exists so that the next occurrence names its hop, host and code.

  The `GET /mcp-registry/v0/servers` request carries no credential from
  Claude Code; the proxy presents the account's credential on it as on every
  allowed request (it replaces the agent's credential headers whatever they
  were). That is harmless: it goes to `api.anthropic.com`, the issuer of the
  credential, for a public read, and the answer reveals nothing of the
  account.

  🚧 Open for the operator: `POST /api/artifacts/mcp` lets a device's
  session create, update and delete claude.ai artifacts (Claude Pages and
  Docs) in the held account. That is account data, not a credential, the
  account's keys, its members or its billing, which is what Q42 keeps from a
  device, and it is what the session's own user does with the account; but
  it is a write into the held account that the allowlist did not admit
  before, and whether a device may make it is the operator's decision.

- **A server or proxy unreachable for a moment.** A one-shot launch was
  refused at once when the server or the proxy could not be reached, or the
  proxy's `.local` name did not resolve, although an immediate retry
  succeeded (3 of 35 launches in one fleet run; one resolver answered
  `EBUSY`).

  _Resolved (Q103, 2026-10-29):_ a call that fails while connecting (refused,
  reset, timed out, unreachable, or a failed name resolution) is repeated
  after 250 ms, 500 ms, 1 s and 2 s, a budget the launch's calls share
  (3.75 s in all); TLS failures, answers and failures after the request was
  sent are not. Each retry is logged; the refusal, when the budget is spent,
  says how often it retried
  ([§ Transient connection failures](#transient-connection-failures-decision-q103)).
  No flag is added. A per-call budget was rejected: a launch makes up to five
  calls, so its added latency would not be bounded by one budget.

- **A session stopped by a device's name service.** Q103 ended at the
  agent's start. The relay looked up the proxy's name and opened a new
  connection for every provider tunnel, and refused the tunnel at once when
  either step failed. Claude Code sessions on xps-nixos (2026-10-31: 94
  refusals in 14 minutes, while 3 of 40 `.local` lookups on the device
  failed) and on nixos-ci-bare-001 and xps-nixos (2026-11-02) stopped with
  `ERR_PROXY_TUNNEL` while the proxy was healthy. A long-running relay stayed
  broken for about 100 tunnels at a time while new launches worked: after one
  failed exchange with `nscd`, glibc resolves a process's next 100 lookups
  in-process, where a Nix-built relay cannot resolve a `.local` name.

  _Resolved (Q112, 2026-11-02):_ the relay remembers the address of its last
  completed handshake with the proxy and dials it when a lookup fails; the
  handshake still verifies the URL's host. A lookup that succeeds is always
  used, with the remembered address first among its addresses, and a lookup
  that takes over 5 s counts as failed. A failed lookup with no working
  remembered address (unless it timed out), and a refused,
  reset or unreachable connection, are repeated after 250 ms, 500 ms, 1 s and
  2 s, with a budget for each tunnel. TLS failures, timeouts and everything
  after the `CONNECT` is sent are not repeated. A failed lookup is refused as
  `remote_relay_proxy_lookup_failed`, and both refusals carry the error and
  the retry note
  ([§ Transient failures while the agent runs](#transient-failures-while-the-agent-runs-decision-q112)).
  No flag is added. Pinning the address for the session was rejected (it
  cannot follow a proxy that moves), and so was one budget for the whole
  relay (the first blip of a long session would spend it).

- **A relay that never tried the proxy's proven address, and refusals that
  did not say why.** A Claude Code session on a macOS device was refused
  every tunnel for three and a half hours. The proxy's `.local` name resolved
  only to addresses that could not be reached, and the address the relay had
  remembered was no longer in the answer, so the relay never dialled it. The
  agent was told only that the proxy could not be reached. The
  end-of-session line named a single lookup failure before 254 unreachable
  dials, which read as the cause of all of them.

  _Resolved (Q115, 2026-11-05):_ when every address of a successful lookup
  fails and the remembered address is not among them, the attempt dials the
  remembered address too. `EHOSTDOWN`, `ENFILE` and `EMFILE` are transient.
  Each refusal carries a cause (the step and the OS error class, no address),
  which is in the agent's `502` message, in the tunnel log's `cause` field
  and in the end-of-session line. That line counts refusals by host, code and
  cause, most frequent first. The relay raises its own soft descriptor limit
  to at most 10240, and the agent keeps the limit it would have had. The
  capture directories from `request-capture/` down are `0700`
  ([§ Q115](#refusals-that-say-why-and-the-address-a-lookup-leaves-out-decision-q115)).
  No flag is added. Treating a successful lookup as the only route (Q112)
  was kept as the first choice. It is no longer the only one, because a
  lookup can answer without the address that works.
