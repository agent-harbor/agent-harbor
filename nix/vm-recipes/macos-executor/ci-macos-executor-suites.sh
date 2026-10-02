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
#   build fresh -> reach the FIRST console login -> run the suites -> tear down.
#
# Five rules are load-bearing, all of them paid for in wasted measurements:
#
#   1. BUILD FRESH, NEVER RE-PROVISION. Re-deploying onto a long-lived guest
#      produced a clean 26/0/0 that later reproduced as 11/1/14 on a fresh one.
#      Setup Assistant suppression only lands before the executor account's
#      first console login, so a guest that has already reached the login
#      window cannot be repaired by provisioning it again. This script always
#      starts from the pinned base (or the published artifact) and always
#      deletes what it built.
#
#   2. THE RUN HAPPENS IN THE EXECUTOR ACCOUNT'S *FIRST* CONSOLE LOGIN. A
#      second one breaks the accessibility tree (the -25205 shape) with no
#      Setup Assistant process left to explain it. The discriminator is
#      `last <account> | grep -c console` == 1, and nothing else: counting all
#      of `wtmp` cannot say it, because `wtmp` travels inside the disk image
#      and the pinned base carries five INHERITED records; kern.boottime cannot
#      say it either, because the guest's clock can be stepped early in a boot.
#
#   3. HOW MANY REBOOTS THAT TAKES DEPENDS ON WHICH PATH GOT US HERE.
#      Provisioning path: exactly one. Console auto-login takes effect on the
#      next boot and the provisioner has no reboot of its own, so the guest
#      needs one, and the reboot is asserted by the DELTA in `last reboot`
#      (one reboot adds one record) rather than by an absolute count.
#      Selection path (--from-published): ZERO. The published artifact is the
#      provisioned-but-never-rebooted guest, so the clone's own first boot
#      already IS that first console login; rebooting would manufacture the
#      very defect rule 2 exists to detect.
#
#   4. THE WHOLE RUN LIVES INSIDE ONE BOOT SESSION. kern.bootsessionuuid is the
#      discriminator - kern.boottime is not reliable here, for the reason in
#      rule 2. It is read once the guest is in its first console login and
#      again after the last suite; if it moved, something restarted the guest
#      mid-run and every result above it is void.
#
#   5. A SUITE THAT SKIPPED ITS LIVE HALF IS NOT A PASS. Each suite has a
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
# grew the artifact and CI-wiring checks; its definition half then stood at 19
# checks (a healthy live run of 29), went to 22 - the three added are the ones
# that execute THIS script's first-console-login and clone-auth logic against a
# stubbed guest - then to 25, the three added there being the ones that hold the
# workflow's live-suite gate honest (it may SKIP when no runner is confirmed; it
# may not hide, and a readiness flag that turns out to be wrong must still fail
# hard), and is 28 now: the three latest execute the tart resolution in the
# workflow preflight and in the region below, in both directions, and hold the
# two copies of it in step. So a healthy live run is 38. Bump this row whenever
# the definition half grows: it is a minimum, and a stale one only ever makes CI
# more forgiving.
default_suites=(
  "computer-use-macos-managed-executor-image 38 0"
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
    sed -n '5,63p' "${BASH_SOURCE[0]}"
    exit 0
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

# --- preflight ---------------------------------------------------------------

[[ "$(uname -s)" == "Darwin" ]] || die "tart guests require a macOS host"
[[ "$(uname -m)" == "arm64" ]] || die "tart guests require Apple Silicon"
# AH-EXTRACT-BEGIN tart-resolution
# --- resolving tart ----------------------------------------------------------
#
# NOT `command -v tart`, and putting that back breaks every CI run of this
# driver on a nix-darwin host. The reason is launchd, not the host:
#
# A nix-darwin host installs system packages into the system profile and
# exposes them to LOGIN SHELLS (/etc/zshenv and friends). A LaunchDaemon gets no
# login shell, and the GitHub runner on these Macs is a LaunchDaemon whose plist
# sets an explicit, closed PATH — an enumerated list of store paths for bash,
# coreutils, git, gnutar, gzip, nix, direnv, openssh, gawk, util-linux, procps,
# curl, jq, docker, gnupg, gh and git-lfs — which lists neither tart nor
# /run/current-system/sw/bin. Measured on `m3` on 2026-10-02: tart 2.30.0 is
# installed at /run/current-system/sw/bin/tart, `command -v tart` succeeds in
# any login shell there, and fails inside every job. So "tart is not installed"
# was a diagnosis this script was not entitled to make.
#
# The order is fixed, and each position earns its place:
#
#   1. AH_TART_BIN           — what the CI workflow's preflight already
#                              resolved. One answer per run, so the binary the
#                              preflight ran `--version` on is the binary the
#                              suites use. Set but not executable is a hard
#                              error, never a silent fall-through to something
#                              else: a caller who named a tart meant that one.
#   2. PATH                  — a dev shell, a login shell, or an infra change
#                              that puts tart on the runner daemon's PATH. This
#                              position is why the fallback is not in
#                              competition with that infra change: the day it
#                              lands, position 3 stops firing by itself.
#   3. the nix-darwin system profile — the platform's documented location for
#                              system packages on a host carrying the
#                              `nix-darwin` runner label, the same kind of fact
#                              as /opt/homebrew/bin on a Homebrew host. It is a
#                              stable symlink that nix-darwin repoints on every
#                              activation; a /nix/store/... path would be a pin
#                              to one closure and must never appear here.
#
# Finding nothing is a hard `die` naming both places searched. This is a
# RESOLUTION, not a capability probe, and it is not the live-suite gate: that
# gate is a repository variable in the workflow, deliberately not derived from
# the host, so nothing here can turn a real defect into "cannot run".
tart_profile_dir="${AH_TART_SYSTEM_PROFILE_DIR:-/run/current-system/sw/bin}"
tart_bin=""
tart_source=""
if [[ -n "${AH_TART_BIN:-}" ]]; then
  [[ -x "$AH_TART_BIN" ]] ||
    die "AH_TART_BIN is set to '$AH_TART_BIN', which is not an executable file; refusing to fall back to a different tart than the caller named"
  tart_bin="$AH_TART_BIN"
  tart_source="AH_TART_BIN"
elif tart_bin="$(command -v tart 2>/dev/null)"; then
  tart_source="PATH"
elif [[ -x "$tart_profile_dir/tart" ]]; then
  tart_bin="$tart_profile_dir/tart"
  tart_source="the nix-darwin system profile ($tart_profile_dir)"
else
  die "tart was found neither on PATH nor at $tart_profile_dir/tart (the nix-darwin system profile); on a nix-darwin host it is usually the latter and not the former, because a launchd job's PATH does not include the system profile"
fi

# Everything this driver spawns calls `tart` by BARE NAME: the image builder
# and all five suites, which gate their live halves on `command -v tart` and
# would otherwise skip — and a skip is a failure here, every suite's allowance
# being 0. So the resolved binary goes on PATH.
#
# As a directory holding exactly ONE entry, never $tart_profile_dir itself: the
# suites run inside the Nix dev shell, and prepending a whole system profile
# would re-resolve bash, git, python3 and the rest of that closure ahead of the
# dev shell's. That is a far larger change than exposing the one tool, and it is
# also the honest reason this is not simply an infra request to widen the
# runner daemon's PATH — doing it there would change tool resolution for every
# job on a shared CI host.
tart_shim_dir="$(mktemp -d "${TMPDIR:-/tmp}/ah-tart-shim-XXXXXX")" ||
  die "could not create a directory to expose $tart_bin on PATH"
ln -sfn "$tart_bin" "$tart_shim_dir/tart" ||
  die "could not link $tart_bin into $tart_shim_dir"
PATH="$tart_shim_dir:$PATH"
export PATH
export AH_TART_BIN="$tart_bin"
echo "==> tart: $tart_bin (resolved from $tart_source)"
# AH-EXTRACT-END tart-resolution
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

# The executor account, read from the definition rather than spelled out here:
# the console-login assertion below is about *that* account, and a driver that
# carried its own copy of the name would keep asserting about `agent-harbor`
# after image.json renamed it - i.e. would count the console logins of an
# account that no longer exists and find zero, or worse, find one belonging to
# somebody else.
executor_account="$(python3 -c '
import json, sys
print(json.load(open(sys.argv[1]))["account"]["name"])
' "$image_json")" || die "could not read account.name from $image_json"
[[ -n "$executor_account" ]] || die "account.name is empty in $image_json"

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
  rm -rf "$work_dir" "$tart_shim_dir"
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

# --- 2. reach the executor account's FIRST console login ---------------------
#
# How many reboots that takes depends on which path built the guest, and
# getting it wrong in EITHER direction voids the whole run:
#
#   * PROVISIONING path (the default). The builder leaves the guest with
#     `admin` as the console user, because console auto-login only takes effect
#     on the NEXT boot and the provisioner contains no reboot of its own. So
#     exactly one reboot belongs here, and the executor account's first console
#     login is on the far side of it.
#
#   * SELECTION path (--from-published). NO reboot, ever. The published
#     artifact is the guest exactly as the builder leaves it: provisioned,
#     stopped and never rebooted - see the README, "What state the artifact is
#     in, and why it needs no reboot". Setup Assistant suppression holds only
#     until the executor account's first console login, so every clone's own
#     first boot already IS that login. A reboot here would make it the SECOND
#     one: the -25205 broken-accessibility shape, i.e. this step would
#     manufacture precisely the defect the console-login assertion below exists
#     to detect. build-macos-executor-image.sh --from-published does not reboot
#     either, and this is the same rule in the same words.
#
# Everything between the AH-EXTRACT markers below is lifted verbatim by
# tests/computer-use/e2e_macos_managed_substrate_reports_pregranted_permissions.sh
# and EXECUTED there against a stubbed guest, once per branch. That is how this
# logic is proven without provisioning a VM, and why it is worth the markers:
# this whole script has never run, so a check that merely reads it proves
# nothing about which way its branches go. Executing it also settles the
# comment-versus-code problem outright - a commented-out line executes as
# nothing, so the stub run simply fails. Keep the region self-contained: it may
# use only `guest`, `tart`, `sleep`, `seq`, `die` and the variables the harness
# sets ($vm_name, $vm_ip, $from_published, $executor_account).
# AH-EXTRACT-BEGIN first-console-login

# `last reboot` on the guest. Read through a helper because it is needed twice
# and because BOTH reads have to fail closed: `grep -c` exits 1 when the count
# is zero, so the `|| true` keeps ssh's own failure distinguishable from an
# empty match, and a read that produced no digits at all is a refusal rather
# than a zero.
boot_record_count() {
  local raw
  raw="$(guest "last reboot | grep -c '^reboot' || true" 2>/dev/null)" || return 1
  raw="$(tr -dc '0-9' <<<"$raw")"
  [[ -n "$raw" ]] || return 1
  printf '%s\n' "$raw"
}

boot_before="$(guest sysctl -n kern.bootsessionuuid)" ||
  die "could not read kern.bootsessionuuid from the guest"
[[ -n "$boot_before" ]] || die "kern.bootsessionuuid came back empty"

if ((from_published == 1)); then
  echo "==> not rebooting: --from-published selected a never-rebooted artifact, so this clone's own first boot already is $executor_account's first console login"
  boot_after="$boot_before"
else
  boot_records_before="$(boot_record_count)" ||
    die "could not read the guest's boot-record count before the reboot"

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

  # The DELTA across the reboot, never an absolute count. `wtmp` travels inside
  # the disk image and the pinned base carries five INHERITED `reboot time`
  # entries (dated Jul 13, Jun 6 and Jun 4), so a healthy freshly provisioned
  # guest reads 6 here and 7 after this reboot. An earlier revision asserted the
  # literal 2 and could therefore never pass on any guest: it was observed
  # failing at 7 on 2026-09-21, before a single suite had run. Whatever the
  # inherited baseline is, one reboot adds exactly one record, and that is a
  # property of a reboot rather than a property of this base image.
  boot_records_after="$(boot_record_count)" ||
    die "could not read the guest's boot-record count after the reboot"
  boot_records_added=$((boot_records_after - boot_records_before))
  ((boot_records_added == 1)) ||
    die "the one reboot above added $boot_records_added boot record(s), not 1 (last reboot: $boot_records_before -> $boot_records_after). Anything else means something rebooted the guest as well, which puts $executor_account past its FIRST console login and makes every live result below a measurement of a stale guest."
  echo "==> boot records: $boot_records_before -> $boot_records_after (+1, as expected)"
fi

# The assertion that actually matters, and the only one that holds on BOTH
# paths: $executor_account must be in its FIRST console login. Setup Assistant
# suppression holds only until that login, and a second one breaks the
# accessibility tree the same way a stale guest does (-25205), with no Setup
# Assistant process left to explain it.
#
# Why this reading and not the two that look equivalent:
#   * counting ALL of `wtmp` (`last | wc -l`, `last reboot | grep -c`) cannot
#     express it, because the records ride inside the disk image - see the
#     inherited entries above;
#   * kern.boottime cannot express it either: the guest's clock can be stepped
#     early in a boot, which reads as a reboot that never happened. Hence
#     kern.bootsessionuuid everywhere above.
# `last <account> | grep -c console` is immune to both: the inherited entries
# belong to other users and to `reboot`, and a session identity is not a clock.
#
# Polled, not sampled once. On the provisioning path this runs the moment the
# rebooted guest answers SSH, and console auto-login lands a little after sshd
# does - so a first reading of 0 is a guest that is still on its way, not a
# guest that failed. Only 0 is waited out: `wtmp` grows and never shrinks, so a
# 2 is final and there is nothing to wait for. A window that produced no usable
# reading at all is a refusal, never a zero.
console_logins=""
for _ in $(seq 1 30); do
  console_sample="$(guest "last $executor_account | grep -c console || true" 2>/dev/null || true)"
  console_sample="$(tr -dc '0-9' <<<"$console_sample")"
  if [[ -n "$console_sample" ]]; then
    console_logins="$console_sample"
    ((console_logins == 0)) || break
  fi
  sleep 6
done
[[ -n "$console_logins" ]] ||
  die "could not read $executor_account's console-login count from the guest at all: three minutes of \`last $executor_account | grep -c console\` came back with nothing usable"
if [[ "$console_logins" != "1" ]]; then
  die "expected exactly 1 console login for '$executor_account', saw '${console_logins:-<none>}'. 0 means console auto-login never took effect and the console user is still the admin account; more than 1 means the account is past its FIRST console login, which breaks the accessibility tree exactly the way a stale guest does. Either way every live result below would be measuring a guest the milestone does not describe."
fi
echo "==> console logins for $executor_account: 1 (its first, as expected)"
# AH-EXTRACT-END first-console-login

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
