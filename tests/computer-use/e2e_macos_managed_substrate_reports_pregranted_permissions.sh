#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M0.d — the managed macOS executor image reports pre-granted permissions for
# the signed Agent Harbor bundle identity.
#
# The test has two halves, and they fail for different reasons.
#
#   1. *Definition integrity* — runs everywhere, including Linux CI. The image
#      is defined by nix/vm-recipes/macos-executor/image.json; the provisioner
#      and the builder are supposed to implement exactly that. This half asserts
#      they still do: the base is pinned by digest, the account is the dedicated
#      `agent-harbor` one, the session-creation method is M0.c's off-console
#      call and none of the console-taking entry points appear, the grants the
#      provisioner writes are exactly the ones the definition lists, and the
#      features the definition expects are features `ah desktop doctor` can
#      actually emit. Drift in any of those makes the image silently stop being
#      the thing the milestone describes.
#
#   2. *The real image* — runs when a provisioned image is reachable. It calls
#      the real `ah desktop doctor --json` inside the image, through the launchd
#      job, and asserts the permission set.
#
# The second half carries its own anti-vacuity guard, and it is the important
# assertion in this file. The tart base image ships a blanket Accessibility
# grant for /usr/libexec/sshd-keygen-wrapper with a NULL code requirement, so
# *every* process launched over SSH inherits Accessibility by
# responsible-process attribution. On an unprovisioned guest `ah desktop doctor`
# therefore prints `"state": "supported"` with no Agent Harbor grant anywhere —
# a result that looks exactly like success and means nothing. This test
# separates the two: it requires the blanket grant to be gone, requires the same
# binary run as an ordinary SSH child to be *denied*, and only then accepts the
# launchd-spawned run being granted. A pass is therefore only possible when the
# grant is genuinely bound to the signed bundle identity.
#
# Live-half configuration:
#   AH_MACOS_EXECUTOR_VM        tart VM name (IP resolved with `tart ip`)
#   AH_MACOS_EXECUTOR_SSH_HOST  host/IP, as an alternative to the VM name
#   AH_MACOS_EXECUTOR_SSH_USER  admin account (default: image.json base.adminUser)
#   AH_MACOS_EXECUTOR_SSH_PASSWORD  its password (default: same as the user name)
#
# Build an image to run the live half against with:
#   nix/vm-recipes/macos-executor/build-macos-executor-image.sh --ah-binary <ah>
#
# Run inside the Nix dev shell (just computer-use-macos-managed-executor-image).

set -euo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"
provisioner="$recipe_dir/provision-macos-executor-image.sh"
builder="$recipe_dir/build-macos-executor-image.sh"
doctor_source="$repo_root/crates/ah-cli/src/use_cmd/desktop/doctor.rs"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up, like the other computer-use tests: the FAIL
# messages point into here and have to outlive the run.
work_dir="$(mktemp -d "$log_dir/macos-executor-image-XXXXXX")"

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
  if ((fail > 0)); then
    exit 1
  fi
  exit 0
}

json_get() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc if not isinstance(doc, (list, dict)) else json.dumps(doc))
' "$image_json" "$1"
}

echo "=== M0.d managed macOS executor image ==="
echo ""
echo "--- image definition ---"

# --- 1. The definition exists ----------------------------------------------

missing=""
for file in "$image_json" "$provisioner" "$builder"; do
  [[ -f "$file" ]] || missing+=" ${file#"$repo_root"/}"
done
if [[ -z "$missing" ]]; then
  ok "the recipe holds a definition, a provisioner and a builder" \
    "${recipe_dir#"$repo_root"/}"
else
  ko "the recipe holds a definition, a provisioner and a builder" "missing:$missing"
  results
fi

if ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$image_json" 2>"$work_dir/json.err"; then
  ko "the image definition parses" "$(cat "$work_dir/json.err")"
  results
fi

# --- 2. The base is pinned --------------------------------------------------
#
# An image whose base floats is not an image. The digest is what lets a later
# run say "the grants drifted" rather than "the base moved under us".

base_image="$(json_get base.image)"
base_digest="$(json_get base.digest)"
if [[ "$base_digest" == sha256:* && ${#base_digest} -eq 71 ]]; then
  ok "the base image is pinned by digest" "$base_image"
else
  ko "the base image is pinned by digest" "digest='$base_digest'"
fi

# --- 3. The dedicated account ----------------------------------------------

account_name="$(json_get account.name)"
if [[ "$account_name" == "agent-harbor" ]]; then
  ok "the image defines the dedicated agent-harbor account"
else
  ko "the image defines the dedicated agent-harbor account" "account.name='$account_name'"
fi

# --- 4. The session-creation method M0.c selected ---------------------------

create_call="$(json_get sessionCreation.create)"
visibility="$(json_get sessionCreation.visibility)"
release_call="$(json_get sessionCreation.release)"
if [[ "$create_call" == *SLSCreateLoginSessionWithDataAndVisibility* ]] &&
  [[ "$visibility" == "0" ]] &&
  [[ "$release_call" == *SLSReleaseSession* ]]; then
  ok "the image records M0.c's off-console session-creation method" \
    "visibility=$visibility"
else
  ko "the image records M0.c's off-console session-creation method" \
    "create='$create_call' visibility='$visibility' release='$release_call'"
fi

# --- 5. Nothing takes the console -------------------------------------------
#
# visibility bit 0 is `foreground`, and a session created with it takes the
# console and cannot be released again (M0.c Stage A part 3). The one-argument
# SLSCreateLoginSession hardcodes that bit, so its mere presence in the
# provisioner would be a defect.

forbidden="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(doc["sessionCreation"]["forbiddenEntryPoints"]))
' "$image_json")"
leaked=""
while IFS= read -r symbol; do
  [[ -n "$symbol" ]] || continue
  grep -qF "$symbol" "$provisioner" && leaked+=" $symbol"
done <<<"$forbidden"
if [[ -z "$leaked" ]]; then
  ok "the provisioner calls no console-taking session entry point" \
    "$(wc -l <<<"$forbidden" | tr -d ' ') symbols checked"
else
  ko "the provisioner calls no console-taking session entry point" "found:$leaked"
fi

# --- 6. The grants the provisioner writes are the grants the image declares --
#
# Asserted structurally rather than by reading the script's prose: the
# provisioner derives its service list from image.json, so the property to hold
# is that it reads the list from there and writes it into the system database.

if grep -q 'grantedServices' "$provisioner" &&
  grep -q 'INSERT OR REPLACE INTO access' "$provisioner"; then
  ok "the provisioner writes the definition's grant list into the TCC database" \
    "$(json_get tcc.systemDatabase)"
else
  ko "the provisioner writes the definition's grant list into the TCC database" \
    "provisioner does not derive its services from image.json"
fi

granted_services="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(row["service"] for row in doc["tcc"]["grantedServices"]))
' "$image_json")"
if grep -q '^kTCCServiceAccessibility$' <<<"$granted_services"; then
  ok "Accessibility is among the pre-granted services" \
    "$(wc -l <<<"$granted_services" | tr -d ' ') services"
else
  ko "Accessibility is among the pre-granted services" "$(tr '\n' ' ' <<<"$granted_services")"
fi

# --- 7. The blanket SSH grant is revoked ------------------------------------

if grep -q 'revokedBlanketGrants' "$provisioner" &&
  grep -q 'sshd-keygen-wrapper' "$image_json"; then
  ok "the image revokes the base image's blanket sshd Accessibility grant"
else
  ko "the image revokes the base image's blanket sshd Accessibility grant" \
    "without this, every SSH child inherits Accessibility and a doctor pass proves nothing"
fi

# --- 8. Doctor runs through launchd, not through sshd -----------------------

if grep -q 'launchctl kickstart' "$provisioner" &&
  [[ "$(json_get doctorJob.runsAs)" == "$account_name" ]]; then
  ok "doctor is invoked through a launchd job owned by $account_name" \
    "$(json_get doctorJob.label)"
else
  ko "doctor is invoked through a launchd job owned by $account_name" \
    "TCC attributes an SSH child to sshd, so the bundle identity would never be consulted"
fi

# --- 9. The builder refuses other fleets' VM names --------------------------

if grep -q 'forbidden_prefixes' "$builder" && grep -q 'repro-vm-' "$builder"; then
  ok "the builder refuses reserved VM-name prefixes"
else
  ko "the builder refuses reserved VM-name prefixes" \
    "a build must not be able to land on another fleet's running VM"
fi

# --- 10. The expected features are features doctor can actually emit --------
#
# The definition's expectation list is only useful if it is written in doctor's
# vocabulary. A renamed feature key would otherwise turn the live half into an
# assertion about a string nothing produces.

expected_features="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(doc["expectedDoctor"]["supportedFeatures"]))
' "$image_json")"
if [[ -f "$doctor_source" ]]; then
  unknown=""
  while IFS= read -r feature; do
    [[ -n "$feature" ]] || continue
    grep -qF "\"$feature\"" "$doctor_source" || unknown+=" $feature"
  done <<<"$expected_features"
  if [[ -z "$unknown" ]]; then
    ok "every expected feature is one the macOS doctor emits" \
      "$(wc -l <<<"$expected_features" | tr -d ' ') features"
  else
    ko "every expected feature is one the macOS doctor emits" "unknown:$unknown"
  fi
else
  ko "every expected feature is one the macOS doctor emits" "missing $doctor_source"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the agent-harbor account exists in the image"
  "the bundle is signed with the pinned identity"
  "every declared service is granted to the bundle identity"
  "no blanket sshd grant survives in the image"
  "Automation Mode needs no interactive authentication"
  "an ordinary SSH child is denied Accessibility"
  "doctor returns JSON from inside the image"
  "the signed bundle identity is reported as granted"
  "every expected feature is supported"
)

live_skip() {
  for check in "${live_checks[@]}"; do
    skipped "$check" "$1"
  done
  results
}

if [[ "$(uname -s)" != "Darwin" ]]; then
  live_skip "not macOS"
fi

vm_name="${AH_MACOS_EXECUTOR_VM:-}"
ssh_host="${AH_MACOS_EXECUTOR_SSH_HOST:-}"
if [[ -z "$ssh_host" && -n "$vm_name" ]]; then
  command -v tart >/dev/null || live_skip "tart is not installed"
  ssh_host="$(tart ip "$vm_name" --wait 120 2>/dev/null || true)"
  [[ -n "$ssh_host" ]] || live_skip "tart VM '$vm_name' is not running"
fi
if [[ -z "$ssh_host" ]]; then
  live_skip "set AH_MACOS_EXECUTOR_VM or AH_MACOS_EXECUTOR_SSH_HOST to a provisioned image"
fi
command -v sshpass >/dev/null || live_skip "sshpass is not installed"

ssh_user="${AH_MACOS_EXECUTOR_SSH_USER:-$(json_get base.adminUser)}"
ssh_password="${AH_MACOS_EXECUTOR_SSH_PASSWORD:-$ssh_user}"

# A throwaway known-hosts file: a disposable guest's host key must never be
# written into the developer's ~/.ssh/known_hosts.
known_hosts="$work_dir/known_hosts"
: >"$known_hosts"

vm() {
  sshpass -p "$ssh_password" ssh \
    -o "UserKnownHostsFile=$known_hosts" \
    -o StrictHostKeyChecking=no \
    -o IdentityAgent=none \
    -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password \
    -o LogLevel=ERROR \
    -o ConnectTimeout=20 \
    "$ssh_user@$ssh_host" "$@"
}

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do
    skipped "$check" "image unreachable"
  done
  results
fi

# --- account ----------------------------------------------------------------

account_uid="$(vm "dscl . -read /Users/$account_name UniqueID 2>/dev/null | awk '{print \$2}'" || true)"
if [[ -n "$account_uid" ]]; then
  ok "the agent-harbor account exists in the image" "uid=$account_uid"
else
  ko "the agent-harbor account exists in the image" "dscl found no /Users/$account_name"
fi

# --- signature --------------------------------------------------------------

#
# Two properties, and the second is the one with teeth. The requirement has to
# have the shape the definition pins (right bundle identifier, pinned to a leaf
# certificate rather than to nothing), *and* it has to be the exact requirement
# this image was provisioned with — which the provisioner recorded in its
# manifest. Checking only the shape would accept a bundle re-signed by any other
# certificate under the same identifier, which is precisely the substitution the
# grant is supposed to reject.

bundle_path="$(json_get bundle.path)"
bundle_id="$(json_get bundle.identifier)"
dr_prefix="$(json_get bundle.designatedRequirementPrefix)"
manifest_path="$(json_get manifestPath)"
designated="$(vm "codesign -d -r- '$bundle_path' 2>/dev/null | sed -n 's/^designated => //p'" || true)"
provisioned_dr="$(vm "sudo /usr/bin/python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[\"bundle\"][\"designatedRequirement\"])' '$manifest_path' 2>/dev/null" || true)"
if [[ "$designated" != "$dr_prefix"* ]]; then
  ko "the bundle is signed with the pinned identity" "designated='$designated'"
elif [[ -z "$provisioned_dr" ]]; then
  ko "the bundle is signed with the pinned identity" \
    "$manifest_path records no designated requirement to compare against"
elif [[ "$designated" != "$provisioned_dr" ]]; then
  ko "the bundle is signed with the pinned identity" \
    "re-signed since provisioning: now '$designated', manifest says '$provisioned_dr'"
else
  ok "the bundle is signed with the pinned identity" "$designated"
fi

# --- grants -----------------------------------------------------------------

tcc_db="$(json_get tcc.systemDatabase)"
rows="$(vm "sudo sqlite3 '$tcc_db' \"select service || ':' || coalesce(auth_value,-1) || ':' || coalesce(length(csreq),0) from access where client = '$bundle_id';\"" || true)"
printf '%s\n' "$rows" >"$work_dir/tcc-rows.txt"
ungranted=""
while IFS= read -r service; do
  [[ -n "$service" ]] || continue
  row="$(grep "^$service:" "$work_dir/tcc-rows.txt" || true)"
  if [[ -z "$row" ]]; then
    ungranted+=" $service(absent)"
  elif [[ "${row#*:}" != 2:* ]]; then
    ungranted+=" $service(auth_value=${row#*:})"
  elif [[ "$row" == *:0 ]]; then
    # A NULL csreq is an allow row that any binary answering to the same name
    # satisfies. The grant has to be bound to the signature, not to a string.
    ungranted+=" $service(no-csreq)"
  fi
done <<<"$granted_services"
if [[ -z "$ungranted" ]]; then
  ok "every declared service is granted to the bundle identity" \
    "$(grep -c . "$work_dir/tcc-rows.txt" | tr -d ' ') rows, all with a code requirement"
else
  ko "every declared service is granted to the bundle identity" "$ungranted"
fi

# --- the blanket grant is gone ---------------------------------------------
#
# What must not survive is an *allow* row (auth_value = 2). tccd writes back
# deny rows (auth_value = 0) of its own accord once something is refused, and a
# deny for sshd is exactly the posture this image wants, so counting rows rather
# than grants would fail on a correctly configured image.

blanket="$(vm "sudo sqlite3 '$tcc_db' \"select count(*) from access where client like '%sshd-keygen-wrapper%' and auth_value = 2;\"" || echo "?")"
if [[ "$blanket" == "0" ]]; then
  ok "no blanket sshd grant survives in the image" "deny rows are fine; allow rows are not"
else
  ko "no blanket sshd grant survives in the image" \
    "$blanket allow row(s); every SSH child would inherit Accessibility and the result below would be meaningless"
fi

# --- automation mode --------------------------------------------------------

automation_status="$(vm "$(json_get automationMode.tool) </dev/null 2>&1" || true)"
if grep -q 'DOES NOT REQUIRE user authentication' <<<"$automation_status"; then
  ok "Automation Mode needs no interactive authentication"
else
  ko "Automation Mode needs no interactive authentication" \
    "$(tr '\n' ' ' <<<"$automation_status")"
fi

# --- the anti-vacuity control ----------------------------------------------
#
# Same binary, same signature, launched as an ordinary SSH child. TCC
# attributes it to sshd, which the image no longer grants, so it must be
# denied. If this is ever granted, the positive result below has stopped
# measuring the bundle identity and the test is worthless.

bundle_exec="$(json_get bundle.executable)"
ssh_child_json="$work_dir/doctor-ssh-child.json"
vm "'$bundle_path/$bundle_exec' desktop doctor --json" >"$ssh_child_json" 2>"$work_dir/doctor-ssh-child.err" || true
ssh_child_state="$(python3 -c '
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
except Exception as exc:
    print("unreadable: %s" % exc)
    raise SystemExit(0)
for entry in doc.get("capabilities", []):
    if entry["feature"] == "accessibility-permission":
        print(entry["state"])
        raise SystemExit(0)
print("absent")
' "$ssh_child_json")"
if [[ "$ssh_child_state" == "unavailable" ]]; then
  ok "an ordinary SSH child is denied Accessibility" "state=$ssh_child_state"
else
  ko "an ordinary SSH child is denied Accessibility" \
    "state=$ssh_child_state; ambient inheritance is masking the bundle identity ($ssh_child_json)"
fi

# --- the real doctor run ----------------------------------------------------

doctor_json="$work_dir/doctor.json"
if vm /usr/local/bin/ah-executor-doctor >"$doctor_json" 2>"$work_dir/doctor.err" &&
  python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$doctor_json" 2>/dev/null; then
  host="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["host"])' "$doctor_json")"
  if [[ "$host" == "$(json_get expectedDoctor.host)" ]]; then
    ok "doctor returns JSON from inside the image" "host=$host; $doctor_json"
  else
    ko "doctor returns JSON from inside the image" "host='$host'"
  fi
else
  ko "doctor returns JSON from inside the image" \
    "$(tr '\n' ' ' <"$work_dir/doctor.err" | tail -c 400)"
  for check in "${live_checks[@]:8}"; do
    skipped "$check" "doctor produced no JSON"
  done
  results
fi

accessibility="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for entry in doc["capabilities"]:
    if entry["feature"] == "accessibility-permission":
        print("%s|%s" % (entry["state"], entry.get("details", "")))
        raise SystemExit(0)
print("absent|")
' "$doctor_json")"
if [[ "${accessibility%%|*}" == "supported" &&
  "${accessibility#*|}" == "$(json_get expectedDoctor.accessibilityDetails)" ]]; then
  ok "the signed bundle identity is reported as granted" "$accessibility"
else
  ko "the signed bundle identity is reported as granted" "$accessibility"
fi

degraded="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
want = set(sys.argv[2].split(","))
states = {entry["feature"]: entry["state"] for entry in doc["capabilities"]}
bad = ["%s=%s" % (f, states.get(f, "<absent>")) for f in sorted(want) if states.get(f) != "supported"]
print(" ".join(bad))
' "$doctor_json" "$(tr '\n' ',' <<<"$expected_features" | sed 's/,$//')")"
if [[ -z "$degraded" ]]; then
  ok "every expected feature is supported" \
    "$(wc -l <<<"$expected_features" | tr -d ' ') features"
else
  ko "every expected feature is supported" "$degraded"
fi

results
