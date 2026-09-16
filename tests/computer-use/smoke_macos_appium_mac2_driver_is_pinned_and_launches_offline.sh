#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that the Appium Mac2 driver is pinned by the Nix flake and
# usable without any network access.
#
# Appium normally acquires drivers with `appium driver install mac2`, which
# downloads from npm on first use and pins nothing.  nix/npm/appium vendors the
# driver through the same lockfile as the Appium server instead, and
# nix/package-sets/computer-use.nix registers it into Appium's extension
# manifest at build time.  This test asserts the resulting properties so a
# future change cannot quietly go back to a runtime download:
#
#   1. the driver really is inside the built Appium store path;
#   2. the store-resident extension manifest registers it from that same path;
#   3. Appium reports it as installed with the network denied;
#   4. nothing is written into APPIUM_HOME except the projected manifest;
#   5. an Appium server actually loads the Mac2 driver class.
#
# Run inside the Nix dev shell (just computer-use-macos-appium-mac2).

set -euo pipefail

pass=0
fail=0
skip=0

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up: the FAIL messages below point at files in here,
# so they have to outlive the run, exactly like the other computer-use smoke
# tests' logs.
work_dir="$(mktemp -d "$log_dir/appium-mac2-pin-XXXXXX")"

ok() {
  echo "  PASS  $1${2:+  ($2)}"
  pass=$((pass + 1))
}

ko() {
  echo "  FAIL  $1${2:+  ($2)}"
  fail=$((fail + 1))
}

skipped() {
  echo "  SKIP  $1${2:+  ($2)}"
  skip=$((skip + 1))
}

echo "=== Appium Mac2 Driver Pin Smoke Test ==="
echo ""

# --- 1. Locate the Nix-pinned Appium runtime -------------------------------

appium_bin="$(command -v appium || true)"
if [[ -z "$appium_bin" ]]; then
  ko "appium on PATH" "not found; run inside the dev shell"
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  exit 1
fi

# bin/appium is a generated launcher, so resolve the package root from the
# launcher's own location rather than from a symlink target.
appium_root="$(cd "$(dirname "$appium_bin")/.." && pwd -P)"
if [[ "$appium_root" != /nix/store/* ]]; then
  ko "appium comes from the Nix flake" "resolved to $appium_root"
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  exit 1
fi
ok "appium comes from the Nix flake" "$appium_root"

driver_dir="$appium_root/lib/appium/node_modules/appium-mac2-driver"
manifest="$appium_root/lib/appium/node_modules/.cache/appium/extensions.yaml"

# --- 2. The driver is inside the built package -----------------------------

if [[ -f "$driver_dir/package.json" ]]; then
  pinned_version="$(
    node -e 'process.stdout.write(require(process.argv[1] + "/package.json").version)' \
      "$driver_dir"
  )"
  driver_name="$(
    node -e 'process.stdout.write(require(process.argv[1] + "/package.json").appium.driverName)' \
      "$driver_dir"
  )"
  if [[ "$driver_name" == "mac2" ]]; then
    ok "mac2 driver is vendored in the appium package" "appium-mac2-driver@$pinned_version"
  else
    ko "mac2 driver is vendored in the appium package" "driverName=$driver_name"
  fi
else
  ko "mac2 driver is vendored in the appium package" "missing $driver_dir/package.json"
  # Keep the remaining assertions meaningful rather than comparing against an
  # empty string that a stray substring could satisfy.
  pinned_version="<absent>"
fi

# --- 3. The store manifest registers it from the same store path -----------

if [[ -f "$manifest" ]] && grep -q "installPath: $driver_dir\$" "$manifest"; then
  ok "store manifest registers mac2 from the store path"
else
  ko "store manifest registers mac2 from the store path" "manifest=$manifest"
fi

# --- 4. Appium reports the driver as installed with the network denied -----

network_denied() {
  # macOS sandbox profile that keeps the filesystem usable but refuses every
  # outbound connection, so a driver that tried to reach npm would fail loudly.
  /usr/bin/sandbox-exec -p '(version 1)
     (allow default)
     (deny network-outbound)
     (allow network-outbound (remote unix-socket))' "$@"
}

if [[ "$(uname -s)" == "Darwin" ]]; then
  # A "works offline" claim is only meaningful if the offline harness really
  # blocks the network, so prove that first against the same node binary.
  probe_log="$work_dir/network-probe.log"
  if network_denied node -e '
      require("node:https")
        .get("https://registry.npmjs.org/appium-mac2-driver", (r) => {
          console.log("REACHED " + r.statusCode);
          process.exit(0);
        })
        .on("error", (e) => {
          console.log("BLOCKED " + (e.code || e.message));
          process.exit(0);
        });
    ' >"$probe_log" 2>&1 && grep -q '^BLOCKED' "$probe_log"; then
    ok "network-denied harness blocks npm" "$(cat "$probe_log")"
  else
    ko "network-denied harness blocks npm" "log=$probe_log"
  fi

  offline_home="$work_dir/appium-home"
  mkdir -p "$offline_home"
  listing="$work_dir/installed-drivers.json"
  if HOME="$offline_home" XDG_CACHE_HOME="$offline_home/cache" \
    network_denied "$appium_bin" driver list --installed --json >"$listing" 2>"$work_dir/list.log"; then
    if node -e '
        const fs = require("node:fs");
        const drivers = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
        const mac2 = drivers.mac2;
        if (!mac2) {
          throw new Error("mac2 absent from " + JSON.stringify(Object.keys(drivers)));
        }
        if (!mac2.installed) {
          throw new Error("mac2 is not reported as installed");
        }
        if (mac2.version !== process.argv[2]) {
          throw new Error("mac2 " + mac2.version + " != pinned " + process.argv[2]);
        }
        if (mac2.installPath !== process.argv[3]) {
          throw new Error("mac2 installPath " + mac2.installPath + " != " + process.argv[3]);
        }
      ' "$listing" "$pinned_version" "$driver_dir" 2>"$work_dir/list-assert.log"; then
      ok "appium lists mac2 as installed offline" "mac2@$pinned_version"
    else
      ko "appium lists mac2 as installed offline" "$(cat "$work_dir/list-assert.log")"
    fi
  else
    ko "appium lists mac2 as installed offline" "log=$work_dir/list.log"
  fi

  # The projected APPIUM_HOME must stay a manifest projection.  A driver that
  # had been fetched at run time would land in its node_modules instead.
  # `|| true` keeps a missing projection reportable as a FAIL below instead of
  # aborting the whole run under `set -e -o pipefail`.
  projected="$(
    {
      find "$offline_home/cache/agent-harbor/appium-home" -mindepth 1 2>/dev/null || true
    } | sed "s|^$offline_home/cache/agent-harbor/appium-home/[^/]*||" | sort | tr '\n' ' '
  )"
  if [[ "$projected" == " /node_modules /node_modules/.cache /node_modules/.cache/appium /node_modules/.cache/appium/extensions.yaml " ]]; then
    ok "APPIUM_HOME holds only the projected manifest"
  else
    ko "APPIUM_HOME holds only the projected manifest" "contents:$projected"
  fi
else
  skipped "network-denied harness blocks npm" "not macOS"
  skipped "appium lists mac2 as installed offline" "not macOS"
  skipped "APPIUM_HOME holds only the projected manifest" "not macOS"
fi

# --- 5. A server actually loads the Mac2 driver class ----------------------

server_log="$work_dir/appium-server.log"
port="$(node -e '
  const net = require("node:net");
  const srv = net.createServer();
  srv.listen(0, "127.0.0.1", () => {
    const {port} = srv.address();
    srv.close(() => console.log(port));
  });
')"

"$appium_bin" --port "$port" --address 127.0.0.1 --use-drivers mac2 \
  >"$server_log" 2>&1 &
server_pid=$!

ready=""
for _ in $(seq 1 60); do
  if curl -fsS --max-time 2 "http://127.0.0.1:$port/status" >"$work_dir/status.json" 2>/dev/null; then
    ready=1
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    break
  fi
  sleep 1
done

if [[ -n "$ready" ]] && grep -q '"ready":true' "$work_dir/status.json"; then
  ok "appium server with the mac2 driver reports ready"
else
  ko "appium server with the mac2 driver reports ready" "log=$server_log"
fi

if grep -q 'Mac2Driver has been successfully loaded' "$server_log" &&
  grep -q "mac2@$pinned_version" "$server_log"; then
  ok "server loaded Mac2Driver from the pinned package"
else
  ko "server loaded Mac2Driver from the pinned package" "log=$server_log"
fi

if grep -qE 'Requiring driver at '"$driver_dir"'/' "$server_log"; then
  ok "server required the driver from the store path"
else
  ko "server required the driver from the store path" "log=$server_log"
fi

kill "$server_pid" 2>/dev/null || true
wait "$server_pid" 2>/dev/null || true

echo ""
echo "--- Results: $pass passed, $fail failed, $skip skipped ---"

if ((fail > 0)); then
  exit 1
fi
