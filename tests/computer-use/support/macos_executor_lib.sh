# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared plumbing for the M3.c macOS isolated-session tests.
#
# Sourced, never executed. Expects `repo_root` to be set and `pass`/`fail`/`skip`
# to be initialised by the caller.
#
# What lives here is only the machinery every one of these tests needs
# identically — SSH to a disposable guest, the reserved-name refusal, the
# fixture staging, the golden-contract reader. The assertions themselves
# deliberately stay in the individual test files, so a reader can see what a
# test measures without following a call chain.

recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"
provisioner="$recipe_dir/provision-macos-executor-image.sh"
builder="$recipe_dir/build-macos-executor-image.sh"
fixture_dir="$repo_root/fixtures/computer-use/appkit"
package_set="$repo_root/nix/package-sets/computer-use.nix"

# Where the fixture is staged in the guest, and the app name the CLI resolves.
fixture_app="/opt/ah-m3c/Fixture.app"
fixture_name="Fixture"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up, like the other computer-use tests: the FAIL
# messages point into here and have to outlive the run.
work_dir="$(mktemp -d "$log_dir/macos-m3c-XXXXXX")"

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

results() {
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  ((fail > 0)) && exit 1
  exit 0
}

json_get() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc if not isinstance(doc, (list, dict)) else __import__("json").dumps(doc))
' "$image_json" "$1"
}

# Every name the fixture's golden contract publishes, one per line.
golden_control_names() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
names = []
def walk(node):
    if node.get("name"):
        names.append(node["name"])
    for child in node.get("children", []):
        walk(child)
walk(doc["tree"])
print("\n".join(names))' "$fixture_dir/golden-contract.json"
}

# ---------------------------------------------------------------------------
# Reaching the guest
# ---------------------------------------------------------------------------

executor_skip_reason=""

# Resolve the guest and open a multiplexed SSH connection to it. Returns
# non-zero and sets `executor_skip_reason` when the live half cannot run.
executor_connect() {
  if [[ "$(uname -s)" != "Darwin" ]]; then
    executor_skip_reason="not macOS"
    return 1
  fi

  vm_name="${AH_MACOS_EXECUTOR_VM:-}"
  ssh_host="${AH_MACOS_EXECUTOR_SSH_HOST:-}"

  # Names owned by other fleets. These tests launch processes into the guest's
  # GUI session and stage files into /opt, so pointing one at a running CI job
  # would wreck it. Hard refusal, never a prompt, and never a skip — a reserved
  # name is a mistake worth failing over.
  for prefix in repro-vm- ah-linux-builder; do
    if [[ -n "$vm_name" && "$vm_name" == "$prefix"* ]]; then
      ko "refusing to run against '$vm_name'" "reserved prefix '$prefix'"
      results
    fi
  done

  if [[ -z "$ssh_host" && -n "$vm_name" ]]; then
    if ! command -v tart >/dev/null; then
      executor_skip_reason="tart is not installed"
      return 1
    fi
    ssh_host="$(tart ip "$vm_name" --wait 120 2>/dev/null || true)"
    if [[ -z "$ssh_host" ]]; then
      executor_skip_reason="tart VM '$vm_name' is not running"
      return 1
    fi
  fi
  if [[ -z "$ssh_host" ]]; then
    executor_skip_reason="set AH_MACOS_EXECUTOR_VM or AH_MACOS_EXECUTOR_SSH_HOST to a provisioned image"
    return 1
  fi
  if ! command -v sshpass >/dev/null; then
    executor_skip_reason="sshpass is not installed"
    return 1
  fi

  ssh_user="${AH_MACOS_EXECUTOR_SSH_USER:-$(json_get base.adminUser)}"
  ssh_password="${AH_MACOS_EXECUTOR_SSH_PASSWORD:-$ssh_user}"

  # A throwaway known-hosts file: a disposable guest's host key must never be
  # written into the developer's ~/.ssh/known_hosts. The control socket lives in
  # /tmp because a ControlPath over 104 bytes is rejected by ssh, and the log
  # directory is comfortably longer than that.
  known_hosts="$work_dir/known_hosts"
  : >"$known_hosts"
  control_path="/tmp/ah-m3c-$$"
  trap 'vm_disconnect' EXIT
  return 0
}

vm() {
  sshpass -p "$ssh_password" ssh \
    -o "UserKnownHostsFile=$known_hosts" \
    -o StrictHostKeyChecking=no \
    -o IdentityAgent=none \
    -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password \
    -o LogLevel=ERROR \
    -o ConnectTimeout=20 \
    -o ControlMaster=auto \
    -o "ControlPath=$control_path" \
    -o ControlPersist=300 \
    "$ssh_user@$ssh_host" "$@"
}

vm_disconnect() {
  ssh -O exit -o "ControlPath=$control_path" "$ssh_user@$ssh_host" >/dev/null 2>&1 || true
  rm -f "$control_path"
}

# ---------------------------------------------------------------------------
# The fixture, inside the isolated session
# ---------------------------------------------------------------------------

# Build the AppKit fixture in the guest. Deliberately unsigned: it is the thing
# being automated, not the thing holding the grants, and signing it would blur
# which identity the measurement is about.
stage_fixture() {
  vm "cat > /tmp/m3c_fixture.m" <"$fixture_dir/fixture.m" 2>/dev/null
  vm "cat > /tmp/m3c_fixture.plist" <"$fixture_dir/Info.plist" 2>/dev/null
  local out
  out="$(
    vm "app='$fixture_app' bash -s" <<'GUEST' 2>&1
set -u
# Kill any previous instance *before* deleting the bundle out from under it:
# LaunchServices reuses the record of an app whose bundle has vanished, and the
# next `open -a` then attaches to a corpse.
sudo pkill -f "$app" >/dev/null 2>&1 || true
sleep 2
sudo rm -rf "$app"
sudo mkdir -p "$app/Contents/MacOS"
sudo cp /tmp/m3c_fixture.plist "$app/Contents/Info.plist"
sudo clang -Wall -o "$app/Contents/MacOS/fixture" /tmp/m3c_fixture.m \
  -framework Cocoa -fobjc-arc 2>&1 | head -5
sudo chmod -R 755 "$(dirname "$app")"
[ -x "$app/Contents/MacOS/fixture" ] && echo M3C-FIXTURE-STAGED
GUEST
  )"
  printf '%s\n' "$out" >"$work_dir/staging.log"
  grep -q M3C-FIXTURE-STAGED <<<"$out"
}

# Launch it into the executor account's Aqua session.
#
# `launchctl asuser <uid>` is the entry point that puts a process in another
# user's session context; `open -a` then hands the bundle to that session's
# LaunchServices so the app gets a real activation rather than a headless
# process with no window. The fixture needs no TCC grant, which is why it can
# take this path while automation has to go through a launchd job instead.
#
# Any arguments are forwarded to the fixture through `open --args` — M3.d uses
# this to ask for the animation. `--args` rather than an environment variable
# because `open` forwards the former and not the latter.
launch_fixture() {
  local fixture_args=""
  if (($# > 0)); then
    fixture_args=" --args $*"
  fi
  vm "sudo pkill -f '$fixture_app' >/dev/null 2>&1; true" >/dev/null 2>&1
  vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$fixture_app'$fixture_args" >/dev/null 2>&1
  # An AppKit app answers accessibility queries with kAXErrorCannotComplete
  # until its UI is up, so wait for the process rather than racing it.
  local i
  for i in $(seq 1 30); do
    vm "pgrep -f '$fixture_app' >/dev/null" 2>/dev/null && break
    sleep 2
  done
  sleep 5
}
