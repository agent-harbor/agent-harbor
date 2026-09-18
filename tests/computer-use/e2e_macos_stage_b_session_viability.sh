#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M0.c Stage B — full session viability for the macOS managed executor image.
#
# Stage A proved a session can be *created* off-console and released again.
# Stage B asks the harder question: is such a session any use? The milestone
# lists six things it must support, and this test measures all six against a
# real provisioned image.
#
# The headline finding this test encodes
# --------------------------------------
# M0.d recorded that `screencapture(1)` fails with "could not create image from
# display" in a --no-graphics guest even for the console user, and concluded
# that such a guest has *no display at all* — so that a virtual display, and
# therefore a different hypervisor invocation, would be required.
#
# That conclusion is wrong, and the test pins down the truth so it cannot
# regress into folklore again:
#
#   * The display was never missing. CGGetActiveDisplayList reports exactly one
#     1024x768 display in a --no-graphics guest, and ScreenCaptureKit enumerates
#     it as an SCDisplay.
#   * `screencapture(1)`'s message is simply what it prints for any failure to
#     obtain a frame, a TCC refusal included, which is what made it misleading.
#   * What capture actually needs is two things at once: the caller must be
#     attributed to an identity holding kTCCServiceScreenCapture, *and* it must
#     run inside an Aqua (GUI) session. Outside a session, ScreenCaptureKit does
#     not refuse — it never calls back at all.
#
# So an Aqua session is sufficient, and attaching a display to the VM is not
# required. `tart run --vnc-experimental` and plain `tart run` were both
# measured and changed nothing either way.
#
# The second finding, which is a real limit rather than a correction
# -----------------------------------------------------------------
# The session M0.c's selected method creates is a *loginwindow* session: uid 0,
# off-console, with its own loginwindow process, and no gui/<uid> domain for
# anybody. Creating it does not log the executor account in, and nothing in the
# SkyLight surface does. The Aqua session this test exercises is therefore
# obtained the only way that works headlessly on macOS 26.5: the executor
# account is the console auto-login user. The test asserts both halves — that
# the Aqua session delivers the whole matrix, and that the off-console create on
# its own does not produce one — so the distinction stays recorded.
#
# What the live half does to the guest
# ------------------------------------
# It reboots it twice and rewrites its auto-login configuration. That is only
# ever acceptable against a disposable image, which is why it runs against an
# explicitly named tart VM and never against anything by default. It refuses VM
# names belonging to other fleets.
#
# Live-half configuration:
#   AH_MACOS_EXECUTOR_VM        tart VM name (IP resolved with `tart ip`)
#   AH_MACOS_EXECUTOR_SSH_HOST  host/IP, as an alternative to the VM name
#   AH_MACOS_EXECUTOR_SSH_USER  admin account (default: image.json base.adminUser)
#   AH_MACOS_EXECUTOR_SSH_PASSWORD  its password (default: same as the user name)
#
# Build an image to run the live half against with:
#   nix/vm-recipes/macos-executor/build-macos-executor-image.sh --ah-binary <ah> --keep-running
#
# Run inside the Nix dev shell (just computer-use-macos-stage-b-session-viability).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"
helper_source="$repo_root/tests/computer-use/support/macos_skylight_session_roundtrip_vmonly.c"
capture_probe="$repo_root/tests/computer-use/support/macos_stage_b_screencapture_probe.m"
ax_probe="$repo_root/tests/computer-use/support/macos_stage_b_accessibility_probe.m"
fixture_dir="$repo_root/fixtures/computer-use/appkit"
package_set="$repo_root/nix/package-sets/computer-use.nix"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up, like the other computer-use tests: the FAIL
# messages point into here and have to outlive the run.
work_dir="$(mktemp -d "$log_dir/macos-stage-b-XXXXXX")"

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

echo "=== M0.c Stage B: macOS session viability ==="
echo ""
echo "--- instruments ---"

# --- 1. The instruments this stage needs all exist ---------------------------

missing=""
for file in "$helper_source" "$capture_probe" "$ax_probe" \
  "$fixture_dir/fixture.m" "$fixture_dir/Info.plist" \
  "$fixture_dir/golden-contract.json" "$image_json"; do
  [[ -f "$file" ]] || missing+=" ${file#"$repo_root"/}"
done
if [[ -z "$missing" ]]; then
  ok "Stage B's probes and fixture are present"
else
  ko "Stage B's probes and fixture are present" "missing:$missing"
  results
fi

# --- 2. The mutating helper is still double-guarded --------------------------
#
# Stage B extended this helper with --hold and --no-release, which make it
# easier to leave a session lying around. That makes the guards *more*
# important, not less, so they are re-asserted here rather than assumed.

if grep -q 'AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND' "$helper_source" &&
  grep -q -- '--i-am-on-a-disposable-vm' "$helper_source"; then
  ok "the mutating session helper still requires both guards"
else
  ko "the mutating session helper still requires both guards" \
    "${helper_source#"$repo_root"/}"
fi

if grep -rqE '^[^#]*macos_skylight_session_roundtrip_vmonly' "$repo_root/Justfile"; then
  ko "the mutating session helper is wired to no host just target" \
    "it appears in the Justfile"
else
  ok "the mutating session helper is wired to no host just target"
fi

# Stage B needs to observe a session while it is still up, and to leave one up
# on purpose. Without these the matrix cannot be measured at all.
if grep -q -- '--hold' "$helper_source" && grep -q -- '--no-release' "$helper_source"; then
  ok "the helper can hold a created session open for observation"
else
  ko "the helper can hold a created session open for observation" \
    "--hold/--no-release missing"
fi

# --- 3. RustDesk (matrix item 5) is a packaging blocker, recorded as one ------
#
# Asserted at the source, so it runs on Linux CI too and so the day RustDesk
# becomes available on Darwin this check fails and the milestone gets revisited
# rather than quietly staying "blocked" forever.

if [[ -f "$package_set" ]]; then
  rustdesk_linux_only="$(
    python3 - "$package_set" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
# The Darwin runtime set is everything *outside* `optionals isLinux [...]`.
# Find each optionals-isLinux block and blank it out, then look for rustdesk in
# what is left: anything remaining would ship on macOS too.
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
print("linux-only" if "rustdesk" not in outside else "also-on-darwin")
PY
  )"
  if [[ "$rustdesk_linux_only" == "linux-only" ]]; then
    ok "rustdesk is confined to the Linux runtime set" \
      "matrix item 5 is a packaging blocker, not a failure"
  else
    ko "rustdesk is confined to the Linux runtime set" \
      "it now appears outside optionals isLinux — re-measure matrix item 5"
  fi
else
  ko "rustdesk is confined to the Linux runtime set" "no ${package_set#"$repo_root"/}"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "gui/<uid> is absent for agent-harbor before any GUI login"
  "the off-console created session is a loginwindow session, not an Aqua one"
  "gui/<uid> appears for agent-harbor once it holds a session"
  "a per-user LaunchAgent auto-starts in that session"
  "the LaunchAgent heartbeat is published from that session"
  "the fixture app runs in that session"
  "the fixture app is reachable through NSAccessibility"
  "the accessibility tree matches the fixture's golden contract"
  "screen capture produces a real image from that session"
  "screen capture fails without an Aqua session"
  "the session persists after the creating connection disconnects"
  "rustdesk is unavailable in the image"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

[[ "$(uname -s)" == "Darwin" ]] || live_skip "not macOS"

vm_name="${AH_MACOS_EXECUTOR_VM:-}"
ssh_host="${AH_MACOS_EXECUTOR_SSH_HOST:-}"

# Names owned by other fleets. This test reboots the guest and rewrites its
# login configuration, so pointing it at one of these would wreck a running CI
# job. Hard refusal, never a prompt.
for prefix in repro-vm- ah-linux-builder; do
  if [[ -n "$vm_name" && "$vm_name" == "$prefix"* ]]; then
    ko "refusing to run against '$vm_name'" "reserved prefix '$prefix'"
    results
  fi
done

if [[ -z "$ssh_host" && -n "$vm_name" ]]; then
  command -v tart >/dev/null || live_skip "tart is not installed"
  ssh_host="$(tart ip "$vm_name" --wait 120 2>/dev/null || true)"
  [[ -n "$ssh_host" ]] || live_skip "tart VM '$vm_name' is not running"
fi
[[ -n "$ssh_host" ]] ||
  live_skip "set AH_MACOS_EXECUTOR_VM or AH_MACOS_EXECUTOR_SSH_HOST to a provisioned image"
command -v sshpass >/dev/null || live_skip "sshpass is not installed"

ssh_user="${AH_MACOS_EXECUTOR_SSH_USER:-$(json_get base.adminUser)}"
ssh_password="${AH_MACOS_EXECUTOR_SSH_PASSWORD:-$ssh_user}"
account="$(json_get account.name)"
bundle_identifier="$(json_get bundle.identifier)"
signing_identity="$(json_get bundle.signingIdentity)"
keychain="$(json_get bundle.keychain)"
keychain_password="$(json_get bundle.keychainPassword)"

# A throwaway known-hosts file: a disposable guest's host key must never be
# written into the developer's ~/.ssh/known_hosts. The control socket lives in
# /tmp because a ControlPath over 104 bytes is rejected by ssh, and the log
# directory is comfortably longer than that.
known_hosts="$work_dir/known_hosts"
: >"$known_hosts"
control_path="/tmp/ah-stage-b-$$"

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

cleanup() { vm_disconnect; }
trap cleanup EXIT

# OpenSSH penalises a source that fails authentication repeatedly, and a
# freshly rebooted guest refuses passwords for a while before it settles, so
# both paths need patience rather than a single attempt.
vm_wait_for_ssh() {
  local deadline=$((SECONDS + ${1:-420}))
  while ((SECONDS < deadline)); do
    vm true 2>/dev/null && return 0
    sleep 5
  done
  return 1
}

# sshd answers well before the console session has finished logging in, and
# almost everything here depends on that session rather than on sshd. Until the
# login completes, the console session is still owned by a helper uid (88) and a
# process that asks WindowServer for a connection gets connection id 0 — at
# which point SLSCreateLoginSessionWithDataAndVisibility does not fail, it
# *hangs*, and the helper reports "entry-point-did-not-return". So every phase
# waits for the login to be done, not merely for ssh to answer.
vm_wait_for_console_login() {
  local deadline=$((SECONDS + ${1:-420}))
  while ((SECONDS < deadline)); do
    if vm "echo 'show State:/Users/ConsoleUser' | scutil 2>/dev/null |
            grep -q 'kCGSessionLoginDoneKey : TRUE'" 2>/dev/null; then
      return 0
    fi
    sleep 5
  done
  return 1
}

vm_reboot() {
  vm 'sync; sync; sudo shutdown -r now >/dev/null 2>&1 &' >/dev/null 2>&1 || true
  # Writes made over the connection must be on disk before the guest goes down,
  # and the control socket must not be reused across the reboot.
  sleep 30
  vm_disconnect
  vm_wait_for_ssh 600 || return 1
  vm_wait_for_console_login 420
}

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do skipped "$check" "image unreachable"; done
  results
fi

account_uid="$(vm "id -u $account" 2>/dev/null | tr -d '\r\n')"
admin_uid="$(vm "id -u $ssh_user" 2>/dev/null | tr -d '\r\n')"
if [[ -z "$account_uid" ]]; then
  ko "the $account account exists in the image" "no uid"
  for check in "${live_checks[@]:1}"; do skipped "$check" "no $account account"; done
  results
fi
echo "      ($account uid=$account_uid, $ssh_user uid=$admin_uid)"

# Console auto-login for a named account. This is the only mechanism that gives
# an account an Aqua session headlessly on macOS 26.5, and the test needs to
# point it at two different accounts in turn.
#
# Both halves must move together. `autoLoginUser` names the account and
# /etc/kcpassword holds its obfuscated password; setting the name while leaving
# the *other* account's password behind makes loginwindow attempt the login,
# fail, and sit at the login screen forever — which looks exactly like a guest
# that never finished booting.
vm_set_autologin() { # user password
  vm "sudo /usr/bin/python3 -c '
import sys
key = bytes([0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F])
pw = sys.argv[1].encode()
buf = pw + b\"\\x00\" * (12 - (len(pw) % 12))
open(\"/etc/kcpassword\", \"wb\").write(
    bytes(b ^ key[i % len(key)] for i, b in enumerate(buf)))
' '$2' &&
     sudo chmod 600 /etc/kcpassword &&
     sudo defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser '$1'" >/dev/null 2>&1
}

# --- phase A: force, and then observe, the before-state ----------------------
#
# "gui/<uid> is absent before any GUI login" is only worth asserting if the
# absence was not simply inherited from however the guest happened to be left.
# So the test *puts* the guest into the before-state — console auto-login back
# on the admin account — reboots, and observes.

vm_set_autologin "$ssh_user" "$ssh_password"
if ! vm_reboot; then
  ko "gui/<uid> is absent for agent-harbor before any GUI login" "guest did not come back from reboot"
  for check in "${live_checks[@]:2}"; do skipped "$check" "guest unreachable"; done
  results
fi

before_gui="$(vm "sudo launchctl print gui/$account_uid 2>&1 | head -2" 2>/dev/null)"
if grep -qi "Could not find domain" <<<"$before_gui"; then
  ok "gui/<uid> is absent for agent-harbor before any GUI login" \
    "gui/$account_uid: $(tr '\n' ' ' <<<"$before_gui" | sed 's/  */ /g')"
else
  ko "gui/<uid> is absent for agent-harbor before any GUI login" \
    "expected no domain, got: $(tr '\n' ' ' <<<"$before_gui")"
fi

# --- the off-console create, and what it is *not* ----------------------------
#
# M0.c's selected method really does create a session. It just does not create
# an Aqua one, and the difference is the whole reason Stage B needed its own
# investigation. Measured here so the negative is a recorded result.

vm "cat > /tmp/stage_b_roundtrip.c" <"$helper_source" 2>/dev/null
create_out="$(
  vm 'bash -s' <<'GUEST' 2>&1
set -u
clang -Wall -o /tmp/stage_b_roundtrip /tmp/stage_b_roundtrip.c -framework CoreFoundation 2>&1 | head -5
sudo rm -f /var/tmp/stage_b_create.log
sudo nohup env AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND=1 /tmp/stage_b_roundtrip \
  --i-am-on-a-disposable-vm --visibility 0 --hold 45 \
  >/var/tmp/stage_b_create.log 2>&1 </dev/null &
# The create itself returns in a second or two; poll rather than guess, but
# leave a ceiling so a wedged WindowServer still produces a verdict.
for _ in $(seq 1 30); do
  grep -q 'CREATE-VERDICT' /var/tmp/stage_b_create.log 2>/dev/null && break
  sleep 2
done
grep -E 'NEW-SESSION-ID|OFFCONSOLE-VERDICT|CALL TIMED-OUT|MAIN-CONNECTION-ID' /var/tmp/stage_b_create.log
# The created session's own loginwindow, and the uid it runs as.
ps -Ao uid,command | grep '[l]oginwindow' | awk '{print "LOGINWINDOW uid=" $1}'
for u in 0 $(id -u agent-harbor 2>/dev/null); do
  printf 'GUI-DOMAIN %s => ' "$u"
  sudo launchctl print "gui/$u" 2>&1 | head -1
done
GUEST
)"
printf '%s\n' "$create_out" >"$work_dir/offconsole-create.log"
created_offconsole=0
grep -q 'originalKeptConsole=yes' <<<"$create_out" && created_offconsole=1
created_is_loginwindow=0
grep -q 'LOGINWINDOW uid=0' <<<"$create_out" && created_is_loginwindow=1
no_gui_for_account=0
grep -qE "GUI-DOMAIN $account_uid => .*(Could not find domain|Bad request)" <<<"$create_out" &&
  no_gui_for_account=1
if ((created_offconsole == 1 && created_is_loginwindow == 1 && no_gui_for_account == 1)); then
  ok "the off-console created session is a loginwindow session, not an Aqua one" \
    "uid 0 loginwindow, still no gui/$account_uid"
else
  ko "the off-console created session is a loginwindow session, not an Aqua one" \
    "offConsole=$created_offconsole loginwindow=$created_is_loginwindow noGui=$no_gui_for_account; see ${work_dir#"$repo_root"/}/offconsole-create.log"
fi

# --- stage the probes, the fixture and the jobs ------------------------------

vm "cat > /tmp/stage_b_capture.m" <"$capture_probe" 2>/dev/null
vm "cat > /tmp/stage_b_ax.m" <"$ax_probe" 2>/dev/null
vm "cat > /tmp/stage_b_fixture.m" <"$fixture_dir/fixture.m" 2>/dev/null
vm "cat > /tmp/stage_b_fixture.plist" <"$fixture_dir/Info.plist" 2>/dev/null

# The staging body is a quoted heredoc so the guest script stays literal (no
# host-side expansion of $ or backticks) while still receiving the few values it
# needs through the environment.
stage_out="$(
  vm "account='$account' account_uid='$account_uid' identifier='$bundle_identifier' identity='$signing_identity' keychain='$keychain' keychain_password='$keychain_password' bash -s" <<'GUEST' 2>&1
set -u
sudo mkdir -p /opt/ah-stage-b /var/tmp/stage-b
sudo chmod 1777 /var/tmp/stage-b

build_signed_bundle() { # name executable source frameworks...
  local name="$1" exe="$2" src="$3"; shift 3
  local app="/opt/ah-stage-b/$name.app"
  sudo rm -rf "$app"
  sudo mkdir -p "$app/Contents/MacOS"
  sudo clang -o "$app/Contents/MacOS/$exe" "$src" -fobjc-arc "$@" 2>&1 | head -5
  sudo tee "$app/Contents/Info.plist" >/dev/null <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$identifier</string>
<key>CFBundleName</key><string>$name</string>
<key>CFBundleExecutable</key><string>$exe</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
  # Signed with the image's own identity so TCC's stored code requirement
  # matches: an unsigned copy is refused with -3801 no matter where it runs.
  sudo codesign --force --sign "$identity" --identifier "$identifier" \
    --keychain "$keychain" "$app" 2>&1 | grep -v 'replacing existing signature' || true
}

sudo security unlock-keychain -p "$keychain_password" "$keychain" 2>&1 | head -2
build_signed_bundle CaptureProbe capture /tmp/stage_b_capture.m \
  -framework ScreenCaptureKit -framework Foundation -framework CoreGraphics \
  -framework ImageIO -framework CoreServices
build_signed_bundle AxProbe ax /tmp/stage_b_ax.m \
  -framework Foundation -framework ApplicationServices -framework AppKit

# The fixture is an ordinary app: it is the thing being automated, not the
# thing holding the grants, so it is deliberately left unsigned.
sudo rm -rf /opt/ah-stage-b/Fixture.app
sudo mkdir -p /opt/ah-stage-b/Fixture.app/Contents/MacOS
sudo cp /tmp/stage_b_fixture.plist /opt/ah-stage-b/Fixture.app/Contents/Info.plist
sudo clang -Wall -o /opt/ah-stage-b/Fixture.app/Contents/MacOS/fixture \
  /tmp/stage_b_fixture.m -framework Cocoa -fobjc-arc 2>&1 | head -5

# The heartbeat records the audit session id it is running in, so the log
# proves *where* the agent started, not merely that it started.
cat > /tmp/stage_b_heartbeat.sh <<'EOF'
#!/bin/bash
while true; do
  printf '%s uid=%s asid=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(id -u)" \
    "$(/opt/ah-stage-b/asid 2>/dev/null || echo '?')" >> /var/tmp/stage-b/heartbeat.log
  sleep 5
done
EOF
sudo cp /tmp/stage_b_heartbeat.sh /opt/ah-stage-b/heartbeat.sh
cat > /tmp/asid.c <<'EOF'
#include <bsm/audit.h>
#include <bsm/audit_session.h>
#include <stdio.h>
int main(void) {
  auditinfo_addr_t info;
  if (getaudit_addr(&info, sizeof(info)) == 0) printf("%u\n", info.ai_asid);
  else printf("?\n");
  return 0;
}
EOF
clang -o /tmp/asid /tmp/asid.c 2>&1 | head -3
sudo cp /tmp/asid /opt/ah-stage-b/asid
sudo chmod -R 755 /opt/ah-stage-b

agents="/Users/$account/Library/LaunchAgents"
sudo mkdir -p "$agents"
make_job() { # plist-path label runatload program args...
  local path="$1" label="$2" runatload="$3"; shift 3
  local args=""
  for a in "$@"; do args="$args<string>$a</string>"; done
  sudo tee "$path" >/dev/null <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>ProgramArguments</key><array>$args</array>
<key>RunAtLoad</key><$runatload/>
<key>StandardOutPath</key><string>/var/tmp/stage-b/$label.out</string>
<key>StandardErrorPath</key><string>/var/tmp/stage-b/$label.err</string>
</dict></plist>
PLIST
}
make_job "$agents/stage-b.heartbeat.plist" stage-b.heartbeat true /opt/ah-stage-b/heartbeat.sh
make_job "$agents/stage-b.fixture.plist"   stage-b.fixture   true /opt/ah-stage-b/Fixture.app/Contents/MacOS/fixture
make_job "$agents/stage-b.ax.plist"        stage-b.ax        false /opt/ah-stage-b/AxProbe.app/Contents/MacOS/ax fixture
make_job "$agents/stage-b.capture.plist"   stage-b.capture   false /opt/ah-stage-b/CaptureProbe.app/Contents/MacOS/capture /var/tmp/stage-b/session.png
sudo chown -R "$account" "$agents"

# The anti-vacuity control: the *same signed binary* with the *same grant*, run
# as a system daemon so it has no Aqua session. If this ever succeeds, the
# session is not what makes capture work and the matrix result is meaningless.
sudo tee /Library/LaunchDaemons/stage-b.capture.nosession.plist >/dev/null <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>stage-b.capture.nosession</string>
<key>ProgramArguments</key><array>
<string>/opt/ah-stage-b/CaptureProbe.app/Contents/MacOS/capture</string>
<string>/var/tmp/stage-b/nosession.png</string></array>
<key>RunAtLoad</key><false/>
<key>UserName</key><string>$account</string>
<key>StandardOutPath</key><string>/var/tmp/stage-b/nosession.out</string>
<key>StandardErrorPath</key><string>/var/tmp/stage-b/nosession.err</string>
</dict></plist>
PLIST

sudo rm -f /var/tmp/stage-b/heartbeat.log /var/tmp/stage-b/session.png /var/tmp/stage-b/nosession.png
echo STAGE-B-STAGED
GUEST
)"
printf '%s\n' "$stage_out" >"$work_dir/staging.log"
if ! grep -q STAGE-B-STAGED <<<"$stage_out"; then
  ko "staging Stage B's probes into the image" "see ${work_dir#"$repo_root"/}/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "staging failed"; done
  results
fi

# --- phase B: the executor account holds an Aqua session ---------------------
#
# The provisioner sets each account's password to its own name, so the executor
# account's password is its own name too.
vm_set_autologin "$account" "$account"

if ! vm_reboot; then
  ko "gui/<uid> appears for agent-harbor once it holds a session" "guest did not come back"
  for check in "${live_checks[@]:4}"; do skipped "$check" "guest unreachable"; done
  results
fi

# Login, and the LaunchAgents with it, settle a little after sshd answers.
for _ in $(seq 1 40); do
  vm "sudo launchctl print gui/$account_uid >/dev/null 2>&1" && break
  sleep 5
done

after_gui="$(vm "sudo launchctl print gui/$account_uid 2>&1 | head -8" 2>/dev/null)"
printf '%s\n' "$after_gui" >"$work_dir/gui-after.log"
if grep -q "gui/$account_uid = {" <<<"$after_gui"; then
  services="$(grep -oE 'service count = [0-9]+' <<<"$after_gui" | head -1)"
  ok "gui/<uid> appears for agent-harbor once it holds a session" \
    "gui/$account_uid up${services:+, $services}"
else
  ko "gui/<uid> appears for agent-harbor once it holds a session" \
    "$(tr '\n' ' ' <<<"$after_gui")"
fi

# --- matrix item 2: a per-user LaunchAgent auto-starts and publishes a heartbeat

# The job is a RunAtLoad loop, so it reaches `state = running` on its own — but
# a session that has just come up is still starting hundreds of services, so
# poll instead of sampling once. Note the match must be anchored: a plain
# grep for "running" also matches "not running", which would turn this check
# into one that can never fail.
agent_state=""
for _ in $(seq 1 36); do
  agent_state="$(vm "sudo launchctl print gui/$account_uid/stage-b.heartbeat 2>&1 | grep -E '^[[:space:]]+state = ' | head -1" 2>/dev/null | tr -d '\r')"
  grep -q 'state = running' <<<"$agent_state" && break
  sleep 5
done
if grep -q 'state = running' <<<"$agent_state"; then
  ok "a per-user LaunchAgent auto-starts in that session" \
    "gui/$account_uid/stage-b.heartbeat$agent_state"
else
  ko "a per-user LaunchAgent auto-starts in that session" "state: ${agent_state:-absent}"
fi

# The heartbeat has to carry the session's own audit id, not just any uid: that
# is what distinguishes "started in the Aqua session" from "started somewhere".
session_asid="$(vm "echo 'show State:/Users/ConsoleUser' | scutil | awk '/kCGSSessionAuditIDKey/ {print \$3; exit}'" 2>/dev/null | tr -d '\r\n')"
heartbeat=""
for _ in $(seq 1 24); do
  heartbeat="$(vm 'sudo head -3 /var/tmp/stage-b/heartbeat.log 2>/dev/null' 2>/dev/null)"
  [[ -n "$heartbeat" ]] && break
  sleep 5
done
printf '%s\n' "$heartbeat" >"$work_dir/heartbeat.log"
if grep -q "uid=$account_uid" <<<"$heartbeat" &&
  [[ -n "$session_asid" ]] && grep -q "asid=$session_asid" <<<"$heartbeat"; then
  ok "the LaunchAgent heartbeat is published from that session" \
    "$(head -1 <<<"$heartbeat")"
else
  ko "the LaunchAgent heartbeat is published from that session" \
    "expected uid=$account_uid asid=$session_asid, got: $(tr '\n' ' ' <<<"${heartbeat:-<empty>}")"
fi

# --- matrix item 3: the fixture app, and NSAccessibility ---------------------

fixture_pid="$(vm "pgrep -f '/opt/ah-stage-b/Fixture.app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the fixture app runs in that session" "pid $fixture_pid"
else
  ko "the fixture app runs in that session" "no fixture process"
fi

# An app that has only just been launched answers AX queries with
# kAXErrorCannotComplete (-25204) until its UI is up, so retry rather than
# reading a cold start as "unreachable". The retry cannot mask a real failure:
# a genuinely unreachable app keeps returning -25204 and the loop still ends in
# the error branch.
ax_out=""
for _ in $(seq 1 12); do
  vm "sudo rm -f /var/tmp/stage-b/stage-b.ax.out /var/tmp/stage-b/stage-b.ax.err" >/dev/null 2>&1
  vm "sudo launchctl kickstart -k gui/$account_uid/stage-b.ax" >/dev/null 2>&1
  sleep 10
  ax_out="$(vm 'sudo cat /var/tmp/stage-b/stage-b.ax.out 2>/dev/null' 2>/dev/null)"
  grep -q 'AX-RESULT OK' <<<"$ax_out" && break
done
printf '%s\n' "$ax_out" >"$work_dir/accessibility.log"
if grep -q 'AX-RESULT OK' <<<"$ax_out" && grep -q 'AX-TRUSTED=1' <<<"$ax_out"; then
  ok "the fixture app is reachable through NSAccessibility" \
    "$(grep -oE 'AX-RESULT OK nodes=[0-9]+' <<<"$ax_out")"
else
  ko "the fixture app is reachable through NSAccessibility" \
    "$(tr '\n' ' ' <<<"$ax_out" | cut -c1-200); see ${work_dir#"$repo_root"/}/accessibility.log"
fi

golden_name="$(python3 -c '
import json, sys
print(json.load(open(sys.argv[1]))["tree"]["name"])' "$fixture_dir/golden-contract.json")"
# The golden contract also names the controls Appium would be asked to drive,
# so the tree is checked against them rather than merely being non-empty.
golden_controls="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
names = []
def walk(node):
    if node.get("name"):
        names.append(node["name"])
    for child in node.get("children", []):
        walk(child)
walk(doc["tree"])
print("\n".join(names))' "$fixture_dir/golden-contract.json")"
missing_controls=""
while IFS= read -r control; do
  [[ -z "$control" ]] && continue
  grep -qF "$control" <<<"$ax_out" || missing_controls+=" '$control'"
done <<<"$golden_controls"
if [[ -z "$missing_controls" ]] && grep -qF "AX-APP-TITLE=$golden_name" <<<"$ax_out"; then
  ok "the accessibility tree matches the fixture's golden contract" \
    "$golden_name, every contracted name present"
else
  ko "the accessibility tree matches the fixture's golden contract" \
    "missing:${missing_controls:-<none>}; title match: $(grep -c "AX-APP-TITLE=$golden_name" <<<"$ax_out")"
fi

# --- matrix item 4: screen capture ------------------------------------------

vm "sudo rm -f /var/tmp/stage-b/session.png /var/tmp/stage-b/stage-b.capture.out" >/dev/null 2>&1
vm "sudo launchctl kickstart -k gui/$account_uid/stage-b.capture" >/dev/null 2>&1
sleep 25
capture_out="$(vm 'sudo cat /var/tmp/stage-b/stage-b.capture.out 2>/dev/null' 2>/dev/null)"
capture_file="$(vm 'sudo /usr/bin/file /var/tmp/stage-b/session.png 2>&1' 2>/dev/null)"
capture_size="$(vm 'sudo stat -f %z /var/tmp/stage-b/session.png 2>/dev/null' 2>/dev/null | tr -d '\r\n')"
printf '%s\n%s\n' "$capture_out" "$capture_file" >"$work_dir/capture.log"
# A PNG header alone would also be produced by a zero-length frame, so the size
# floor is part of the assertion: a real desktop frame is tens of KB at least.
if grep -q 'SHOT-RESULT OK' <<<"$capture_out" &&
  grep -q 'PNG image data' <<<"$capture_file" &&
  [[ -n "$capture_size" ]] && ((capture_size > 10000)); then
  ok "screen capture produces a real image from that session" \
    "$(grep -oE 'SHOT-RESULT OK [0-9]+x[0-9]+' <<<"$capture_out"), ${capture_size} bytes"
else
  ko "screen capture produces a real image from that session" \
    "$(tr '\n' ' ' <<<"$capture_out"); $capture_file; see ${work_dir#"$repo_root"/}/capture.log"
fi

# The anti-vacuity control. Same binary, same signature, same grant, no session.
vm "sudo rm -f /var/tmp/stage-b/nosession.png /var/tmp/stage-b/nosession.out" >/dev/null 2>&1
vm 'sudo launchctl bootout system/stage-b.capture.nosession 2>/dev/null; sudo launchctl bootstrap system /Library/LaunchDaemons/stage-b.capture.nosession.plist 2>&1' >/dev/null 2>&1
vm "sudo launchctl kickstart -k system/stage-b.capture.nosession" >/dev/null 2>&1
sleep 45
nosession_out="$(vm 'sudo cat /var/tmp/stage-b/nosession.out 2>/dev/null' 2>/dev/null)"
nosession_png="$(vm 'sudo stat -f %z /var/tmp/stage-b/nosession.png 2>/dev/null || echo absent' 2>/dev/null | tr -d '\r\n')"
printf '%s\n' "$nosession_out" >"$work_dir/capture-nosession.log"
if ! grep -q 'SHOT-RESULT OK' <<<"$nosession_out" && [[ "$nosession_png" == absent ]]; then
  ok "screen capture fails without an Aqua session" \
    "$(tr -d '\n' <<<"${nosession_out:-<no output>}" | cut -c1-70), no file written"
else
  ko "screen capture fails without an Aqua session" \
    "the same signed binary succeeded outside a session, so the session is not the discriminator: $(tr '\n' ' ' <<<"$nosession_out")"
fi

# --- matrix item 6: persistence after the creating connection disconnects ----

before_beats="$(vm 'sudo wc -l < /var/tmp/stage-b/heartbeat.log 2>/dev/null' 2>/dev/null | tr -d ' \r\n')"
vm_disconnect
sleep 60
if ! vm_wait_for_ssh 300; then
  ko "the session persists after the creating connection disconnects" "guest unreachable after disconnect"
else
  after_gui2="$(vm "sudo launchctl print gui/$account_uid 2>&1 | head -1" 2>/dev/null)"
  after_beats="$(vm 'sudo wc -l < /var/tmp/stage-b/heartbeat.log 2>/dev/null' 2>/dev/null | tr -d ' \r\n')"
  # Both halves matter: the domain still exists, *and* the session kept doing
  # work while nothing was connected to it.
  if grep -q "gui/$account_uid = {" <<<"$after_gui2" &&
    [[ -n "$before_beats" && -n "$after_beats" ]] && ((after_beats > before_beats)); then
    ok "the session persists after the creating connection disconnects" \
      "gui/$account_uid still up; heartbeat advanced $before_beats -> $after_beats over 60s with no connection"
  else
    ko "the session persists after the creating connection disconnects" \
      "gui: $(tr '\n' ' ' <<<"$after_gui2"); heartbeat $before_beats -> $after_beats"
  fi
fi

# --- matrix item 5: RustDesk -------------------------------------------------

rustdesk_present="$(vm 'command -v rustdesk >/dev/null 2>&1 && echo yes || echo no; ls -d /Applications/RustDesk.app >/dev/null 2>&1 && echo app || echo no-app' 2>/dev/null | tr '\n' ' ')"
if grep -q 'no no-app' <<<"$rustdesk_present"; then
  ok "rustdesk is unavailable in the image" \
    "no binary, no app bundle — matrix item 5 stays blocked on Darwin packaging"
else
  ko "rustdesk is unavailable in the image" \
    "something named rustdesk is present ($rustdesk_present) — re-measure matrix item 5"
fi

results
