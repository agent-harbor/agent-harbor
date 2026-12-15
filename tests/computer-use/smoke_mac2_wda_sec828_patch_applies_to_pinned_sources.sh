#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words webdriveragentmac hexd AMHTTP Appium
#
# Smoke test (SEC-828): nix/patches/webdriveragentmac-sec828-origin-host.patch
# applies exactly to the pristine appium-mac2-driver sources pinned by
# nix/npm/appium/package-lock.json, and the patched WebDriverAgentMac sources
# send no CORS headers and check Origin, Sec-Fetch-Site and Host before
# reading a request body.
#
# The Mac2 driver builds WebDriverAgentMac from these sources at session
# start, so the source text is what ships. This runs on Linux; the runtime
# behaviour is covered on macOS by
# crates/ah-cli/tests/desktop_macos_wda_sec828_origin_host.rs.
#
# The pristine tarball is taken, in order, from $AH_MAC2_DRIVER_TGZ, from an
# npm content cache that already holds it (~/.npm/_cacache or a Nix
# *-npm-deps store path), from target/computer-use-cache/, and only then
# downloaded from the lockfile's resolved URL. In every case it is checked
# against the lockfile's integrity hash before use.
#
# Run inside the Nix dev shell (just computer-use-mac2-wda-sec828-patch).

set -euo pipefail

pass=0
fail=0
skip=0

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

finish() {
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  if ((fail > 0)); then
    exit 1
  fi
  exit 0
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
patch_file="$repo_root/nix/patches/webdriveragentmac-sec828-origin-host.patch"
lockfile="$repo_root/nix/npm/appium/package-lock.json"
nix_file="$repo_root/nix/package-sets/computer-use.nix"

log_dir="${AH_TEST_LOG_DIR:-$repo_root/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Kept after the run: FAIL messages point at files in here.
work_dir="$(mktemp -d "$log_dir/mac2-wda-sec828-XXXXXX")"
cache_dir="$repo_root/target/computer-use-cache"

echo "=== Mac2 WebDriverAgentMac SEC-828 Patch Smoke Test ==="
echo ""

# --- 1. Pin: lockfile, nix pin and patch agree ------------------------------

lock_info="$(
  python3 -I - "$lockfile" <<'PY'
import json, sys
entry = json.load(open(sys.argv[1]))["packages"]["node_modules/appium-mac2-driver"]
print(entry["version"], entry["resolved"], entry["integrity"])
PY
)"
read -r lock_version lock_url lock_integrity <<<"$lock_info"
nix_version="$(sed -n 's/^ *appiumMac2DriverVersion = "\(.*\)";$/\1/p' "$nix_file")"

if [[ "$lock_version" == "4.3.5" && "$nix_version" == "$lock_version" ]]; then
  ok "lockfile and nix pin appium-mac2-driver 4.3.5, the version the patch targets" \
    "lock=$lock_version nix=$nix_version"
else
  ko "lockfile and nix pin appium-mac2-driver 4.3.5, the version the patch targets" \
    "lock=$lock_version nix=$nix_version; refresh the SEC-828 patch for a new driver"
fi

if grep -qF -- '-d "$mac2Root" <${../patches/webdriveragentmac-sec828-origin-host.patch}; then' "$nix_file" &&
  grep -qF 'if ! patch -p1 --batch --forward --fuzz=0 ' "$nix_file" &&
  grep -qF "if grep -rq 'Access-Control-Allow-' \"\$mac2Root/WebDriverAgentMac\"; then" "$nix_file" &&
  grep -qF "if ! grep -q 'isAllowedLoopbackRequestWithHeaderFields:requestHeaders'" "$nix_file"; then
  ok "computer-use.nix applies the patch to the driver root with no fuzz and asserts its effect"
else
  ko "computer-use.nix applies the patch to the driver root with no fuzz and asserts its effect" "$nix_file"
fi

# --- 2. Pristine tarball, verified against the lockfile integrity -----------

integrity_matches() {
  python3 -I - "$1" "$lock_integrity" <<'PY'
import base64, hashlib, sys
algo, _, digest = sys.argv[2].partition("-")
h = hashlib.new(algo)
with open(sys.argv[1], "rb") as f:
    for chunk in iter(lambda: f.read(1 << 20), b""):
        h.update(chunk)
sys.exit(0 if base64.b64encode(h.digest()).decode() == digest else 1)
PY
}

cacache_rel="$(
  python3 -I - "$lock_integrity" <<'PY'
import base64, sys
algo, _, digest = sys.argv[1].partition("-")
hexd = base64.b64decode(digest).hex()
print(f"content-v2/{algo}/{hexd[:2]}/{hexd[2:4]}/{hexd[4:]}")
PY
)"

candidates=()
[[ -n "${AH_MAC2_DRIVER_TGZ:-}" ]] && candidates+=("$AH_MAC2_DRIVER_TGZ")
candidates+=("${HOME:-/nonexistent}/.npm/_cacache/$cacache_rel")
for deps in /nix/store/*-npm-deps; do
  [[ -d "$deps/_cacache" ]] && candidates+=("$deps/_cacache/$cacache_rel")
done
cached_tgz="$cache_dir/appium-mac2-driver-$lock_version.tgz"
candidates+=("$cached_tgz")

tgz=""
for candidate in "${candidates[@]}"; do
  if [[ -f "$candidate" ]] && integrity_matches "$candidate"; then
    tgz="$candidate"
    break
  fi
done

if [[ -z "$tgz" ]]; then
  mkdir -p "$cache_dir"
  if curl -fsSL --max-time 120 -o "$work_dir/download.tgz" "$lock_url" 2>"$work_dir/download.log" &&
    integrity_matches "$work_dir/download.tgz"; then
    mv "$work_dir/download.tgz" "$cached_tgz"
    tgz="$cached_tgz"
  fi
fi

if [[ -z "$tgz" ]]; then
  ko "pristine appium-mac2-driver $lock_version tarball matches the lockfile integrity" \
    "none cached and download failed (log=$work_dir/download.log); set AH_MAC2_DRIVER_TGZ"
  finish
fi
ok "pristine appium-mac2-driver $lock_version tarball matches the lockfile integrity" "$tgz"

pristine="$work_dir/pristine"
patched="$work_dir/patched"
mkdir -p "$pristine" "$patched"
tar -xzf "$tgz" -C "$pristine"
tar -xzf "$tgz" -C "$patched"
pkg="$patched/package"
routing="$pkg/WebDriverAgentMac/WebDriverAgentLib/Routing"

if grep -q 'Access-Control-Allow-Origin' "$pristine/package/WebDriverAgentMac/WebDriverAgentLib/Routing/FBWebServer.m"; then
  ok "control: the pristine sources set Access-Control-Allow-Origin"
else
  ko "control: the pristine sources set Access-Control-Allow-Origin" \
    "the unpatched baseline changed; the remaining checks would prove nothing"
fi

# --- 3. The patch applies exactly -------------------------------------------

patch_log="$work_dir/patch.log"
if patch -p1 --batch --forward --fuzz=0 --no-backup-if-mismatch -d "$pkg" \
  <"$patch_file" >"$patch_log" 2>&1; then
  if grep -q 'Hunk' "$patch_log"; then
    ko "patch applies to the pristine sources without offset or fuzz" "log=$patch_log"
  else
    ok "patch applies to the pristine sources without offset or fuzz"
  fi
else
  ko "patch applies to the pristine sources without offset or fuzz" "log=$patch_log"
  finish
fi

changed="$(cd "$work_dir" && diff -rq pristine/package patched/package | sort || true)"
expected_changed="$(printf '%s\n' \
  "Files pristine/package/WebDriverAgentMac/WebDriverAgentLib/Routing/AMHTTPServer.m and patched/package/WebDriverAgentMac/WebDriverAgentLib/Routing/AMHTTPServer.m differ" \
  "Files pristine/package/WebDriverAgentMac/WebDriverAgentLib/Routing/FBWebServer.m and patched/package/WebDriverAgentMac/WebDriverAgentLib/Routing/FBWebServer.m differ")"
if [[ "$changed" == "$expected_changed" ]]; then
  ok "patch changes exactly FBWebServer.m and AMHTTPServer.m"
else
  ko "patch changes exactly FBWebServer.m and AMHTTPServer.m" "got: $changed"
fi

# --- 4. The patched sources ---------------------------------------------------

if grep -rq 'Access-Control-Allow-' "$pkg/WebDriverAgentMac"; then
  ko "patched WebDriverAgentMac sets no Access-Control-Allow-* header" \
    "$(grep -rn 'Access-Control-Allow-' "$pkg/WebDriverAgentMac" | head -3)"
else
  ok "patched WebDriverAgentMac sets no Access-Control-Allow-* header"
fi

# The check must run inside parsedRequestHeaderFromBuffer, after the headers
# are parsed and before the body length is resolved, and a refused request
# must return there so that no body byte is read and no route runs.
order="$(
  awk '
    /^- \(nullable AMPendingHTTPRequestHeader \*\)parsedRequestHeaderFromBuffer:/ { inside = 1 }
    inside && /^}/ { inside = 0 }
    inside && /\[self parsedHeaderFieldsFromLines:lines forClient:client\]/ { print "parse" }
    inside && /if \(!\[self isAllowedLoopbackRequestWithHeaderFields:requestHeaders\]\) \{/ { print "check" }
    inside && /\[self respondForbiddenToClient:client\];/ { print "forbid"; after_forbid = 1; next }
    inside && after_forbid { print ($0 == "    return nil;" ? "return" : "no-return"); after_forbid = 0 }
    inside && /\[self resolveBodyLength:&contentLength/ { print "body" }
  ' "$routing/AMHTTPServer.m" | paste -sd' '
)"
if [[ "$order" == "parse check forbid return body" ]]; then
  ok "Origin/Host check runs after header parsing, returns on refusal, and precedes body handling"
else
  ko "Origin/Host check runs after header parsing, returns on refusal, and precedes body handling" \
    "order: $order"
fi

am="$routing/AMHTTPServer.m"

# The whole check, compared as text: every refusal branch, the accepted
# names, the bound-port comparison, the 403 and the connection close.
expected_check="$work_dir/expected-check.m"
actual_check="$work_dir/actual-check.m"
cat >"$expected_check" <<'OBJC'
- (BOOL)isAllowedLoopbackRequestWithHeaderFields:(NSDictionary<NSString *, NSString *> *)requestHeaders
{
  if (nil != requestHeaders[@"origin"]) {
    return NO;
  }
  NSString *fetchSite = requestHeaders[@"sec-fetch-site"].lowercaseString;
  if ([fetchSite isEqualToString:@"cross-site"] || [fetchSite isEqualToString:@"same-site"]) {
    return NO;
  }
  NSString *host = requestHeaders[@"host"];
  if (nil == host) {
    return NO;
  }
  NSRange portSeparator = [host rangeOfString:@":" options:NSBackwardsSearch];
  if (NSNotFound == portSeparator.location) {
    return NO;
  }
  NSString *hostName = [host substringToIndex:portSeparator.location].lowercaseString;
  NSString *hostPort = [host substringFromIndex:portSeparator.location + 1];
  // The socket reports the port the listener is bound to, which is also what the Appium Mac2
  // driver connects to and therefore what it sends in its Host header.
  NSString *boundPort = [NSString stringWithFormat:@"%u", (unsigned int)self.socket.port];
  if (![hostPort isEqualToString:boundPort]) {
    return NO;
  }
  return [hostName isEqualToString:@"127.0.0.1"] || [hostName isEqualToString:@"localhost"];
}

- (void)respondForbiddenToClient:(nw_connection_t)client
{
  RouteResponse *forbidden = [RouteResponse new];
  id<FBResponsePayload> payload = FBResponseWithStatus([FBCommandStatus invalidArgumentErrorWithMessage:@"Forbidden"
                                                                                              traceback:nil]);
  [payload dispatchWithResponse:forbidden];
  // No FBCommandStatus maps to 403, so the W3C error body is kept and only the HTTP status set.
  forbidden.statusCode = kHTTPStatusCodeForbidden;
  [self failClient:client withResponse:forbidden];
}
---
  NSDictionary<NSString *, NSString *> *requestHeaders = [self parsedHeaderFieldsFromLines:lines forClient:client];
  if (nil == requestHeaders) {
    return nil;
  }
  // SEC-828: refuse before any body is read or any route runs, and close the connection.
  if (![self isAllowedLoopbackRequestWithHeaderFields:requestHeaders]) {
    [self respondForbiddenToClient:client];
    return nil;
  }
  NSUInteger contentLength = 0;
  if (![self resolveBodyLength:&contentLength fromHeaderFields:requestHeaders forClient:client]) {
OBJC
awk '
  /^- \(BOOL\)isAllowedLoopbackRequestWithHeaderFields:/ { in_check = 1 }
  in_check && /^\/\/ Parses the request line/ { in_check = 0 }
  in_check { lines[++n] = $0 }
  /^  NSDictionary<NSString \*, NSString \*> \*requestHeaders = \[self parsedHeaderFieldsFromLines:/ { in_call = 1 }
  in_call { call[++m] = $0 }
  in_call && /\[self resolveBodyLength:&contentLength/ { in_call = 0 }
  END {
    while (n > 0 && lines[n] == "") n--   # drop the blank line before the next comment
    for (i = 1; i <= n; i++) print lines[i]
    print "---"
    for (i = 1; i <= m; i++) print call[i]
  }
' "$am" >"$actual_check"
if diff -u "$expected_check" "$actual_check" >"$work_dir/check.diff"; then
  ok "the Origin/Sec-Fetch-Site/Host check and its call site match the expected text"
else
  ko "the Origin/Sec-Fetch-Site/Host check and its call site match the expected text" \
    "diff=$work_dir/check.diff"
fi

# Rules outside that block, as one exact source line each.
expect_line() {
  local label="$1" file="$2" line="$3"
  if grep -qxF -- "$line" "$file"; then
    ok "$label"
  else
    ko "$label" "missing line: $line"
  fi
}

expect_line "a repeated Host header is rejected" "$am" \
  '         || [normalizedName isEqualToString:@"host"])'
expect_line "403 has its reason phrase" "$am" \
  '    return @"Forbidden";'

# --- 5. The dev shell's Appium ships the patched sources ----------------------

appium_bin="$(command -v appium || true)"
if [[ -z "$appium_bin" ]]; then
  skipped "dev shell appium ships the patched WebDriverAgentMac" "appium not on PATH"
else
  appium_root="$(cd "$(dirname "$appium_bin")/.." && pwd -P)"
  driver_dir="$appium_root/lib/appium/node_modules/appium-mac2-driver"
  if [[ ! -d "$driver_dir/WebDriverAgentMac" ]]; then
    ko "dev shell appium ships the patched WebDriverAgentMac" "missing $driver_dir"
  elif diff -q "$routing/AMHTTPServer.m" "$driver_dir/WebDriverAgentMac/WebDriverAgentLib/Routing/AMHTTPServer.m" >/dev/null &&
    diff -q "$routing/FBWebServer.m" "$driver_dir/WebDriverAgentMac/WebDriverAgentLib/Routing/FBWebServer.m" >/dev/null; then
    ok "dev shell appium ships the patched WebDriverAgentMac" "$driver_dir"
  else
    ko "dev shell appium ships the patched WebDriverAgentMac" \
      "$driver_dir differs from the patched sources; re-enter the dev shell"
  fi
fi

finish
