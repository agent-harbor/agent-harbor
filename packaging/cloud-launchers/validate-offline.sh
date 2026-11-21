#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# validate-offline.sh: run the real offline validators over the one-click cloud
# launcher templates (milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org,
# M3-M6). Nothing here touches a cloud, needs a credential or plans/applies
# anything:
#
#   * `tofu init -backend=false` + `tofu validate` on every terraform/<cloud>
#     module and on the OCI Resource Manager stack as stack.zip lays it out
#     (oci/ plus terraform/oci as module/). `init` downloads the provider
#     plugins from the public registry; that is the only network use.
#   * `cfn-lint` on aws/cloudformation.yaml.
#   * `bicep build` on azure/main.bicep, which must equal the committed
#     azure/azuredeploy.json byte for byte (that file is compiler output).
#   * `packer init` + `packer validate` on digitalocean/packer.pkr.hcl (plugin
#     download is unpinned, see the comment at that step).
#
# `cloud-init schema` over the rendered user data is part of the Rust test
# (crates/ah-cloud-bootstrap/tests/cloud_launchers_validation.rs), which
# renders every provider's document; `just validate-cloud-launchers` runs both.
#
# `--minimum-providers` runs a different, slower check instead of the steps
# above: every terraform/<cloud> module (and the OCI stack root) is copied, each
# `required_providers` constraint `>= X` is rewritten to the exact `= X` in the
# copy, and `tofu init` + `tofu validate` run against that oldest release the
# constraint admits. The default run validates against the NEWEST provider
# release, so without this a declared minimum could name a release that lacks an
# attribute the module uses and nobody would see it. The recorded minimums are
# asserted by cloud_launchers_validation.rs (PROVIDER_MINIMUMS), which fails when
# a constraint is edited without re-running this.
#
# The tools come from the dev shell (nix/package-sets/tools.nix,
# `cloudLauncherValidators`). Work happens in a temporary copy so no
# .terraform directory or lock file lands in the repository.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
failures=()

mode=default
case "${1:-}" in
"") ;;
--minimum-providers) mode=minimum-providers ;;
*)
  echo "usage: $0 [--minimum-providers]" >&2
  exit 2
  ;;
esac

for tool in tofu cfn-lint bicep packer python3; do
  command -v "$tool" >/dev/null || {
    echo "missing $tool: run inside the dev shell (just validate-cloud-launchers)" >&2
    exit 2
  }
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp -r "$root" "$work/cloud-launchers"
copy="$work/cloud-launchers"

# One provider plugin cache for all modules (the providers are large).
export TF_PLUGIN_CACHE_DIR="$work/plugin-cache"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
# The self-contained .NET Bicep compiler stalls loading LTTng tracing on hosts
# that ship the library without a session daemon; tracing is not needed.
export DOTNET_LTTng=0 DOTNET_CLI_TELEMETRY_OPTOUT=1

# step <name> <command...>: run a command, record a failure instead of exiting
# so every validator reports.
step() {
  local name="$1"
  shift
  echo "=== $name"
  if "$@"; then
    echo "--- $name: ok"
  else
    echo "--- $name: FAILED" >&2
    failures+=("$name")
  fi
}

tofu_validate() {
  tofu -chdir="$1" init -backend=false -input=false -no-color >/dev/null &&
    tofu -chdir="$1" validate -no-color
}

# pin_minimum <module dir>: rewrite every provider constraint `>= X` inside
# required_providers to `= X` (the `required_version` of OpenTofu itself is left
# alone) and print `<source> <X>`. Fails when a provider has no `>=` floor, so a
# constraint of another shape cannot silently skip the check.
pin_minimum() {
  python3 -I - "$1/versions.tf" <<'PY'
import re, sys
path = sys.argv[1]
text = open(path).read()
block = re.search(r"required_providers\s*\{(.*)\n  \}", text, re.S)
if not block:
    sys.exit(f"{path}: no required_providers block")
found = []
def pin(m):
    found.append((m.group("src"), m.group("min")))
    return f'{m.group("head")}version = "= {m.group("min")}"'
body, n = re.subn(
    r'(?P<head>source\s*=\s*"(?P<src>[^"]+)"\s*\n\s*)version\s*=\s*">=\s*(?P<min>[0-9][0-9.]*)"',
    pin, block.group(1))
if n == 0:
    sys.exit(f"{path}: no provider with a `>= X` floor to pin")
open(path, "w").write(text.replace(block.group(1), body))
for src, minimum in found:
    print(f"{src} {minimum}")
PY
}

tofu_validate_minimum() {
  pins="$(pin_minimum "$1")" || return 1
  echo "oldest admitted release: $pins"
  tofu_validate "$1" || return 1
  # The version `init` really installed, from the lock file it wrote: proof the
  # exact minimum was resolved rather than a newer release.
  echo "installed: $(sed -n 's/^  version *= *"\(.*\)"/\1/p' "$1/.terraform.lock.hcl" | tr '\n' ' ')"
}

if [ "$mode" = minimum-providers ]; then
  # The OCI stack root as the release script lays it out; its provider
  # constraint lives in module/versions.tf. Built first, because the loop below
  # rewrites the constraint of $copy/terraform/oci that stack.zip is made from.
  stack_minimum() {
    python3 -I "$copy/release/build_release_artifacts.py" --tag unreleased --out "$work/release" >/dev/null &&
      python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
        "$work/release/stack.zip" "$work/oci-stack" &&
      tofu_validate_minimum "$work/oci-stack/module"
  }
  step "tofu validate OCI stack.zip module at the declared provider minimum" stack_minimum
  for cloud in aws gcp azure oci hetzner digitalocean; do
    step "tofu validate terraform/$cloud at the declared provider minimum" \
      tofu_validate_minimum "$copy/terraform/$cloud"
  done
  if ((${#failures[@]})); then
    printf 'FAILED: %s\n' "${failures[@]}" >&2
    exit 1
  fi
  echo "all declared provider minimums validate"
  exit 0
fi

for cloud in aws gcp azure oci hetzner digitalocean; do
  step "tofu validate terraform/$cloud" tofu_validate "$copy/terraform/$cloud"
done

# The OCI stack exactly as the release script builds it.
stack_zip() {
  python3 -I "$copy/release/build_release_artifacts.py" --tag unreleased --out "$work/release" >/dev/null &&
    python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
      "$work/release/stack.zip" "$work/oci-stack" &&
    tofu_validate "$work/oci-stack"
}
step "tofu validate OCI stack.zip root" stack_zip

step "cfn-lint aws/cloudformation.yaml" cfn-lint "$copy/aws/cloudformation.yaml"

bicep_matches_committed() {
  (cd "$copy/azure" && bicep build main.bicep --outfile "$work/azuredeploy.json") &&
    cmp "$root/azure/azuredeploy.json" "$work/azuredeploy.json"
}
step "bicep build azure/main.bicep == azuredeploy.json" bicep_matches_committed

# NOT reproducible: the plugin version is the template's unpinned `>= 1.4.0`
# constraint and `packer init` verifies no checksum we control (it only trusts
# the release's own SHA256SUMS), so the packer step can change result when a
# new plugin ships. Everything else here is pinned by the dev shell.
# `packer init` asks the GitHub API for the plugin's releases, which rate-limits
# anonymous callers (HTTP 403 with a reset time): export PACKER_GITHUB_API_TOKEN
# (a GitHub token, not a cloud credential) to raise the limit. The Droplet
# token below is a placeholder: the digitalocean builder refuses to validate
# without one, and nothing is built.
packer_validate() {
  packer init "$copy/digitalocean" &&
    packer validate \
      -var do_token=validate-only \
      -var hub_package_url=https://example.invalid/agent-harbor.deb \
      -var hub_package_sha256=0000000000000000000000000000000000000000000000000000000000000000 \
      "$copy/digitalocean"
}
step "packer validate digitalocean/packer.pkr.hcl" packer_validate

if ((${#failures[@]})); then
  printf 'FAILED: %s\n' "${failures[@]}" >&2
  exit 1
fi
echo "all offline cloud launcher validators passed"
