<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# How to run `codex` inside the agent-harbor Tart VM

This is the SC6 operator-facing recipe for running the `ah codex --sandbox vm`
flow against the project-image Tart VM. It assumes the SC5 deliverable —
the `ah-macos-tahoe-agent-harbor` Layer-3 image — has already been built on
your host and that you are on macOS with Tart installed.

## Prerequisites

- **macOS host with Tart installed.** `brew install cirruslabs/cli/tart` (or
  the equivalent in your package manager).
- **A self-contained codex binary on the host.** The Nix-packaged `codex`
  uses a wrapper that references additional nix-store paths and does NOT
  work standalone inside a fresh Tart VM. Download the upstream release
  asset instead and stage it somewhere persistent:

  ```sh
  mkdir -p ~/.cache/ah-vm-deps
  curl -sL \
    "https://github.com/openai/codex/releases/latest/download/codex-aarch64-apple-darwin.tar.gz" \
    | tar xz -C ~/.cache/ah-vm-deps --strip-components=0
  mv ~/.cache/ah-vm-deps/codex-aarch64-apple-darwin ~/.cache/ah-vm-deps/codex
  chmod +x ~/.cache/ah-vm-deps/codex
  export CODEX_HOST_PATH=~/.cache/ah-vm-deps/codex
  ```

  Stage it before building the image: the `vm-recipe.toml`'s `[[stage.host_file]] source = "${CODEX_HOST_PATH}"`
  entry scp's this blob into the VM at build time. After a successful
  build the image carries `/usr/local/bin/codex`. The build silently
  skips the copy when `CODEX_HOST_PATH` is unset (`optional = true`).

- **A project image built with `CODEX_HOST_PATH` set.** Run `ah vm build .ah/vm-recipe.toml` from a
  repo checkout. See
  [how-to-build-the-agent-harbor-vm-image.md](how-to-build-the-agent-harbor-vm-image.md)
  for the full procedure. Confirm with `tart list | grep
ah-macos-tahoe-agent-harbor`.

## Single-command invocation

```sh
# Boot the project image once so the Tart bridge appears at 192.168.64.1.
# (Subsequent session clones reuse the same bridge.)
tart run --no-graphics ah-macos-tahoe-agent-harbor &
sleep 15  # wait for the bridge to come up
tart stop ah-macos-tahoe-agent-harbor  # we only needed the bridge

# Start the consolidated server bound to all interfaces with the
# bridge IP added to the fleet-cert SAN list (so the in-VM client
# trusts the cert when it dials by literal IP).
mkdir -p /tmp/sc6
AH_FLEET_SERVER_EXTRA_SANS="192.168.64.1" \
AH_STATE_DIR=/tmp/sc6/state \
AH_DATA_DIR=/tmp/sc6/data \
nohup ah server start \
  --rest-host 0.0.0.0 --rest-port 4111 \
  --fleet-listen 0.0.0.0:4433 \
  --server-identity dev \
  --acp-standard-agents=false --acp-agent-cmd /bin/echo \
  --acp-uds /tmp/sc6/acp.sock \
  > /tmp/sc6/server.log 2>&1 &

# Confirm the server is up.
sleep 6 && curl -fsS http://127.0.0.1:4111/api/v1/healthz

# Run codex against the in-VM checkout.
AH_VM_SESSION_LAUNCH_URL=http://192.168.64.1:4111 \
AH_FLEET_URL=https://192.168.64.1:4433 \
AH_VM_SESSION_TENANT_ID=00000000-0000-0000-0000-000000000000 \
ah codex \
  --sandbox-type vm \
  --vm-orchestrator tart \
  --vm-name ah-macos-tahoe-agent-harbor \
  --cwd /var/lib/ah/agent-harbor \
  --no-record --non-interactive \
  "List the top-level directories"
```

The REST listener in this recipe is plain HTTP on every interface, with no API key: anyone who can
reach port 4111 on this host can launch sessions, upload recordings and read sessions. The fleet
certificate covers only the QUIC listener. Run the recipe only on a host whose other interfaces no
untrusted peer can reach, or block port 4111 on every interface except the Tart bridge. Every Tart
guest on the bridge still reaches it, so run no untrusted guest beside this one.

As written, the recipe does not run today: `ah server start` refuses a non-loopback `--rest-host` at
start when no REST authentication (`AH_API_KEY`, `AH_API_KEY_FILE`, `AH_API_KEYS_DIR` or
`AH_JWT_SECRET`) is configured, and the launch request `ah codex` sends carries no API key. An API key
and a bridge-only bind are the target; they need the client to send the key (SEC-856).

### Why the env overrides

| Var                          | Why                                                                                                                                                                                                                                                                                                                                                                         |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH_VM_SESSION_LAUNCH_URL`   | Forces the CLI to POST `/vm-sessions/launch` at the Tart bridge IP instead of `127.0.0.1`. The same URL is stamped into the bootstrap.json as `enrollment.server_url`, so the in-VM daemon can dial back via the bridge. The default loopback URL is unreachable from inside the VM.                                                                                        |
| `AH_FLEET_URL`               | Sets `enrollment.fleet_url` so the in-VM daemon dials UDP/4433 for QUIC instead of the REST TCP port. The consolidated `ah server start` runs REST and fleet QUIC on separate ports; the legacy fallback assumes they are co-located.                                                                                                                                       |
| `AH_VM_SESSION_TENANT_ID`    | Names the tenant stamped into the bootstrap JWT's `tenant_id` claim, which must match the fleet QUIC server's `expected_tenant_id`. The value shown is the handler's default, the dev-identity inventory's all-zero tenant ([`specs/CLI/server.md`](../../specs/CLI/server.md), VM / devcontainer launch variables); set it only when the inventory expects another tenant. |
| `AH_FLEET_SERVER_EXTRA_SANS` | Adds the bridge IP to the fleet QUIC server cert's SAN list so the in-VM TLS verifier accepts the cert when dialing by IP.                                                                                                                                                                                                                                                  |

## Expected output

The CLI prints codex's output and exits with codex's own status. Without an
`OPENAI_API_KEY` inside the VM codex exits 1 after printing its error, which
still shows that the dispatch worked. The `--cwd` is the in-VM checkout the
`ah-enroll` user can enter (see SC7). The host's `~/Library/Logs/agent-harbor.log` will contain:

```text
LR3: launching VM session via daemon REST endpoint daemon=http://192.168.64.1:4111
LR3: VM enrolled and session ready vm_id=ah-macos-tahoe-agent-harbor session_id=vm-session-ah-macos-tahoe-agent-harbor-<jti>
```

And `~/Library/Logs/acp-access-point.log`:

```text
issued SVID for cloud-VM enrollment vm_id=ah-macos-tahoe-agent-harbor tenant_id=00000000-0000-0000-0000-000000000000
Executor enrolled successfully executor_id=ah-macos-tahoe-agent-harbor tenant_id=00000000-0000-0000-0000-000000000000
vm-sessions/launch outcome vm_id=ah-macos-tahoe-agent-harbor status=ready
```

## SC7 — `ExecuteAgent` end-to-end dispatch

As of SC7 the `vm-sessions/launch` handler does NOT stop at
`status="ready"`. Once the in-VM daemon enrolls, the host immediately
dispatches an `ExecuteAgent` pull-RPC over the same QUIC connection
into the in-VM `LocalServices::execute_agent`, which spawns the agent
CLI (`/usr/local/bin/codex`), captures stdout/stderr, and ships the
captured payload back. The CLI relays both streams to the user
terminal and exits with the agent's exit code.

On success you'll see the agent's reply land on the host's terminal
and the launch handler emit a final `status="agent_exited"` in the
JSON envelope. On a non-zero agent exit, the host CLI exits with the
same code so shell-pipelines see the agent's verdict verbatim.

### Verified end-to-end log markers

In the in-VM enrollment-daemon log
(`/var/lib/ah/enrollment-daemon-internal.log`):

```text
pull-rpc-dispatcher: dispatching pull-RPC method=execute_agent
in-vm-local-services: execute_agent: spawning agent agent=/usr/local/bin/codex …
in-vm-local-services: agent process exited exit_code=… stdout_bytes=… stderr_bytes=…
```

In the host server log:

```text
vm-sessions/launch: dispatching ExecuteAgent over QUIC vm_id=ah-macos-tahoe-agent-harbor
vm-sessions/launch outcome vm_id=ah-macos-tahoe-agent-harbor status=agent_exited
```

### `OPENAI_API_KEY` forwarding

The host-side env is NOT auto-forwarded into the VM — the in-VM
LaunchDaemon environment is fixed by the LR3 enrollment bootstrap.
For a smoke test that actually calls the OpenAI API, set the key on
the running session VM directly (or bake it into the image at build
time, but that's a security anti-pattern). Without a key, codex
exits with its own "no API key" stderr and the host CLI exits with
the same non-zero code; this is still a successful demo of the
dispatch wiring (the agent process was spawned inside the VM and its
stderr came back to the host).

### `--cwd` and the `ah-enroll` user

The in-VM `enrollment-daemon` LaunchDaemon runs as the dedicated
`ah-enroll` system user (not as `admin`), so the agent process inherits
that uid when spawned. `/Users/admin/agent-harbor` is owned by
`admin:staff` with mode `0750` plus an ACL that excludes other users
— `ah-enroll` cannot enter it.
Pass `--cwd` only when the target directory is world-readable, or omit
the flag entirely (the agent then inherits the daemon's CWD).
Granting `ah-enroll` ACL access to `/Users/admin/agent-harbor` is the
follow-up image change that lets the agent run inside the project
checkout.

The `ah-enroll` user has `$HOME=/var/empty` (the standard macOS
system-account home). Agent CLIs that try to create state under
`$HOME/.codex/`, `$HOME/.claude/` etc. fail with `Permission denied`
until either (a) the image grows a dedicated home directory for
`ah-enroll`, or (b) the dispatcher forwards `HOME` from the
ExecuteAgent request. Either way the dispatch itself succeeds — the
agent's stderr lands on the host terminal exactly as a real run would.

### Verified end-to-end (June 2026)

After the SC7 work landed, a smoke run with `--non-interactive` and
no `--cwd` reached codex inside the VM and shipped its stderr back to
the host:

```
$ ah codex --sandbox-type vm --vm-orchestrator tart \
    --vm-name ah-macos-tahoe-agent-harbor \
    --non-interactive --no-record "say hello"
WARNING: proceeding, even though we could not create PATH aliases: Permission denied (os error 13)
Codex couldn't start because its local database appears to be damaged.
…
Technical details:
  Location: /var/empty/.codex/state_5.sqlite
  Cause: failed to initialize state runtime at /var/empty/.codex: Permission denied (os error 13)
$ echo $?
1
```

The in-VM `/var/lib/ah/enrollment-daemon-internal.log` shows the
matching dispatcher trace:

```
pull-rpc-dispatcher: dispatching pull-RPC method=execute_agent
in-vm-local-services: execute_agent: spawning agent agent=/usr/local/bin/codex …
in-vm-local-services: agent process exited exit_code=1 stdout_bytes=0 stderr_bytes=995
```

The host CLI prints the captured 995 bytes verbatim and exits 1.

## SC8 — full recording stack inside the VM (June 2026)

SC8 replaces the SC7 raw `tokio::process::Command::new(<agent>)` spawn
inside the in-VM daemon with the same `PassthroughRecorder` pipeline
`ah agent start` uses on the host. The recorder writes a local AHR file
under `/var/lib/ah/recordings/<session_id>/events.ahr` (with a `$TMPDIR`
fallback when the canonical path isn't writable) and streams every
captured record to the host's
`POST /api/v1/sessions/{session_id}/recording/append` endpoint via the
same `ah_daemon::uploader::AhrUploader` machinery the host's daemon uses
for upstream AHR replication.

### What changed at the wire level

- The host's `vm-sessions/launch` handler now pre-registers a session
  row in its local DB (id = `vm-session-<vm_id>-<jti>`, where `<jti>` is the id of the launch's bootstrap token, so two launches of one VM name never share a session id) immediately before
  dispatching `ExecuteAgent`, so the in-VM uploader's first
  `recording/append` POST finds an existing session row instead of
  bouncing with `404`.
- The in-VM daemon's `InVmLocalServices` carries the host REST URL
  (`enrollment.server_url` from `bootstrap.json`) and the VM id; on
  every `ExecuteAgent` it builds an `AhrUploader` pointed at the host
  and replays the just-written AHR records up.
- After the agent process exits, `InVmLocalServices` returns a short
  summary line in the `stdout` field pointing at the host session id
  instead of the full captured output — the canonical record now
  lives on the host as `events.ahr`.
- `ah codex --sandbox-type vm` subscribes to the host's existing
  `GET /api/v1/sessions/{id}/events` SSE endpoint after the launch
  returns `agent_exited` so any `SessionEvent` payloads land in the
  user's terminal exactly like a local recording.

### Direct in-process verification

The full SC8 demo wants a real VM enrollment chain (SC3 enrollment +
QUIC + ExecuteAgent dispatch). When that path is unavailable (CI / fresh
dev hosts), the SC8 recorder + upload contract can be verified directly
via the in-process integration test:

```sh
AH_TEST_RESOURCE_GUARD=1 \
  cargo test -p ah-cli --test sc8_in_vm_recording -- --nocapture
```

The test brings up an in-process REST server with the recording-append
endpoint enabled, pre-registers a session id (the same step the
`vm-sessions/launch` handler now performs in production), calls
`InVmLocalServices::execute_agent` against the in-process URL with
`agent = "echo"`, and asserts the host's `recordings_dir/<session>/events.ahr`
file appears with the recorded bytes.

Expected output:

```text
test sc8_in_vm_local_services_uploads_recording_to_host ... [ah-rest-server] Server listening on port <port>
ok

test result: ok. 1 passed; 0 failed; ...
```

### Live VM demo — VERIFIED (SC19, June 2026)

The full live demo against the project image is now verified end to end
once the cached `ah-macos-tahoe-agent-harbor` image is rebuilt so its
baked `/usr/local/bin/ah` matches the host build:

```sh
CODEX_HOST_PATH=$HOME/.cache/ah-vm-deps/codex \
  direnv exec . "${CARGO_TARGET_DIR:-target}"/debug/ah vm rebuild --orchestrator tart .ah/vm-recipe.toml
```

The SC5 bootstrap script (`scripts/dev-vm/stages/agent-harbor-bootstrap.sh`)
now refreshes the in-VM `ah` binary from the host's `target/debug/ah`
(or `$CARGO_TARGET_DIR` if set) via the `host-ah` share on every rebuild,
so a `cargo build -p ah-cli`

- `ah vm rebuild` cycle reliably rolls the in-VM daemon forward. The
  script also rewrites the binary's libiconv `install_name` to
  `/usr/lib/libiconv.2.dylib` (the dyld-shared-cache stub) so the
  Nix-linked debug build runs without the host's nix store, and
  re-`codesign`s with the ad-hoc identity so SIP accepts the rewritten
  binary.

It also stages a world-readable mirror of the repo at
`/var/lib/ah/agent-harbor` so the `ah-enroll`-uid in-VM agent (which
cannot enter the admin-owned `/Users/admin/agent-harbor`) has a real
git working copy to `cd` into for both `ExecuteAgent` and SC9's
`git diff HEAD`.

After the rebuild, launching a session reaches `status="agent_exited"`
and the host's recordings directory carries the in-VM AHR file:

```text
$ curl -fsS http://127.0.0.1:4111/api/v1/vm-sessions/launch -d '{...,"cwd":"/var/lib/ah/agent-harbor",...}'
{"session_id":"vm-session-ah-macos-tahoe-agent-harbor-<jti>","status":"agent_exited","exit_code":1,
 "stdout":"[SC8 in-VM recording] uploaded 4 AHR records to http://192.168.64.1:4111 …"}

$ ls "/Users/zahary/Library/Application Support/agent-harbor/recordings/vm-session-ah-macos-tahoe-agent-harbor-<jti>/"
events.ahr   # AHRC magic + 4 length-prefixed records (637 bytes)
```

The in-VM `LocalServices::execute_agent` emits these markers in
`/var/lib/ah/enrollment-daemon-internal.log` during the run:

```text
in-vm-local-services: SC8: execute_agent — spawning agent under PassthroughRecorder
in-vm-local-services: SC8: PassthroughRecorder started on dedicated thread
in-vm-local-services: SC8: recorder finished; agent process exited
in-vm-local-services: SC8: uploading recorded AHR records to host
```

The host's `~/Library/Logs/agent-harbor.log` shows:

```text
recording append: persisted batch session_id=vm-session-... acknowledged_seq=N
```

The `exit_code=1` is expected when no `OPENAI_API_KEY` is set — codex
exits with its own "missing key" stderr inside the VM. The dispatch
itself succeeded; the agent process was spawned inside the VM under
the `PassthroughRecorder` and its captured AHR landed on the host.

## SC9 — session diff forwarded over the enrollment channel (June 2026)

`GET /api/v1/sessions/{id}/diff` is now wired all the way through for
VM-resident sessions. The host's REST handler routes the request as a
pull-RPC over the in-VM daemon's enrollment QUIC channel, which serves
the response from `git diff` against the session's working directory.

The three SC9 wiring gaps that landed in this change:

- The launch handler registers the new session id in
  `state.executor_session_router` (a `StaticExecutorRouter` installed
  at daemon-boot time) when it dispatches `ExecuteAgent`. Subsequent
  `/sessions/{id}/diff` reads find the route and dispatch the
  pull-RPC over the same QUIC connection.
- `InVmLocalServices::get_session_diff` was a stub that returned
  `not_implemented`; it now shells out to `git -C <cwd> diff HEAD`
  against the working directory `execute_agent` recorded for the
  session, through a temporary intent-to-add index so that untracked
  files (not ignored ones) are included. It is the live worktree against
  `HEAD` at the time of the request, not a snapshot taken when the agent
  exited. It summarizes the unified diff into `files_changed`,
  `lines_added`, `lines_removed`, and returns the full diff text in
  the `SessionDiffPayload`.
- The REST handler already had the executor-routing path in place; it
  no longer falls through to `local_session_diff` when the router
  resolves the session to an executor.

### Direct in-process verification

The full live demo against the project image is still gated by the
same SC3 enrollment timeout the SC8 section documents. The canonical
SC9 verification is the in-process integration test
`crates/ah-cli/tests/sc9_session_diff_forwarding.rs`, which:

1. Stands up a real `ah_rest_server::Server`.
2. Installs an `InProcessPullClient` that hands `PullRpcRequest`s
   directly to a production `InVmLocalServices` (bypassing only the
   QUIC bytes — the dispatcher's encode/route/respond logic still
   runs).
3. Pre-seeds a git repo in a tempdir, registers it under a fake
   session id, and HTTP-GETs `/api/v1/sessions/{id}/diff`.
4. Asserts the response carries the unified diff (proving the REST
   handler routed through the pull-RPC path and **did not** fall back
   to the host's local AgentHarborFS state).

Run it standalone:

```sh
direnv exec . scripts/run-test-suite.sh cargo nextest run \
  -p ah-cli --test sc9_session_diff_forwarding
```

### Live VM demo — VERIFIED (SC19, June 2026)

With the rebuilt project image from the SC8 section above, the SC9
diff endpoint is verified live against `ah-macos-tahoe-agent-harbor`:

```jsonc
// POST /api/v1/vm-sessions/launch (...,"cwd":"/var/lib/ah/agent-harbor",...)
{
  "session_id": "vm-session-ah-macos-tahoe-agent-harbor-<jti>",
  "executor_id": "ah-macos-tahoe-agent-harbor",
  "status": "agent_exited",
  "exit_code": 1,
  "stdout": "[SC8 in-VM recording] uploaded 4 AHR records to ..."
}

// After modifying a tracked file inside the in-VM repo:
//   ssh admin@<vm-ip> 'cd /var/lib/ah/agent-harbor && \
//     sudo -u ah-enroll bash -c "echo \"sc19 marker line\" >> README.md"'
// GET /api/v1/sessions/vm-session-ah-macos-tahoe-agent-harbor-<jti>/diff
{
  "subject": { "kind": "session", "id": "vm-session-ah-macos-tahoe-agent-harbor-<jti>" },
  "from":    { "kind": "snapshot", "id": "git-head",      "contentId": "git-head" },
  "to":      { "kind": "snapshot", "id": "git-worktree",  "contentId": "git-worktree" },
  "diff":    "diff --git a/README.md b/README.md\nindex 5847ad306..5f820768f 100644\n--- a/README.md\n+++ b/README.md\n@@ -313,3 +313,4 @@ ...\n+sc19 marker line\n",
  "stat":    " README.md | 1 +\n 1 file changed, 1 insertion(+)\n",
  "filesChanged": 1,
  "linesAdded": 1,
  "linesRemoved": 0,
  "files": []
}
```

The host's REST handler routed `/sessions/{id}/diff` over the
in-VM enrollment QUIC channel as a pull-RPC and the in-VM
`InVmLocalServices::get_session_diff` returned a real `git diff HEAD`
against the working directory `execute_agent` recorded for the session.
No fallback to local AgentHarborFS state.

Note that codex without an `OPENAI_API_KEY` will exit before writing
any files, so to populate a diff for the smoke-test, modify a tracked
file by hand (as above) or run a session with a valid key.

## SC17 — MITM CA + command-trace shim inside the VM (June 2026)

The SC5 bootstrap script bakes the SC17 assets into the project image
on every `ah vm rebuild`:

- **MITM dev CA placeholder.** `openssl req -x509` mints a fresh CA
  cert (private key immediately discarded), drops it at
  `/usr/local/share/ah-mitm/ca.pem` + `.fingerprint`, and adds it to
  `/Library/Keychains/System.keychain` as a trusted root. The running
  in-VM recorder mints its own per-session key — the baked cert
  serves only as the marker `probe_mitm_ca()` requires before the
  recorder lights up the MITM env-var injection path.
- **Command-trace shim.** The host's
  `target/release/libah_command_trace_shim.dylib` (or `$CARGO_TARGET_DIR` if
  set; built by
  `cargo build -p ah-command-trace-shim --release`) ships into
  `/usr/local/lib/ah-trace-shim.dylib`. The libiconv `install_name`
  gets rewritten to the dyld-shared-cache path and the dylib is
  re-`codesign`-ed with the ad-hoc identity so SIP accepts it under
  `DYLD_INSERT_LIBRARIES`.

### Live VM demo — VERIFIED (SC19, June 2026)

After the project image rebuild lands the two assets above, an
`agent_exited`-bound session run on the project image emits exactly
the structured log markers the SC17 spec calls for:

```text
# /var/lib/ah/enrollment-daemon-internal.log inside the session VM
in-vm-local-services: SC8: execute_agent — spawning agent under PassthroughRecorder
in-vm-local-services: SC8: PassthroughRecorder started on dedicated thread
in-vm-local-services: SC8: recorder finished; agent process exited
in-vm-local-services: SC8: uploading recorded AHR records to host
in-vm-local-services: SC17: MITM proxy probe succeeded but
                       AH_IN_VM_MITM_ENABLE!=1; leaving env-var
                       injection inert until the proxy body lands.
```

The host's AHR file carries codex's own stderr **plus** the
trace shim's `INFO ah_command_trace_shim::core` init line —
proof that `DYLD_INSERT_LIBRARIES=/usr/local/lib/ah-trace-shim.dylib`
was injected into codex's spawn env and the shim's `ctor` actually
ran inside codex's address space:

```sh
ah agent replay --fast --no-colors \
  ~/Library/Application\ Support/agent-harbor/recordings/vm-session-ah-macos-tahoe-agent-harbor-<jti>/events.ahr \
  | grep ah_command_trace_shim
#  INFO ah_command_trace_shim::core: Socket path not set or empty -
#       disabling shim (safe default)
```

### Remaining SC17 gaps (follow-up milestones)

- **MITM proxy body.** The env-var injection skeleton is gated behind
  `AH_IN_VM_MITM_ENABLE=1`. Setting it without the proxy body would
  break the agent's TLS handshakes — the actual `TlsMitmProxy` startup
  inside `InVmLocalServices` is the next milestone's work (the
  `llm-api-proxy` crate already ships the proxy; the in-VM wiring is
  the gap).
- **CommandExecuted AHR events.** The shim loads in propagation-only
  mode because no command-trace listener socket is plumbed into the
  in-VM recorder. The shim is correctly injected and signals "ready" —
  it just has nowhere to send the captured exec data. Plumbing the
  socket through `PassthroughRecorderConfig` is the matching
  follow-up.

## Troubleshooting

| Symptom                                                                           | Likely cause                                                                                                           | Fix                                                                                                                                                                                 |
| --------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `did not enroll within timeout`                                                   | The in-VM daemon couldn't reach the host                                                                               | Check `bridge101` exists (`ifconfig bridge101`). Boot any Tart VM once to create the bridge. Confirm `AH_VM_SESSION_LAUNCH_URL` and `AH_FLEET_URL` use the bridge IP, not loopback. |
| `tenant validation failed`                                                        | `AH_VM_SESSION_TENANT_ID` not set                                                                                      | Pass the all-zero UUID until the dev-identity flow learns to honor the launch-handler-stamped tenant.                                                                               |
| `QUIC handshake` warning in `/var/lib/ah/enrollment-daemon-internal.log` in VM    | The fleet server cert's SAN list does not include the bridge IP                                                        | Set `AH_FLEET_SERVER_EXTRA_SANS=192.168.64.1` (or the bridge IP your host uses) before `ah server start`.                                                                           |
| `codex --version` is silent or exits 255 inside the VM                            | The image was built with the Nix-wrapper `codex`, whose `.codex-wrapped` references nix-store paths absent from the VM | Re-point `CODEX_HOST_PATH` at the upstream release asset and rebuild the image with `ah vm rebuild`.                                                                                |
| `no bootstrap carrier found in canonical §4 paths` in `/var/log/ah-bootstrap.log` | The session VM booted before the `[[stage.share]] tag = "ah-bootstrap"` share mounted                                  | Benign during the first few seconds — the LaunchDaemon retries.                                                                                                                     |

## References

- [`specs/Dev-VM-Sessions.smoke-procedure.md`](../../specs/Dev-VM-Sessions.smoke-procedure.md)
  — the broader LR3/SC3 smoke procedure this guide overlays.
- [`specs/Project-VM-Recipes.md`](../../specs/Project-VM-Recipes.md)
  — recipe-driven Layer-3 build pipeline.
- [`milestones/AH-Server-Consolidation.plan.org`](../../milestones/AH-Server-Consolidation.plan.org)
  §SC6 — the milestone this guide closes the manual half of.
