#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Unattended driver for the live halves of the macOS computer-use suites
# (M0.d's "wire the live half into CI" item).
#
# Every one of those suites is gated on AH_MACOS_EXECUTOR_VM and skips with a
# stated reason without it, so on any runner that does not hold a provisioned
# guest they are green and measure nothing. This script is what makes them
# measure something: it builds a guest, hands it to them, and checks afterwards
# that they really ran.
#
#   build fresh -> reboot exactly once -> run the suites -> tear down, always.
#
# Four rules are load-bearing, all of them paid for in wasted measurements:
#
#   1. BUILD FRESH, NEVER RE-PROVISION. Re-deploying onto a long-lived guest
#      produced a clean 26/0/0 that later reproduced as 11/1/14 on a fresh one.
#      Setup Assistant suppression only lands before the executor account's
#      first console login, so a guest that has already reached the login
#      window cannot be repaired by provisioning it again. This script always
#      starts from the pinned base (or the published artifact) and always
#      deletes what it built.
#
#   2. EXACTLY ONE REBOOT. Console auto-login takes effect on the next boot and
#      the provisioner has no reboot of its own, so the guest needs one. A
#      SECOND boot reaches the executor account's second console login, which
#      breaks the accessibility tree exactly the way a stale guest does and
#      with no Setup Assistant process to explain it. The count is asserted,
#      not assumed.
#
#   3. THE WHOLE RUN LIVES INSIDE ONE BOOT SESSION. kern.bootsessionuuid is the
#      discriminator - kern.boottime is not reliable here. It is read after the
#      reboot and again after the last suite; if it moved, something restarted
#      the guest mid-run and every result above it is void.
#
#   4. A SUITE THAT SKIPPED ITS LIVE HALF IS NOT A PASS. Each suite has a
#      recorded minimum pass count and a recorded skip allowance (see the table
#      below). A suite that quietly degenerates to its definition half keeps
#      exiting 0 and is caught here instead.
#
# Usage:
#   nix/vm-recipes/macos-executor/ci-macos-executor-suites.sh \
#       [--vm-name <name>] [--from-published] [--keep-guest] [--suites a,b,c]
#
# Runs on an Apple-Silicon macOS host with tart. It cannot run on a
# GitHub-hosted macOS runner: those are themselves Virtualization.framework
# guests and GitHub documents that nested virtualization is unsupported on them,
# while Apple's nested-virtualization support (macOS 15, M3+) covers Linux
# guests only. See the workflow header for the citations.

set -uo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"
builder="$recipe_dir/build-macos-executor-image.sh"

# just target                                    minPass  maxSkip
#
# The numbers are the counts measured on a healthy, single-console-login guest
# during the M0.d/M0.c/M3.c/M3.d campaign. They are minima and allowances, not
# equalities: adding a check to a suite must not turn CI red, but losing one -
# or silently falling back to the definition half - must.
# computer-use-macos-managed-executor-image was measured at 21/0/0 before M0.d
# grew the artifact and CI-wiring checks; its definition half is 19 checks now,
# so a healthy live run is 29.
default_suites=(
  "computer-use-macos-managed-executor-image 29 0"
  "computer-use-macos-isolated-session-contract 17 0"
  "computer-use-macos-isolated-listings 26 0"
  "computer-use-macos-isolated-screenshot-recording 24 1"
  "computer-use-macos-isolated-session-control 10 0"
)

vm_name=""
keep_guest=0
from_published=0
selected=""

die() {
  echo "ci-macos-executor-suites: $*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --vm-name)
    vm_name="${2:?}"
    shift 2
    ;;
  --keep-guest)
    keep_guest=1
    shift
    ;;
  --from-published)
    from_published=1
    shift
    ;;
  --suites)
    selected="${2:?}"
    shift 2
    ;;
  -h | --help)
    sed -n '5,60p' "${BASH_SOURCE[0]}"
    exit 0
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

# --- preflight ---------------------------------------------------------------

[[ "$(uname -s)" == "Darwin" ]] || die "tart guests require a macOS host"
[[ "$(uname -m)" == "arm64" ]] || die "tart guests require Apple Silicon"
command -v tart >/dev/null || die "tart is not installed"
command -v sshpass >/dev/null || die "sshpass is not installed (it is in the dev shell)"
command -v just >/dev/null || die "just is not on PATH (run inside the dev shell)"
[[ -f "$builder" ]] || die "missing $builder"

if [[ -z "$vm_name" ]]; then
  vm_name="ah-macos-executor-ci-${GITHUB_RUN_ID:-local}-${GITHUB_RUN_ATTEMPT:-$$}"
fi

# Other fleets' names. The builder refuses these too; refusing here as well
# means a bad --vm-name is rejected before anything is cloned or deleted.
for prefix in repro-vm- ah-linux-builder; do
  [[ "$vm_name" == "$prefix"* ]] && die "refusing to use '$vm_name' (reserved prefix '$prefix')"
done

# Apple caps a host at two concurrently running macOS guests, and the third one
# fails with nothing but "no IP address found". Say so up front rather than
# letting the builder time out 180 seconds later on a mystery. `tart list` does
# not report the guest OS, so each running VM has to be asked individually.
#
# Both reads fail CLOSED, like the four readers in the verification test. An
# earlier version swallowed tart's exit status (`|| true`) and treated a
# crashing python3 as "not a macOS guest", so any failure here UNDERCOUNTED the
# running guests and let the run proceed straight into the 180-second mystery
# this check exists to prevent. A preflight that cannot see the host must say
# so, not wave the run through.
running_vms="$(tart list --format json 2>/dev/null |
  python3 -c '
import json, sys
rows = json.load(sys.stdin)
print("\n".join(r["Name"] for r in rows if r.get("Running") and r.get("Source") == "local"))
')" || die "could not enumerate this host's running VMs (tart list --format json); refusing to build rather than undercount the running macOS guests"

running_macos=()
while IFS= read -r candidate; do
  [[ -n "$candidate" ]] || continue
  [[ "$candidate" == "$vm_name" ]] && continue
  candidate_os="$(tart get "$candidate" --format json 2>/dev/null |
    python3 -c 'import json,sys; print(json.load(sys.stdin).get("OS", ""))')" ||
    die "could not read the guest OS of '$candidate' (tart get --format json); refusing to build rather than undercount the running macOS guests"
  if [[ "$candidate_os" == "darwin" ]]; then
    running_macos+=("$candidate")
  fi
done <<<"$running_vms"
if ((${#running_macos[@]} >= 2)); then
  die "${#running_macos[@]} macOS guests are already running on this host (${running_macos[*]}); Virtualization.framework allows two, so a third cannot boot"
fi

admin_user="$(python3 -c '
import json, sys
print(json.load(open(sys.argv[1]))["base"]["adminUser"])
' "$image_json")" || die "could not read base.adminUser from $image_json"

# Resolve the suite list BEFORE anything is built. A typo in --suites must cost
# a second, not the half hour it takes to provision a guest first.
suites=()
if [[ -n "$selected" ]]; then
  while IFS= read -r want; do
    [[ -n "$want" ]] || continue
    row=""
    for candidate in "${default_suites[@]}"; do
      [[ "${candidate%% *}" == "$want" ]] && row="$candidate"
    done
    [[ -n "$row" ]] || die "unknown suite '$want'; known: $(printf '%s ' "${default_suites[@]%% *}")"
    suites+=("$row")
  done <<<"$(tr ',' '\n' <<<"$selected")"
else
  suites=("${default_suites[@]}")
fi

work_dir="$(mktemp -d "${TMPDIR:-/tmp}/ah-macos-executor-ci-XXXXXX")"
known_hosts="$work_dir/known_hosts"
: >"$known_hosts"

# Suite logs live where every other computer-use suite puts its evidence, and
# are deliberately NOT cleaned up: the summary points into them and they have
# to outlive the run (and be collectable as a CI artifact).
log_dir="${AH_TEST_LOG_DIR:-$repo_root/target/test-logs/computer-use}"
mkdir -p "$log_dir" || die "could not create $log_dir"

teardown() {
  local rc=$?
  if ((keep_guest == 0)); then
    echo ""
    echo "==> tearing down $vm_name"
    tart stop "$vm_name" >/dev/null 2>&1 || true
    tart delete "$vm_name" >/dev/null 2>&1 || true
  else
    echo ""
    echo "==> leaving $vm_name up (--keep-guest); delete it with: tart delete $vm_name"
  fi
  rm -rf "$work_dir"
  exit "$rc"
}
# INT/TERM as well as EXIT: a cancelled CI job SIGTERMs the step, and a guest
# left running holds one of the host's two macOS slots until somebody notices.
trap teardown EXIT INT TERM

ssh_opts=(
  -o "UserKnownHostsFile=$known_hosts"
  -o StrictHostKeyChecking=no
  -o IdentityAgent=none
  -o PubkeyAuthentication=no
  -o PreferredAuthentications=password
  -o LogLevel=ERROR
  -o ConnectTimeout=20
)

guest() { # command...
  sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" "$@"
}

# --- 1. build fresh ----------------------------------------------------------

echo "=== macOS executor suites, unattended ==="
echo "==> guest: $vm_name"

build_args=(--name "$vm_name" --keep-running)
if ((from_published == 1)); then
  build_args+=(--from-published)
else
  echo "==> building ah for the guest"
  cargo build -p ah-cli --bin ah || die "cargo build -p ah-cli --bin ah failed"
  target_dir="$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')" ||
    die "could not resolve the cargo target directory"
  build_args+=(--ah-binary "$target_dir/debug/ah")
fi

echo "==> building the guest from scratch (never re-provisioning an existing one)"
"$builder" "${build_args[@]}" || die "building $vm_name failed"

vm_ip="$(tart ip "$vm_name" --wait 180 2>&1)" || die "$vm_name never reported an IP: $vm_ip"
echo "==> $vm_name at $vm_ip"

# --- 2. reboot exactly once --------------------------------------------------

boot_before="$(guest sysctl -n kern.bootsessionuuid)" ||
  die "could not read kern.bootsessionuuid before the reboot"
[[ -n "$boot_before" ]] || die "kern.bootsessionuuid came back empty before the reboot"

echo "==> rebooting once (console auto-login only takes effect on the next boot)"
guest sudo shutdown -r now >/dev/null 2>&1 || true

# The guest tears its SSH down before it goes; wait for the session to change
# rather than for SSH to merely answer, or the first successful connection is
# to the dying pre-reboot system.
boot_after=""
for _ in $(seq 1 150); do
  sleep 8
  vm_ip="$(tart ip "$vm_name" --wait 30 2>/dev/null || true)"
  [[ -n "$vm_ip" ]] || continue
  boot_after="$(guest sysctl -n kern.bootsessionuuid 2>/dev/null || true)"
  [[ -n "$boot_after" && "$boot_after" != "$boot_before" ]] && break
  boot_after=""
done
[[ -n "$boot_after" ]] || die "$vm_name never came back with a new boot session after the reboot"
echo "==> boot session $boot_before -> $boot_after"

# Exactly two boot records: the clone's own first boot, plus the one reboot
# above. A third means something rebooted the guest as well, and the executor
# account is past its first console login.
boot_records="$(guest "last reboot | grep -c '^reboot'" 2>/dev/null || true)"
boot_records="$(tr -dc '0-9' <<<"$boot_records")"
if [[ "$boot_records" != "2" ]]; then
  die "expected exactly 2 boot records in the guest (the clone's first boot plus the one documented reboot), saw '${boot_records:-<none>}'. More than two means the executor account is past its FIRST console login and every live result below would be measuring a stale guest."
fi
echo "==> boot records: 2 (as expected)"

# --- 3. run the suites -------------------------------------------------------

export AH_MACOS_EXECUTOR_VM="$vm_name"
echo "==> AH_MACOS_EXECUTOR_VM=$AH_MACOS_EXECUTOR_VM"

summary=()
failed=0
for row in "${suites[@]}"; do
  read -r target min_pass max_skip <<<"$row"
  echo ""
  echo "--- just $target ---"
  log="$log_dir/ci-$target.log"
  suite_rc=0
  # `set -o pipefail` at the top is what makes this honest: without it the
  # pipeline's status would be tee's, which always succeeds, and a red suite
  # would be recorded as green.
  if ! just "$target" 2>&1 | tee "$log"; then
    suite_rc=1
  fi

  counts="$(sed -n 's/^--- Results: \([0-9]*\) passed, \([0-9]*\) failed, \([0-9]*\) skipped ---$/\1 \2 \3/p' "$log" | tail -1)"
  if [[ -z "$counts" ]]; then
    summary+=("$target: NO RESULTS LINE (exit $suite_rc)")
    failed=1
    continue
  fi
  read -r got_pass got_fail got_skip <<<"$counts"

  problems=""
  ((suite_rc == 0)) || problems+=" exit=$suite_rc"
  ((got_fail == 0)) || problems+=" failed=$got_fail"
  ((got_pass >= min_pass)) || problems+=" passed=$got_pass<min=$min_pass"
  ((got_skip <= max_skip)) || problems+=" skipped=$got_skip>allowed=$max_skip(the live half did not run)"

  if [[ -z "$problems" ]]; then
    summary+=("$target: OK $got_pass/$got_fail/$got_skip")
  else
    summary+=("$target: FAIL $got_pass/$got_fail/$got_skip -$problems")
    failed=1
  fi
done

# --- 4. it all has to have happened in one boot session ----------------------

vm_ip="$(tart ip "$vm_name" --wait 60 2>/dev/null || true)"
boot_final=""
[[ -n "$vm_ip" ]] && boot_final="$(guest sysctl -n kern.bootsessionuuid 2>/dev/null || true)"
if [[ "$boot_final" != "$boot_after" ]]; then
  summary+=("boot session: FAIL $boot_after -> ${boot_final:-<unreachable>} (the guest restarted mid-run; every result above is void)")
  failed=1
else
  summary+=("boot session: OK unchanged through the whole run")
fi

echo ""
echo "=== Summary ==="
printf '  %s\n' "${summary[@]}"
echo ""
if ((failed == 1)); then
  echo "FAILED. Suite logs: $log_dir/ci-*.log"
  exit 1
fi
echo "All suites measured the live guest."
exit 0
