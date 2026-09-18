#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — the RustDesk click roundtrip against the managed macOS executor, and
# the packaging blocker that stops it.
#
# The state of this test
# ----------------------
# The roundtrip the milestone describes — connect through the RustDesk web
# client, click a known button, assert the state change is visible through the
# isolated-session automation endpoint while the control session is unchanged —
# cannot be run on macOS today, and the reason is exact rather than vague:
#
#   * `pkgs.rustdesk` in the pinned nixpkgs (rev 549bd84, rustdesk 1.4.6)
#     declares `meta.badPlatforms = [ "x86_64-darwin" "aarch64-darwin"
#     mips-n32 ]`. The attribute exists on `aarch64-darwin`, but nixpkgs
#     refuses to build it there without `allowUnsupportedSystem`.
#   * `nix/package-sets/computer-use.nix` therefore confines `rustdesk` and
#     `rustdesk-server` to `lib.optionals isLinux`, so the *Darwin* computer-use
#     runtime set contains neither, and the managed executor image — which is
#     built from the pinned base plus that set — ships no RustDesk binary and no
#     `/Applications/RustDesk.app`.
#   * `crates/ah-cli/src/use_cmd/desktop/rustdesk_provider.rs` is still a
#     state-tracking stub on every platform: it transitions to `Connected`
#     without launching a host process, so even a RustDesk that *was* installed
#     would not be driven by the provider-neutral contract yet.
#
# So this is a **blocked** result, not a failing one. What it would take to
# unblock it, in order: a Darwin-buildable `rustdesk` (upstream's own macOS
# build is a signed .dmg with a system extension, which is why nixpkgs marks it
# bad rather than merely untested); adding it to the Darwin half of the package
# set; installing it into the managed image as an `/Applications` bundle with
# `kTCCServiceScreenCapture` and `kTCCServiceAccessibility` granted to *its*
# identity too; and replacing the provider stub with real process management.
#
# Why it is still a test and not a comment
# ----------------------------------------
# Every clause above is asserted against the source, so the whole thing runs on
# Linux CI as well as macOS. The day RustDesk becomes buildable on Darwin, or
# the package set stops confining it, or the provider stops being a stub, this
# test **fails** and the milestone gets re-measured — rather than staying
# "blocked" by inertia because nobody re-read a comment. The live half then
# confirms the consequence inside a real image.
#
# Live-half configuration: see e2e_macos_isolated_session_cli_and_mcp_contract_match.sh.
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-session).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

echo "=== M3.c: RustDesk click roundtrip (blocked, and here is exactly why) ==="
echo ""
echo "--- the blocker, asserted at the source ---"

# --- 1. The Darwin runtime set contains no rustdesk --------------------------
#
# Computed by blanking out every `optionals isLinux [...]` block and looking at
# what is left, which is precisely the set a Darwin evaluation produces.

if [[ -f "$package_set" ]]; then
  darwin_rustdesk="$(
    python3 - "$package_set" <<'PY'
import sys
text = open(sys.argv[1]).read()
depth, out, i = 0, [], 0
marker = "optionals isLinux ["
while True:
    j = text.find(marker, i)
    if j < 0:
        out.append(text[i:])
        break
    out.append(text[i:j])
    k = j + len(marker)
    depth = 1
    while k < len(text) and depth:
        if text[k] == '[':
            depth += 1
        elif text[k] == ']':
            depth -= 1
        k += 1
    i = k
outside = "".join(out)
print("absent" if "rustdesk" not in outside else "present")
PY
  )"
  if [[ "$darwin_rustdesk" == "absent" ]]; then
    ok "the Darwin computer-use runtime set contains no rustdesk" \
      "confined to optionals isLinux in ${package_set#"$repo_root"/}"
  else
    ko "the Darwin computer-use runtime set contains no rustdesk" \
      "rustdesk now evaluates on Darwin — re-measure this roundtrip"
  fi
else
  ko "the Darwin computer-use runtime set contains no rustdesk" \
    "no ${package_set#"$repo_root"/}"
fi

# --- 2. The reason is recorded next to the confinement -----------------------
#
# A bare `optionals isLinux` says nothing about *why*. The reason has to travel
# with the code, because that is what a future reader needs in order to know
# whether the situation has changed.

if grep -qi 'badPlatforms' "$package_set"; then
  ok "the confinement records nixpkgs' badPlatforms as its reason" \
    "$(grep -i -m1 'badPlatforms' "$package_set" | sed 's/^ *//' | cut -c1-90)"
else
  ko "the confinement records nixpkgs' badPlatforms as its reason" \
    "no badPlatforms note in ${package_set#"$repo_root"/}"
fi

# --- 3. The remote-view provider is still a stub -----------------------------
#
# The second half of the blocker, and the one that would survive a Darwin
# rustdesk: the provider-neutral contract has no real process management on any
# platform, so there is nothing for a web client to connect to.

provider_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/rustdesk_provider.rs"
if [[ -f "$provider_src" ]] &&
  grep -qi 'stub' "$provider_src" &&
  grep -q 'Placeholder PID' "$provider_src"; then
  ok "the RustDesk remote-view provider is still a state-tracking stub" \
    "no host process is launched, on any platform"
else
  ko "the RustDesk remote-view provider is still a state-tracking stub" \
    "${provider_src#"$repo_root"/} appears to manage a real process now — re-measure this roundtrip"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the consequence, inside the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the managed image ships no RustDesk"
  "the roundtrip itself"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do skipped "$check" "image unreachable"; done
  results
fi

present="$(vm 'command -v rustdesk >/dev/null 2>&1 && echo bin || echo no-bin;
               ls -d /Applications/RustDesk.app >/dev/null 2>&1 && echo app || echo no-app;
               ls -d /opt/homebrew/Caskroom/rustdesk >/dev/null 2>&1 && echo cask || echo no-cask' 2>/dev/null | tr '\n' ' ')"
if [[ "$present" == "no-bin no-app no-cask "* ]]; then
  ok "the managed image ships no RustDesk" "no binary, no app bundle, no cask"
else
  ko "the managed image ships no RustDesk" \
    "something named rustdesk is present ($present) — re-measure this roundtrip"
fi

# The roundtrip is skipped, with the reason stated in full rather than as
# "unsupported". Everything the skip claims was asserted above.
skipped "the roundtrip itself" \
  "no Darwin rustdesk (nixpkgs badPlatforms on aarch64-darwin, rustdesk 1.4.6) and the remote-view provider is a stub"

results
