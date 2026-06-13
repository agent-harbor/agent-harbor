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
- **A built project image.** Run `ah vm build .ah/vm-recipe.toml` from a
  repo checkout. See
  [how-to-build-the-agent-harbor-vm-image.md](how-to-build-the-agent-harbor-vm-image.md)
  for the full procedure. Confirm with `tart list | grep
ah-macos-tahoe-agent-harbor`.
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

  The `vm-recipe.toml`'s `[[stage.host_file]] source = "${CODEX_HOST_PATH}"`
  entry scp's this blob into the VM at build time. After a successful
  build the image carries `/usr/local/bin/codex`. The build silently
  skips the copy when `CODEX_HOST_PATH` is unset (`optional = true`).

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
AH_INSECURE_TLS=1 \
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
AH_INSECURE_TLS=1 \
AH_VM_SESSION_LAUNCH_URL=http://192.168.64.1:4111 \
AH_FLEET_URL=https://192.168.64.1:4433 \
AH_VM_SESSION_TENANT_ID=00000000-0000-0000-0000-000000000000 \
ah codex \
  --sandbox-type vm \
  --vm-orchestrator tart \
  --vm-name ah-macos-tahoe-agent-harbor \
  --cwd /Users/admin/agent-harbor \
  --no-record --non-interactive \
  "List the top-level directories"
```

### Why the env overrides

| Var                          | Why                                                                                                                                                                                                                                                                                   |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH_VM_SESSION_LAUNCH_URL`   | Forces the CLI to POST `/vm-sessions/launch` at the Tart bridge IP instead of `127.0.0.1`. The same URL is stamped into the bootstrap.json as `enrollment.server_url`, so the in-VM daemon can dial back via the bridge. The default loopback URL is unreachable from inside the VM.  |
| `AH_FLEET_URL`               | Sets `enrollment.fleet_url` so the in-VM daemon dials UDP/4433 for QUIC instead of the REST TCP port. The consolidated `ah server start` runs REST and fleet QUIC on separate ports; the legacy fallback assumes they are co-located.                                                 |
| `AH_VM_SESSION_TENANT_ID`    | Forces the bootstrap JWT's `tenant_id` claim to match the fleet QUIC server's `expected_tenant_id`. In dev-identity mode the inventory's default tenant is the all-zero UUID. The launch handler stamps `ah-local` by default and the access-point rejects that as a tenant mismatch. |
| `AH_FLEET_SERVER_EXTRA_SANS` | Adds the bridge IP to the fleet QUIC server cert's SAN list so the in-VM TLS verifier accepts the cert when dialing by IP.                                                                                                                                                            |
| `AH_INSECURE_TLS=1`          | Dev-mode escape hatch on both sides — the dev-identity SVIDs aren't anchored at a system trust store.                                                                                                                                                                                 |

## Expected output

On a clean run you should see the CLI return successfully (no error,
exit 0). The host's `~/Library/Logs/agent-harbor.log` will contain:

```text
LR3: launching VM session via daemon REST endpoint daemon=http://192.168.64.1:4111
LR3: VM enrolled and session ready vm_id=ah-macos-tahoe-agent-harbor session_id=vm-session-ah-macos-tahoe-agent-harbor
```

And `~/Library/Logs/acp-access-point.log`:

```text
issued SVID for cloud-VM enrollment vm_id=ah-macos-tahoe-agent-harbor tenant_id=00000000-0000-0000-0000-000000000000
Executor enrolled successfully executor_id=ah-macos-tahoe-agent-harbor tenant_id=00000000-0000-0000-0000-000000000000
vm-sessions/launch outcome vm_id=ah-macos-tahoe-agent-harbor status=ready
```

## Known limitation — `ExecuteAgent` is not yet wired

The `vm-sessions/launch` handler returns `status="ready"` once the in-VM
daemon's Hello is acked, but the launcher (`run_vm_task`) currently
returns `Ok(())` immediately at that point. The host-side
`QuicExecuteAgentDispatcher` is defined in
`crates/ah-cli/src/agent/vm_provisioning.rs` but never instantiated:

- `executor_presence::ExecutorPresenceRegistry` records the row but
  does not retain the `quinn::Connection` handle the access-point
  established;
- the in-VM `enrollment_pool::drive_connection` loop has a
  `TODO(M15)` for the pull-RPC accept side, so even if the host had the
  connection there would be no `serve_connection` listening;
- `LocalServices::execute_agent` is the default `not_implemented`.

What works end-to-end today: VM clone + boot + JWT redemption + mTLS
QUIC handshake + Hello/HelloAck + session-ready response. What does NOT
work today: actually invoking codex inside the VM and streaming its
stdout back over QUIC.

Until those three gaps land you can still manually verify the codex
binary inside the running session VM:

```sh
SESS=$(tart list 2>&1 | awk '/ah-macos-tahoe-agent-harbor-s-/{print $2; exit}')
IP=$(tart ip "$SESS")
sshpass -p admin ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
  admin@"$IP" '/usr/local/bin/codex --version'
# expected: codex-cli 0.139.0
```

## Troubleshooting

| Symptom                                                                           | Likely cause                                                                                                           | Fix                                                                                                                                                                                 |
| --------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `did not enroll within timeout`                                                   | The in-VM daemon couldn't reach the host                                                                               | Check `bridge101` exists (`ifconfig bridge101`). Boot any Tart VM once to create the bridge. Confirm `AH_VM_SESSION_LAUNCH_URL` and `AH_FLEET_URL` use the bridge IP, not loopback. |
| `tenant validation failed`                                                        | `AH_VM_SESSION_TENANT_ID` not set                                                                                      | Pass the all-zero UUID until the dev-identity flow learns to honor the launch-handler-stamped tenant.                                                                               |
| `QUIC handshake` warning in `/var/lib/ah/enrollment-daemon-internal.log` in VM    | The fleet server cert's SAN list does not include the bridge IP                                                        | Set `AH_FLEET_SERVER_EXTRA_SANS=192.168.64.1` (or the bridge IP your host uses) before `ah server start`.                                                                           |
| `codex --version` is silent or exits 255 inside the VM                            | The image was built with the Nix-wrapper `codex`, whose `.codex-wrapped` references nix-store paths absent from the VM | Re-point `CODEX_HOST_PATH` at the upstream release asset and rebuild the image with `ah vm rebuild`.                                                                                |
| `no bootstrap carrier found in canonical §4 paths` in `/var/log/ah-bootstrap.log` | The session VM booted before the `[[stage.share]] tag = "ah-bootstrap"` share mounted                                  | Benign during the first few seconds — the LaunchDaemon retries.                                                                                                                     |

## References

- [`specs/Public/Dev-VM-Sessions.smoke-procedure.md`](../../specs/Public/Dev-VM-Sessions.smoke-procedure.md)
  — the broader LR3/SC3 smoke procedure this guide overlays.
- [`specs/Public/Project-VM-Recipes.md`](../../specs/Public/Project-VM-Recipes.md)
  — recipe-driven Layer-3 build pipeline.
- [`specs/Public/AH-Server-Consolidation.plan.org`](../../specs/Public/AH-Server-Consolidation.plan.org)
  §SC6 — the milestone this guide closes the manual half of.
