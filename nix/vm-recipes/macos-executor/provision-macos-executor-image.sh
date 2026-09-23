#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# In-guest provisioner for the M0.d managed macOS executor image.
#
# Runs INSIDE a disposable macOS guest, as an admin account with sudo. It is
# idempotent: re-running it converges the guest back onto image.json rather than
# duplicating anything.
#
# What it establishes, and why each step is here:
#
#   1. The dedicated `agent-harbor` account (Computer-Use.md "Agent Harbor
#      Account Setup"). Every isolated executor session is owned by it.
#   2. A stable code-signing identity and a signed `AgentHarbor.app` bundle.
#      Pre-granting is only meaningful against an identity that survives a
#      rebuild, and TCC keys its decision on the code-signing requirement, not
#      on a path or a bundle-ID string.
#   3. TCC rows for that identity, written directly into the system database.
#      This is the only non-MDM way to pre-grant, and it needs SIP off - see
#      README.md for exactly what that buys and what it does not.
#   4. Removal of the base image's blanket sshd grant, so the pre-grant is the
#      only thing that can produce a positive result.
#   5. Automation Mode without interactive authentication (an M3.a host
#      precondition).
#   6. A launchd job that runs `ah desktop doctor --json` as `agent-harbor`.
#      TCC attributes to the responsible process; an SSH child is attributed to
#      sshd, a launchd job is attributed to itself. Only the second shape can
#      observe a grant issued to the bundle identity.
#   7. The M0.c-selected session-creation method, recorded and staged but never
#      executed here - creating a session is Stage B, not image definition.
#
# It never calls a session-creation or session-switch entry point.
#
# Usage (inside the guest):
#   provision-macos-executor-image.sh --ah-binary /tmp/ah \
#       --image-json /tmp/image.json --admin-password admin \
#       [--helper-source /tmp/macos_skylight_session_roundtrip_vmonly.c]

set -euo pipefail

ah_binary=""
image_json=""
admin_password=""
helper_source=""

die() {
  echo "provision: $*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --ah-binary)
    ah_binary="${2:?}"
    shift 2
    ;;
  --image-json)
    image_json="${2:?}"
    shift 2
    ;;
  --admin-password)
    admin_password="${2:?}"
    shift 2
    ;;
  --helper-source)
    helper_source="${2:?}"
    shift 2
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

[[ -n "$ah_binary" ]] || die "--ah-binary is required"
[[ -n "$image_json" ]] || die "--image-json is required"
[[ -n "$admin_password" ]] || die "--admin-password is required"
[[ -f "$ah_binary" ]] || die "no such ah binary: $ah_binary"
[[ -f "$image_json" ]] || die "no such image definition: $image_json"

[[ "$(uname -s)" == "Darwin" ]] || die "this provisioner only runs on macOS"
[[ "$(uname -m)" == "arm64" ]] || die "this provisioner only runs on arm64"

# --- Refuse to provision a host that is not disposable -----------------------
#
# Everything below rewrites the system TCC database and the machine-wide
# Automation Mode policy. On a workstation that is destructive and, for TCC,
# effectively irreversible. SIP being off is the marker of a guest built for
# this; a workstation with SIP off additionally has to opt in explicitly.
if csrutil status 2>/dev/null | grep -qi 'enabled'; then
  die "System Integrity Protection is enabled; TCC pre-granting is impossible here (see README.md)"
fi
if [[ "${AH_MACOS_EXECUTOR_PROVISION_I_UNDERSTAND:-}" != "1" ]]; then
  die "refusing to run without AH_MACOS_EXECUTOR_PROVISION_I_UNDERSTAND=1 (this rewrites the system TCC database)"
fi

jq_get() {
  /usr/bin/python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc if not isinstance(doc, (list, dict)) else json.dumps(doc))
' "$image_json" "$1"
}

account_name="$(jq_get account.name)"
account_full="$(jq_get account.fullName)"
account_home="$(jq_get account.home)"
bundle_path="$(jq_get bundle.path)"
bundle_id="$(jq_get bundle.identifier)"
bundle_exec="$(jq_get bundle.executable)"
signing_identity="$(jq_get bundle.signingIdentity)"
keychain="$(jq_get bundle.keychain)"
keychain_password="$(jq_get bundle.keychainPassword)"
tcc_db="$(jq_get tcc.systemDatabase)"
automation_tool="$(jq_get automationMode.tool)"
automation_cmd="$(jq_get automationMode.command)"
doctor_label="$(jq_get doctorJob.label)"
doctor_plist="$(jq_get doctorJob.plist)"
doctor_stdout="$(jq_get doctorJob.stdout)"
doctor_stderr="$(jq_get doctorJob.stderr)"
session_dir="$(jq_get sessionCreation.installedAt)"
manifest_path="$(jq_get manifestPath)"
# The image-family identity the manifest is stamped with, and that
# `macos_isolated::active()` gates macOS isolated mode on. Read from the same
# `image.json` that defines everything else here so the two cannot drift.
image_id="$(jq_get id)"
image_schema_version="$(jq_get schemaVersion)"
log_dir="$(dirname "$doctor_stdout")"

step() { echo "==> $*"; }

# --- 1. The dedicated executor account --------------------------------------

step "account: $account_name"
if dscl . -read "/Users/$account_name" >/dev/null 2>&1; then
  echo "    already present"
else
  sudo sysadminctl -addUser "$account_name" -fullName "$account_full" \
    -password "$account_name" -home "$account_home" 2>&1 | sed 's/^/    /'
fi
account_uid="$(dscl . -read "/Users/$account_name" UniqueID | awk '{print $2}')"
[[ -n "$account_uid" ]] || die "could not create $account_name"
echo "    uid=$account_uid"

sudo mkdir -p "$log_dir"
sudo chown "$account_name:staff" "$log_dir"
sudo chmod 755 "$log_dir"

# --- 2. A stable code-signing identity --------------------------------------
#
# Self-signed, generated in the guest, kept in a dedicated keychain. This is
# deliberately NOT an Apple Developer identity: the point of the exercise is a
# code-signing requirement that TCC can pin and that the image build can
# reproduce without secrets. See README.md, "What 'signed bundle identity'
# means here".

step "code-signing identity: $signing_identity"
if sudo security find-identity -v -p codesigning "$keychain" 2>/dev/null | grep -qF "$signing_identity"; then
  echo "    already present"
else
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$work/key.pem" -out "$work/cert.pem" -days 3650 \
    -subj "/CN=$signing_identity" \
    -addext "basicConstraints=critical,CA:false" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=critical,codeSigning" 2>/dev/null
  openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" \
    -out "$work/id.p12" -passout "pass:$keychain_password" -name "$signing_identity" 2>/dev/null
  sudo security delete-keychain "$keychain" 2>/dev/null || true
  sudo security create-keychain -p "$keychain_password" "$keychain"
  sudo security set-keychain-settings "$keychain"
  sudo security unlock-keychain -p "$keychain_password" "$keychain"
  sudo security import "$work/id.p12" -k "$keychain" -P "$keychain_password" -T /usr/bin/codesign -A >/dev/null
  sudo security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k "$keychain_password" "$keychain" >/dev/null 2>&1 || true
  sudo security add-trusted-cert -d -r trustRoot -p codeSign -k "$keychain" "$work/cert.pem" >/dev/null 2>&1 || true
  echo "    created"
fi
# codesign resolves -s against the caller's keychain search list, and root's
# search list does not contain a keychain merely because the file exists.
sudo security list-keychains -d user -s "$keychain" /Library/Keychains/System.keychain >/dev/null
sudo security unlock-keychain -p "$keychain_password" "$keychain"

# --- 3. The signed Agent Harbor bundle ---------------------------------------

step "bundle: $bundle_path ($bundle_id)"
sudo rm -rf "$bundle_path"
sudo mkdir -p "$bundle_path/Contents/MacOS" "$bundle_path/Contents/Resources"
sudo cp "$ah_binary" "$bundle_path/$bundle_exec"
sudo chmod 755 "$bundle_path/$bundle_exec"
sudo tee "$bundle_path/Contents/Info.plist" >/dev/null <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleName</key><string>AgentHarbor</string>
  <key>CFBundleExecutable</key><string>$(basename "$bundle_exec")</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.0.0</string>
  <key>CFBundleVersion</key><string>0</string>
  <key>LSBackgroundOnly</key><true/>
  <key>NSAccessibilityUsageDescription</key><string>Agent Harbor desktop automation</string>
</dict>
</plist>
PLIST
sudo codesign --force --sign "$signing_identity" --keychain "$keychain" \
  --identifier "$bundle_id" --timestamp=none "$bundle_path" 2>&1 | sed 's/^/    /'

designated_requirement="$(codesign -d -r- "$bundle_path" 2>/dev/null | sed -n 's/^designated => //p')"
[[ -n "$designated_requirement" ]] || die "could not read the bundle's designated requirement"
echo "    designated => $designated_requirement"

# --- 4. Pre-granted TCC rows for that identity -------------------------------

step "TCC grants in $tcc_db"
csreq_bin="$(mktemp)"
csreq -r="$designated_requirement" -b "$csreq_bin"
csreq_hex="$(xxd -p "$csreq_bin" | tr -d '\n')"
rm -f "$csreq_bin"
[[ -n "$csreq_hex" ]] || die "csreq produced an empty requirement blob"

client_type="$(jq_get tcc.clientType)"
auth_value="$(jq_get tcc.authValue)"
auth_reason="$(jq_get tcc.authReason)"
auth_version="$(jq_get tcc.authVersion)"
services="$(/usr/bin/python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(row["service"] for row in doc["tcc"]["grantedServices"]))
' "$image_json")"

while IFS= read -r service; do
  [[ -n "$service" ]] || continue
  sudo sqlite3 "$tcc_db" "INSERT OR REPLACE INTO access
    (service, client, client_type, auth_value, auth_reason, auth_version, csreq,
     flags, last_modified, boot_uuid, last_reminded,
     indirect_object_identifier_type, indirect_object_identifier)
    VALUES ('$service', '$bundle_id', $client_type, $auth_value, $auth_reason,
            $auth_version, X'$csreq_hex', 0,
            CAST(strftime('%s','now') AS INTEGER), 'UNUSED',
            CAST(strftime('%s','now') AS INTEGER), 0, 'UNUSED');"
  echo "    granted $service"
done <<<"$services"

# --- 5. Revoke the base image's blanket SSH grant ----------------------------
#
# Without this, every process launched over SSH inherits Accessibility from
# sshd by responsible-process attribution, a positive doctor result says
# nothing about the Agent Harbor identity, and anything that can SSH in can
# drive the desktop.

step "revoking blanket grants"
revoked="$(/usr/bin/python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(row["client"] for row in doc["tcc"]["revokedBlanketGrants"]))
' "$image_json")"
while IFS= read -r client; do
  [[ -n "$client" ]] || continue
  sudo sqlite3 "$tcc_db" "DELETE FROM access WHERE client = '$client';"
  for home in /Users/*; do
    user_db="$home/Library/Application Support/com.apple.TCC/TCC.db"
    [[ -f "$user_db" ]] || continue
    sudo sqlite3 "$user_db" "DELETE FROM access WHERE client = '$client';" 2>/dev/null || true
  done
  echo "    revoked $client"
done <<<"$revoked"

# tccd caches the database in memory; without this the rows above are invisible
# until something else restarts it.
sudo killall tccd 2>/dev/null || true
killall tccd 2>/dev/null || true
sleep 2

# --- 6. Automation Mode without interactive authentication -------------------
#
# M3.a host precondition. automationmodetool runs its own
# AuthorizationCopyRights for system.privilege.admin; under sudo that resolves
# to root, whose password is unset on this image, and the prompt can never be
# answered. Running it as the unprivileged admin account and feeding that
# account's password on stdin is the path that works headlessly.

step "automation mode"
printf '%s\n' "$admin_password" | "$automation_tool" "$automation_cmd" 2>&1 | sed 's/^/    /'
automation_status="$("$automation_tool" </dev/null 2>&1 || true)"
echo "$automation_status" | sed 's/^/    /'
grep -q 'DOES NOT REQUIRE user authentication' <<<"$automation_status" ||
  die "automation mode still requires interactive authentication"

# --- 7. The doctor job ------------------------------------------------------

step "launchd job: $doctor_label"
sudo tee "$doctor_plist" >/dev/null <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$doctor_label</string>
  <key>UserName</key><string>$account_name</string>
  <key>ProgramArguments</key>
  <array>
    <string>$bundle_path/$bundle_exec</string>
    <string>desktop</string>
    <string>doctor</string>
    <string>--json</string>
  </array>
  <key>RunAtLoad</key><false/>
  <key>StandardOutPath</key><string>$doctor_stdout</string>
  <key>StandardErrorPath</key><string>$doctor_stderr</string>
</dict>
</plist>
PLIST
sudo chown root:wheel "$doctor_plist"
sudo chmod 644 "$doctor_plist"
sudo launchctl bootout "system/$doctor_label" 2>/dev/null || true
sudo launchctl bootstrap system "$doctor_plist"
# launchd creates StandardOutPath/StandardErrorPath as root, and a job running
# as another user then cannot open them — which surfaces only as EX_CONFIG (78)
# with no message anywhere. Hand both files to the account up front.
sudo touch "$doctor_stdout" "$doctor_stderr"
sudo chown "$account_name:staff" "$doctor_stdout" "$doctor_stderr"
sudo chmod 644 "$doctor_stdout" "$doctor_stderr"
echo "    bootstrapped"

# A companion runner so callers do not have to know the launchd choreography -
# and, more to the point, so nobody is tempted to run doctor as an SSH child
# and read sshd's attribution instead of the bundle's.
sudo tee /usr/local/bin/ah-executor-doctor >/dev/null <<RUNNER
#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run \`ah desktop doctor --json\` through the launchd job so TCC attributes the
# call to the Agent Harbor bundle identity, and print the JSON on stdout.
set -eu
sudo truncate -s 0 "$doctor_stdout" 2>/dev/null || true
sudo truncate -s 0 "$doctor_stderr" 2>/dev/null || true
sudo launchctl kickstart -k "system/$doctor_label"
i=0
while [ \$i -lt 60 ]; do
  if [ -s "$doctor_stdout" ] && /usr/bin/python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$doctor_stdout" 2>/dev/null; then
    cat "$doctor_stdout"
    exit 0
  fi
  i=\$((i + 1))
  sleep 1
done
echo "ah-executor-doctor: $doctor_label produced no JSON within 60s" >&2
cat "$doctor_stderr" >&2 2>/dev/null || true
exit 1
RUNNER
sudo chmod 755 /usr/local/bin/ah-executor-doctor

# --- 8. The M0.c session-creation method, staged but not executed ------------

step "session-creation method"
sudo mkdir -p "$session_dir"
/usr/bin/python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print(json.dumps(doc["sessionCreation"], indent=2))
' "$image_json" | sudo tee "$session_dir/session-creation.json" >/dev/null
if [[ -n "$helper_source" && -f "$helper_source" ]]; then
  sudo cp "$helper_source" "$session_dir/$(basename "$helper_source")"
  echo "    staged $(basename "$helper_source")"
fi
echo "    recorded $session_dir/session-creation.json (not executed - Stage B)"

# --- 9. The long-lived isolated Aqua session (M3.c) ---------------------------
#
# M0.d staged the session-creation method but deliberately created no session.
# M3.c needs one that is *long-lived* and is a property of the image rather than
# of whatever a test happened to configure, and M0.c Stage B established that
# console auto-login for the executor account is the only mechanism that gives
# an account a working Aqua session headlessly on macOS 26.5.
#
# Both halves of auto-login must move together. `autoLoginUser` names the
# account and /etc/kcpassword holds its obfuscated password; setting the name
# while leaving another account's password behind makes loginwindow attempt the
# login, fail, and sit at the login screen forever - which looks exactly like a
# guest that never finished booting.

step "isolated session: console auto-login for $account_name"
auto_login_user="$(jq_get isolatedSession.autoLoginUser)"
kcpassword_path="$(jq_get isolatedSession.kcpasswordPath)"
loginwindow_prefs="$(jq_get isolatedSession.loginwindowPreferences)"
dispatch_dir="$(jq_get isolatedSession.dispatchDirectory)"
isolated_runner="$(jq_get isolatedSession.runner)"
isolated_mechanism="$(jq_get isolatedSession.mechanism)"

[[ "$auto_login_user" == "$account_name" ]] ||
  die "isolatedSession.autoLoginUser ($auto_login_user) must be the executor account ($account_name)"

# What this step *does* is console auto-login, and the manifest below publishes
# the mechanism as the clause `ah` gates isolated mode on. If image.json ever
# claims a different one, the manifest would assert something this script has
# not established - so stop here rather than stamp it.
[[ "$isolated_mechanism" == "console-auto-login" ]] ||
  die "isolatedSession.mechanism ($isolated_mechanism) is not the console-auto-login this step establishes"

# The account's password is its own name (set in step 1), so the obfuscation
# below encodes exactly that.
sudo /usr/bin/python3 -c '
import sys
# Apple`s fixed XOR key for /etc/kcpassword, padded to a multiple of 12 bytes.
key = bytes([0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F])
pw = sys.argv[1].encode()
buf = pw + b"\x00" * (12 - (len(pw) % 12))
open(sys.argv[2], "wb").write(bytes(b ^ key[i % len(key)] for i, b in enumerate(buf)))
' "$account_name" "$kcpassword_path"
sudo chmod 600 "$kcpassword_path"
sudo defaults write "$loginwindow_prefs" autoLoginUser "$auto_login_user"
echo "    autoLoginUser=$auto_login_user (takes effect on the next boot)"

# A session with Setup Assistant in it is not a usable session.
#
# The first console login of a freshly created account starts Setup Assistant,
# and on this image it takes the display: while it is up, an application the
# executor launches has a `gui/<uid>` job, a menu bar, and an AX-reachable
# application element -- but its window never gets an accessibility presence.
# `AXWindows` reports `count = 1` whose single element answers `AXRole =
# AXApplication` with no position or size, so the golden-contract controls are
# absent from the tree and every read looks like an empty app.
#
# Killing it is not an option either: Setup Assistant is part of the login, and
# `pkill` on it logs the session out (measured: kCGSessionIsLoggingOutKey turns
# TRUE and gui/<uid> disappears). It has to be suppressed *before* the first
# login instead, which is what these keys do.
step "suppressing Setup Assistant for $account_name"
setup_prefs="$account_home/Library/Preferences/com.apple.SetupAssistant.plist"
admin_setup_prefs="/Users/$(whoami)/Library/Preferences/com.apple.SetupAssistant.plist"
sudo mkdir -p "$account_home/Library/Preferences"

# The gate is *not* the `DidSee*` keys, which is the obvious guess and the wrong
# one: measured on this image, the admin account -- for which MiniBuddy does not
# run -- has `DidSeeAppStore`, `DidSeeSyncSetup`, `DidSeeTouchIDSetup` and four
# others still 0, while an executor account with thirty-two of them set to TRUE
# still got MiniBuddy. What the admin has and a fresh account does not is the
# `InitialAccount*`, `LastSeen*` and `MiniBuddy*` bookkeeping that Setup
# Assistant writes when it finishes.
#
# So rather than guessing at that bookkeeping key by key, the image copies it
# from an account that has demonstrably been through setup: the base image's own
# admin. That is exact by construction and does not drift when Apple adds a
# pane.
if [[ -f "$admin_setup_prefs" ]]; then
  sudo cp "$admin_setup_prefs" "$setup_prefs"
  echo "    seeded from $admin_setup_prefs"
else
  echo "    WARNING: $admin_setup_prefs is missing; MiniBuddy may hold the session" >&2
fi
sudo chown "$account_name:staff" "$setup_prefs"
sudo chmod 600 "$setup_prefs"
# This account is not the Mac's initial account, whatever the seed says, and
# there is no setup left to resume.
sudo -u "$account_name" defaults write "$setup_prefs" InitialAccountOnMac -bool FALSE
sudo -u "$account_name" defaults write "$setup_prefs" MiniBuddyShouldLaunchToResumeSetup -bool FALSE
sudo -u "$account_name" defaults write "$setup_prefs" MiniBuddyLaunchReason -int 0
sudo -u "$account_name" defaults write "$setup_prefs" LastSeenBuddyBuildVersion -string "$(sw_vers -buildVersion)"
sudo -u "$account_name" defaults write "$setup_prefs" LastSeenCloudProductVersion -string "$(sw_vers -productVersion)"
echo "    $setup_prefs"

# Where dispatched jobs put their plists and captured output. Sticky-writable so
# the dispatching leg (root, or the admin account over SSH) and the in-session
# leg (the executor account) can both use it without one owning the other's
# files.
sudo mkdir -p "$dispatch_dir"
sudo chmod 1777 "$dispatch_dir"

# A companion runner, for the same reason ah-executor-doctor exists: so nobody
# has to remember which environment variable selects the isolated backend, and
# so the dispatch runs with enough privilege to bootstrap into another user's
# GUI domain.
sudo tee "$isolated_runner" >/dev/null <<RUNNER
#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run an \`ah desktop\` verb against this image's long-lived isolated Aqua
# session. The verb itself executes as a LaunchAgent inside gui/$account_uid, so
# TCC attributes it to the signed bundle identity rather than to sshd.
set -eu
exec sudo env AH_DESKTOP_SESSION_BACKEND=macos-isolated \\
  AH_MACOS_ISOLATED_MANIFEST="$manifest_path" \\
  "$bundle_path/$bundle_exec" "\$@"
RUNNER
sudo chmod 755 "$isolated_runner"
echo "    runner $isolated_runner"

# --- 10. The provisioned-state manifest --------------------------------------

step "manifest: $manifest_path"
cdhash="$(codesign -dv --verbose=4 "$bundle_path" 2>&1 | sed -n 's/^CDHash=//p')"
# Every value is passed through argv rather than interpolated into the source:
# the designated requirement itself contains double quotes and would otherwise
# terminate whatever literal it was embedded in.
/usr/bin/python3 -c '
import json, subprocess, sys, time
(name, uid, path, executable, identifier, requirement, cdhash, auto_login,
 dispatch_dir, runner, image_id, schema_version, mechanism) = sys.argv[1:14]
print(json.dumps({
    # The image-family identity. `macos_isolated::active()` refuses to engage
    # macOS isolated mode unless it finds this block, with this id, a schema
    # version it understands, and the console-auto-login mechanism below --
    # because a macOS host admits exactly one Aqua session, so anywhere but on
    # this image family the "isolated" session belongs to whoever is at the
    # keyboard. Note: no apostrophes in this block. It is a single-quoted shell
    # string, and one would end it.
    "image": {"id": image_id, "schemaVersion": int(schema_version)},
    "provisionedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "productVersion": subprocess.run(["sw_vers", "-productVersion"], capture_output=True, text=True).stdout.strip(),
    "buildVersion": subprocess.run(["sw_vers", "-buildVersion"], capture_output=True, text=True).stdout.strip(),
    "account": {"name": name, "uid": uid},
    "bundle": {
        "path": path,
        # Recorded explicitly so the routing code never has to assume the
        # layout inside the bundle: this is the exact argv[0] a dispatched
        # LaunchAgent must run for TCC to see the signed identity.
        "executable": executable,
        "identifier": identifier,
        "designatedRequirement": requirement,
        "cdhash": cdhash,
    },
    "isolatedSession": {
        # Not a literal: this is a gated clause, and it must say what step 9
        # actually established. Step 9 refuses to run if image.json names any
        # other mechanism, so passing it through here cannot launder a claim.
        "mechanism": mechanism,
        "autoLoginUser": auto_login,
        "guiDomain": "gui/" + uid,
        "dispatchDirectory": dispatch_dir,
        "runner": runner,
    },
}, indent=2))
' "$account_name" "$account_uid" "$bundle_path" "$bundle_exec" "$bundle_id" "$designated_requirement" \
  "$cdhash" "$auto_login_user" "$dispatch_dir" "$isolated_runner" \
  "$image_id" "$image_schema_version" "$isolated_mechanism" |
  sudo tee "$manifest_path" >/dev/null
sudo chmod 644 "$manifest_path"

echo ""
echo "provisioned. Verify with: /usr/local/bin/ah-executor-doctor"
