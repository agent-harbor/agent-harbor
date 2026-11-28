#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Does the hub's REST/WebSocket listener delay the second of two small writes
# when the client is a network round trip away (Nagle's algorithm)? R26,
# issues/2026-11-06-hub-listener-does-not-set-tcp-nodelay.org.
#
# The firewalls of the fleet hosts reject a second machine's connection to an
# ephemeral port, and a real LAN or NetBird path cannot be given a chosen delay,
# so this builds the network: a user+network namespace holds the isolated hub,
# a second network namespace holds the client, and a veth pair with `tc netem`
# delay joins them. Nothing needs root. The hub, executor and stand-in echo
# agent are the real ones of `bench_webui_terminal_latency.spec.ts -g hub` in
# its TERMINAL_LATENCY_REMOTE_HOLD mode; `remote_echo_probe.mjs` is the client.
#
# The agent writes `k<n>`, then 1 ms later `m<n>`. RAWB is the gap the client
# sees between the two frames: about 1 ms unless the hub's socket holds the
# second write until the client's ACK of the first, which costs a round trip.
# Fails (exit 1) when RAWB p95 exceeds BUDGET_MS (default 2.5) at ONE_WAY_MS
# (default 2, a 4 ms round trip like a Wi-Fi LAN) of delay each way.
#
# Needs: unshare, ip, tc, node 22, python3, chromium (the Playwright fixture
# launches one), AH_BIN, and run from this folder with the repo's node_modules.
set -euo pipefail
ONE_WAY_MS=${ONE_WAY_MS:-2}
BUDGET_MS=${BUDGET_MS:-2.5}
HERE=$(cd "$(dirname "$0")" && pwd)
if [ -z "${NAGLE_INNER:-}" ]; then
  exec env NAGLE_INNER=1 unshare -U --map-user="$(id -u)" --map-group="$(id -g)" --keep-caps -n bash "$0"
fi
WORK=$(mktemp -d)
ip link set lo up
unshare -n sh -c 'ip link set lo up; exec sleep 3000' &
CLIENT=$!
trap 'touch "$WORK/hold.json.stop"; sleep 5; kill "$CLIENT" 2>/dev/null || true; rm -rf "$WORK"' EXIT
sleep 1
ip link add vA type veth peer name vB netns "$CLIENT"
ip addr add 10.9.0.1/24 dev vA
ip link set vA up
nsenter -t "$CLIENT" -n sh -c 'ip addr add 10.9.0.2/24 dev vB; ip link set vB up'
tc qdisc replace dev vA root netem delay "${ONE_WAY_MS}ms"
nsenter -t "$CLIENT" -n tc qdisc replace dev vB root netem delay "${ONE_WAY_MS}ms"
# Autocorking holds small writes while an earlier segment still sits in a qdisc,
# which netem makes last the whole delay; a real NIC frees it in microseconds.
echo 0 >/proc/sys/net/ipv4/tcp_autocorking
(cd "$HERE" && AH_BENCH_REST_HOST=0.0.0.0 TERMINAL_LATENCY_REMOTE_HOLD="$WORK/hold.json" \
  PLAYWRIGHT_CHROMIUM_EXECUTABLE="${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-$(command -v chromium)}" \
  node ../../../node_modules/playwright/cli.js test bench_webui_terminal_latency.spec.ts -g hub \
  >"$WORK/hub.log" 2>&1) &
for _ in $(seq 120); do
  [ -f "$WORK/hold.json" ] && break
  sleep 2
done
[ -f "$WORK/hold.json" ] || {
  echo "the hub did not come up"
  tail -20 "$WORK/hub.log"
  exit 2
}
PORT=$(sed 's/.*"port":"\([0-9]*\)".*/\1/' "$WORK/hold.json")
SESSION=$(sed 's/.*"sessionId":"\([^"]*\)".*/\1/' "$WORK/hold.json")
AH_PROBE_API_KEY=$(sed 's/.*"apiKey":"\([^"]*\)".*/\1/' "$WORK/hold.json") export AH_PROBE_API_KEY
RESULT=$(nsenter -t "$CLIENT" -n node "$HERE/remote_echo_probe.mjs" "10.9.0.1:$PORT" "$SESSION" 150 120 | tail -1)
echo "one-way delay ${ONE_WAY_MS} ms: $RESULT"
P95=$(echo "$RESULT" | sed 's/.*"RAWB":{[^}]*"p95":\([0-9.]*\).*/\1/')
if awk "BEGIN{exit !($P95 > $BUDGET_MS)}"; then
  echo "FAIL: the second write arrived ${P95} ms after the first (budget ${BUDGET_MS} ms): the hub's socket delays it"
  exit 1
fi
echo "ok: the second write arrived within ${BUDGET_MS} ms of the first"
