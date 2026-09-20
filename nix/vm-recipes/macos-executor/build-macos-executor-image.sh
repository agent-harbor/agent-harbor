#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Host-side builder for the M0.d managed macOS executor image.
#
# Clones the pinned tart base, boots it headless, runs
# provision-macos-executor-image.sh inside it, and leaves a stopped VM that
# `just computer-use-macos-managed-executor-image` can verify.
#
# This script is the reason M0.d's first deliverable is a *definition* rather
# than a sequence somebody once typed: everything the image is - the base
# digest, the account, the session-creation method, the grants - comes out of
# image.json, and re-running this converges a guest back onto it.
#
# Safety. This script only ever touches the VM it is told to build, and it
# refuses names that belong to other fleets (see forbidden_prefixes). It never
# writes to ~/.ssh/known_hosts: SSH host keys go to a throwaway file under the
# work directory. Nothing it runs on the host mutates host state.
#
# Two modes, and the second is the one M0.d's "versioned artifact" item is about:
#
#   build    (default)       clone the pinned base, provision it from image.json.
#   select   --from-published  clone the PUBLISHED artifact by digest and boot it.
#                              Provisions nothing - the artifact already is the
#                              image - so it needs neither an `ah` binary nor the
#                              half hour the provisioning path costs.
#
# The selection path clones `<artifact.repository>@<artifact.published.digest>`
# rather than `<repository>:<version>`, because tart's own OCI cache is keyed by
# manifest digest with the tag as a symlink into it: the digest is the identity,
# the tag is a moveable label. It refuses to run at all while
# `artifact.published` is null, rather than assembling a tag out of `repository`
# and `version` and pulling whatever answers to it.
#
# Usage:
#   nix/vm-recipes/macos-executor/build-macos-executor-image.sh \
#       --ah-binary target/debug/ah [--name ah-macos-executor] [--keep-running]
#   nix/vm-recipes/macos-executor/build-macos-executor-image.sh \
#       --from-published [--name ah-macos-executor] [--keep-running]

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"

vm_name="ah-macos-executor"
ah_binary=""
keep_running=0
from_published=0

die() {
  echo "build-macos-executor-image: $*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --name)
    vm_name="${2:?}"
    shift 2
    ;;
  --ah-binary)
    ah_binary="${2:?}"
    shift 2
    ;;
  --keep-running)
    keep_running=1
    shift
    ;;
  --from-published)
    from_published=1
    shift
    ;;
  -h | --help)
    sed -n '5,41p' "${BASH_SOURCE[0]}"
    exit 0
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || die "tart guests require a macOS host"
[[ "$(uname -m)" == "arm64" ]] || die "tart guests require Apple Silicon"
command -v tart >/dev/null || die "tart is not installed"
command -v sshpass >/dev/null || die "sshpass is not installed (it is in the dev shell)"
if ((from_published == 0)); then
  [[ -n "$ah_binary" ]] || die "--ah-binary is required (an arm64 macOS \`ah\`, e.g. from cargo build -p ah-cli --bin ah)"
  [[ -f "$ah_binary" ]] || die "no such ah binary: $ah_binary"
elif [[ -n "$ah_binary" ]]; then
  die "--from-published selects the published artifact and provisions nothing, so --ah-binary would be ignored; drop one of the two"
fi

# Names owned by other fleets. Building over one of these would destroy a
# running CI job, so the check is a hard refusal rather than a prompt.
forbidden_prefixes=(repro-vm- ah-linux-builder)
for prefix in "${forbidden_prefixes[@]}"; do
  [[ "$vm_name" == "$prefix"* ]] && die "refusing to build over '$vm_name' (reserved prefix '$prefix')"
done

read_json() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc)
' "$image_json" "$1"
}

base_image="$(read_json base.image)"
base_digest="$(read_json base.digest)"
admin_user="$(read_json base.adminUser)"
helper_source="$repo_root/$(read_json sessionCreation.helperSource)"

# The published artifact, or the empty string when nothing has been published.
# Deliberately NOT assembled from artifact.repository + artifact.version: a
# recipe that has never been published has no artifact, and inventing a
# plausible tag for one is how a run ends up silently pulling somebody else's
# image. `python3 - <<'PY'` rather than read_json because a JSON null has to
# come back as "" here, not as the string "None".
published_ref() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
pub = doc.get("artifact", {}).get("published")
if not isinstance(pub, dict):
    raise SystemExit(0)
repo = doc["artifact"]["repository"]
print("%s@%s\t%s\t%s" % (repo, pub["digest"], pub["tag"], pub.get("baseDigest", "")))
' "$image_json"
}

if ((from_published == 1)); then
  published_line="$(published_ref)" || die "could not read artifact.published from $image_json"
  [[ -n "$published_line" ]] || die "artifact.published is null in $image_json: nothing has been published from this recipe yet.
  Build one the long way (--ah-binary ...), publish it with
  scripts/publish-macos-executor-image.sh, and re-run this with --from-published."
  IFS=$'\t' read -r select_ref published_tag published_base_digest <<<"$published_line"
  # A published artifact built from a base this file no longer pins is stale:
  # selecting it would boot a guest the current recipe does not describe.
  [[ "$published_base_digest" == "$base_digest" ]] ||
    die "artifact.published.baseDigest ($published_base_digest) is not base.digest ($base_digest): the base was re-pinned after the artifact was published, so the artifact is stale. Rebuild and re-publish."
fi

work_dir="$(mktemp -d "${TMPDIR:-/tmp}/ah-macos-executor-build-XXXXXX")"
known_hosts="$work_dir/known_hosts"
: >"$known_hosts"
trap 'rm -rf "$work_dir"' EXIT

ssh_opts=(
  -o "UserKnownHostsFile=$known_hosts"
  -o StrictHostKeyChecking=no
  -o IdentityAgent=none
  -o PubkeyAuthentication=no
  -o PreferredAuthentications=password
  -o LogLevel=ERROR
  -o ConnectTimeout=20
)

if ((from_published == 1)); then
  echo "==> artifact: $published_tag"
  echo "==> selecting by digest: $select_ref"
else
  echo "==> base: $base_image ($base_digest)"
  select_ref="$base_image"
  tart pull "$base_image" >/dev/null 2>&1 || true
fi

if tart list --format json 2>/dev/null | grep -q "\"$vm_name\""; then
  echo "==> deleting previous $vm_name"
  tart stop "$vm_name" >/dev/null 2>&1 || true
  tart delete "$vm_name"
fi

echo "==> cloning $vm_name"
tart clone "$select_ref" "$vm_name"

echo "==> booting $vm_name headless"
tart run "$vm_name" --no-graphics >"$work_dir/tart-run.log" 2>&1 &
tart_pid=$!

cleanup() {
  if ((keep_running == 0)); then
    tart stop "$vm_name" >/dev/null 2>&1 || true
    # Only ever wait on a VM we asked to stop. Waiting on one we deliberately
    # left running blocks the script forever, including on the success path.
    wait "$tart_pid" 2>/dev/null || true
  fi
  rm -rf "$work_dir"
}
trap cleanup EXIT

# Apple's Virtualization.framework caps a host at two concurrently running
# *macOS* guests. A third one dies during boot and `tart ip` reports only "no IP
# address found", so surface tart's own log instead of that.
vm_ip="$(tart ip "$vm_name" --wait 180 2>&1)" || {
  echo "--- tart run log ---" >&2
  cat "$work_dir/tart-run.log" >&2 || true
  die "$vm_name never reported an IP: $vm_ip (a host runs at most two macOS guests at once; check \`tart list\`)"
}
[[ -n "$vm_ip" ]] || die "$vm_name never reported an IP"
echo "==> $vm_name at $vm_ip"

# A freshly cloned macOS guest answers on port 22 well before it will accept a
# password, so a short readiness loop reports "Permission denied" for a guest
# that is merely still booting. Ten minutes is generous but bounded.
ssh_ready=0
for _ in $(seq 1 150); do
  if sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" true 2>/dev/null; then
    ssh_ready=1
    break
  fi
  sleep 4
done
((ssh_ready == 1)) || {
  sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" true || true
  die "ssh to $vm_name never came up"
}

# The readiness loop above ends the moment one attempt succeeds, but it got
# there by failing authentication repeatedly - and sshd penalises a source that
# does that (`PerSourcePenalties`, on by default since OpenSSH 9.8). The very
# next connection can therefore be refused with "Permission denied" against a
# guest that is demonstrably up and whose password is demonstrably right. Every
# subsequent step retries rather than treating the first refusal as fatal.
retry_ssh() { # description command...
  local what="$1"
  shift
  local attempt
  for attempt in 1 2 3 4 5 6 7 8; do
    if "$@"; then
      return 0
    fi
    echo "    $what: attempt $attempt failed, retrying in 15s" >&2
    sleep 15
  done
  die "$what failed after 8 attempts"
}

# --- selection stops here ----------------------------------------------------
#
# A published artifact is already provisioned; that is the whole reason for
# publishing it. Everything below re-creates what the artifact already contains,
# so running it here would be at best a slow no-op and at worst a second
# provisioning pass over a guest that has already reached its login window -
# which the README warns is exactly how a stale guest is manufactured.
if ((from_published == 1)); then
  echo "==> verifying the selected artifact"
  sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" \
    /usr/local/bin/ah-executor-doctor

  echo ""
  echo "Selected '$vm_name' from $published_tag (provisioned nothing). Verify it with:"
  echo "  AH_MACOS_EXECUTOR_VM=$vm_name just computer-use-macos-managed-executor-image"
  if ((keep_running == 0)); then
    echo "Stopping $vm_name (pass --keep-running to leave it up)."
  fi
  exit 0
fi

# --- the binary's Nix closure ------------------------------------------------
#
# A dev-shell `ah` links dylibs by absolute /nix/store path (libiconv) and finds
# others through an LC_RPATH into the store (onnxruntime). The guest has Nix but
# not these paths, and a missing one makes the launchd job die with
# OS_REASON_DYLD and no other diagnostic. Ship the closure alongside the binary.
echo "==> staging the binary's Nix closure"
store_roots="$(
  {
    otool -L "$ah_binary" | awk 'NR > 1 {print $1}'
    otool -l "$ah_binary" | awk '/LC_RPATH/ {getline; getline; print $2}'
  } | grep '^/nix/store/' | sed -E 's|^(/nix/store/[^/]+).*|\1|' | sort -u
)"
if [[ -n "$store_roots" ]]; then
  # shellcheck disable=SC2086
  closure="$(nix-store -qR $store_roots 2>/dev/null || printf '%s\n' "$store_roots")"
  echo "    $(grep -c . <<<"$closure") store path(s)"
  ship_closure() {
    (cd / && tar -c -f - $(sed 's|^/||' <<<"$closure")) |
      sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" 'sudo tar -x -p -f - -C /'
  }
  retry_ssh "staging the closure" ship_closure
else
  echo "    none (statically linked against system libraries only)"
fi

echo "==> staging provisioner"
stage_provisioner() {
  sshpass -p "$admin_user" scp "${ssh_opts[@]}" \
    "$recipe_dir/provision-macos-executor-image.sh" \
    "$image_json" \
    "$helper_source" \
    "$ah_binary" \
    "$admin_user@$vm_ip:/tmp/" >/dev/null
}
retry_ssh "staging the provisioner" stage_provisioner

echo "==> provisioning"
run_provisioner() {
  sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" \
    "AH_MACOS_EXECUTOR_PROVISION_I_UNDERSTAND=1 bash /tmp/provision-macos-executor-image.sh \
       --ah-binary /tmp/$(basename "$ah_binary") \
       --image-json /tmp/$(basename "$image_json") \
       --admin-password $admin_user \
       --helper-source /tmp/$(basename "$helper_source")"
}
# Not retried: the provisioner is idempotent, but a failure inside it is a real
# defect in the image definition and must not be papered over by a second run.
run_provisioner

echo "==> verifying"
sshpass -p "$admin_user" ssh "${ssh_opts[@]}" "$admin_user@$vm_ip" \
  /usr/local/bin/ah-executor-doctor

echo ""
echo "Built '$vm_name'. Verify it with:"
echo "  AH_MACOS_EXECUTOR_VM=$vm_name just computer-use-macos-managed-executor-image"
if ((keep_running == 0)); then
  echo "Stopping $vm_name (pass --keep-running to leave it up)."
fi
