#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# validate-offline.sh: run the real offline validators over the one-click cloud
# launcher templates (milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org,
# M3-M6). Nothing here touches a cloud, needs a credential or plans/applies
# anything:
#
#   * `tofu init -backend=false -lockfile=readonly` + `tofu validate` on every
#     terraform/<cloud> module and on the OCI Resource Manager stack as
#     stack.zip lays it out (oci/ plus terraform/oci as module/). `init`
#     downloads the provider plugins from the public registry; that is the only
#     network use. Each download is pinned to the version and the checksums of
#     the module's committed .terraform.lock.hcl (see the comment at
#     tofu_validate).
#   * `tofu test` on every terraform/<cloud> module with the test file
#     terraform-tests/<cloud>.tftest.hcl: plans against a mock provider (no
#     credential, no cloud API) of the module's own logic, such as recovery
#     onto a retained data volume (milestone M8). The test files live outside
#     the modules so that stack.zip, which carries all of terraform/oci, does
#     not ship them.
#   * `cfn-lint` on aws/cloudformation.yaml.
#   * `bicep build` on azure/main.bicep, which must equal the committed
#     azure/azuredeploy.json byte for byte (that file is compiler output).
#   * `packer init` + `packer validate` on digitalocean/packer.pkr.hcl (plugin
#     pinned to one version and one binary checksum, see the comment at that
#     step).
#
# `cloud-init schema` over the rendered user data is part of the Rust test
# (crates/ah-cloud-bootstrap/tests/cloud_launchers_validation.rs), which
# renders every provider's document; `just validate-cloud-launchers` runs both.
#
# `--minimum-providers` runs a different, slower check instead of the steps
# above: every terraform/<cloud> module (and the OCI stack's module/ as
# stack.zip lays it out) is copied, each `required_providers` constraint `>= X`
# is rewritten to the exact `= X` in the copy, and `tofu init` + `tofu
# validate` run against that oldest release the constraint admits, pinned and
# checksum-verified by its own lock file under provider-minimum-locks/. The
# default run validates against the release the module's lock file pins (the
# newest one when that lock was taken), so without this a declared minimum
# could name a release that lacks an attribute the module uses and nobody would
# see it. The recorded minimums are asserted by cloud_launchers_validation.rs
# (PROVIDER_MINIMUMS), which fails when a constraint is edited without
# re-running this.
#
# The tools come from the dev shell (nix/package-sets/tools.nix,
# `cloudLauncherValidators`). Work happens in a temporary copy so no
# .terraform directory lands in the repository and no lock file is rewritten.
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

# Provider downloads are pinned by lock files. Each module's
# .terraform.lock.hcl names one exact version per provider and the checksums of
# its release zips, and `-lockfile=readonly` makes `init` refuse to select a
# version other than the locked one or to accept a zip whose checksum differs
# (a replaced release). A plugin cache entry whose contents differ from the
# locked checksums is not used: `init` downloads the locked zip again and
# verifies that instead. `init` still checks the registry's signed SHA256SUMS
# too. A read-only init does NOT stop a provider
# that the lock lacks altogether from being downloaded: OpenTofu 1.11 resolves
# and installs the newest release first and only then refuses to record it. So
# tofu_validate also runs `init` under a CLI configuration whose
# provider_installation allows direct installation of exactly the providers the
# lock names (https://opentofu.org/docs/cli/config/config-file/#explicit-installation-method-configuration);
# any other provider has no installation method and fails before a download.
# The locks cover linux_amd64, linux_arm64, darwin_amd64 and darwin_arm64, the
# platforms this script runs on; on any other, `init` fails.
#
# The default locks pin the releases the default run validated on 2026-11-21
# (aws 6.73.0, google 8.12.0, azurerm 5.14.0, oci 9.14.0, hcloud 1.70.2,
# digitalocean 2.109.0). They were taken on 2026-12-19 by running, in a
# temporary copy of terraform/<cloud> whose constraint was rewritten to
# `= <version>`,
#   tofu providers lock -platform=linux_amd64 -platform=linux_arm64 \
#     -platform=darwin_amd64 -platform=darwin_arm64
# which downloads each platform's zip, verifies it against the registry's
# signed SHA256SUMS and records its checksums. To move a pin, do the same for
# the new version, copy the lock file it writes over terraform/<cloud>'s and
# re-run this script. The lock's `constraints` line then records that exact
# version (`constraints = "<version>"`) rather than the module's `>=`
# constraint; a read-only init accepts it (OpenTofu 1.11) because it checks the
# locked `version` against the module's own constraint.
#
# tofu_validate <dir>: init from the lock file in <dir> (never write it), then
# validate.
tofu_validate() {
  local lock="$1/.terraform.lock.hcl" locked cli_config
  [ -f "$lock" ] || {
    echo "$1: no .terraform.lock.hcl; providers are never resolved without one" >&2
    return 1
  }
  # `provider "<address>" {` heads each entry of the lock file.
  locked="$(sed -n 's/^provider "\([^"]*\)" {$/"\1",/p' "$lock" | tr -d '\n')"
  # An empty `include` list is no restriction at all, so a lock naming no
  # provider is refused here.
  [ -n "$locked" ] || {
    echo "$lock names no provider" >&2
    return 1
  }
  cli_config="$(mktemp "$work/tofu-cli-XXXXXX.tfrc")" || return 1
  printf 'provider_installation {\n  direct {\n    include = [%s]\n  }\n}\n' "$locked" >"$cli_config"
  TF_CLI_CONFIG_FILE="$cli_config" \
    tofu -chdir="$1" init -backend=false -input=false -no-color -lockfile=readonly >/dev/null &&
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

# The minimum run has its own lock files, provider-minimum-locks/<cloud>.terraform.lock.hcl,
# one per module (the OCI stack's module uses oci's): the default lock pins a
# newer release, which the rewritten `= X` constraint refuses. They are used
# the same way, read-only, so this run downloads only the pinned, checksummed
# oldest releases too. They were taken on 2026-12-19 with `tofu providers lock`
# (the four platforms above) in a copy of each module whose constraint was
# rewritten as pin_minimum does. When a declared minimum moves, re-take that
# module's minimum lock the same way, then run this mode and update
# PROVIDER_MINIMUMS in cloud_launchers_validation.rs.
#
# tofu_validate_minimum <module dir> <cloud>
tofu_validate_minimum() {
  pins="$(pin_minimum "$1")" || return 1
  echo "oldest admitted release: $pins"
  cp "$root/provider-minimum-locks/$2.terraform.lock.hcl" "$1/.terraform.lock.hcl" || return 1
  tofu_validate "$1" || return 1
  # The version the lock pinned and `init` installed: the read-only init fails
  # unless it satisfies the rewritten `= X`, so this is the exact minimum.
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
      tofu_validate_minimum "$work/oci-stack/module" oci
  }
  step "tofu validate OCI stack.zip module at the declared provider minimum" stack_minimum
  for cloud in aws gcp azure oci hetzner digitalocean; do
    step "tofu validate terraform/$cloud at the declared provider minimum" \
      tofu_validate_minimum "$copy/terraform/$cloud" "$cloud"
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

# tofu_test <cloud>: `tofu test` of terraform/<cloud> with
# terraform-tests/<cloud>.tftest.hcl, in a copy of its own (the default test
# directory is the module's tests/), initialised from the module's lock file as
# tofu_validate does. Every run of the file uses a mock provider, so nothing
# but the pinned provider download reaches the network.
tofu_test() {
  local dir="$work/tftest-$1"
  rm -rf "$dir"
  cp -r "$copy/terraform/$1" "$dir" &&
    mkdir -p "$dir/tests" &&
    cp "$copy/terraform-tests/$1.tftest.hcl" "$dir/tests/" &&
    tofu_validate "$dir" >/dev/null &&
    tofu -chdir="$dir" test -no-color
}
for cloud in aws gcp azure oci hetzner digitalocean; do
  step "tofu test terraform/$cloud (terraform-tests/$cloud.tftest.hcl)" tofu_test "$cloud"
done

# The OCI stack exactly as the release script builds it. Its root names the
# provider's source (oracle/oci) but no version: the one version constraint is
# module/versions.tf's, so terraform/oci's lock file is the root's too.
# stack.zip carries that file only as module/.terraform.lock.hcl (every file of
# terraform/oci goes into module/), where OpenTofu does not read it (only the
# root directory's lock is read), so it is placed at the extracted root here.
stack_zip() {
  python3 -I "$copy/release/build_release_artifacts.py" --tag unreleased --out "$work/release" >/dev/null &&
    python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
      "$work/release/stack.zip" "$work/oci-stack" &&
    cp "$copy/terraform/oci/.terraform.lock.hcl" "$work/oci-stack/.terraform.lock.hcl" &&
    tofu_validate "$work/oci-stack"
}
step "tofu validate OCI stack.zip root" stack_zip

step "cfn-lint aws/cloudformation.yaml" cfn-lint "$copy/aws/cloudformation.yaml"

bicep_matches_committed() {
  (cd "$copy/azure" && bicep build main.bicep --outfile "$work/azuredeploy.json") &&
    cmp "$root/azure/azuredeploy.json" "$work/azuredeploy.json"
}
step "bicep build azure/main.bicep == azuredeploy.json" bicep_matches_committed

# The plugin is pinned twice. The template pins the version exactly
# (`= 1.4.2`), and `packer init` verifies the downloaded zip against the
# release's own SHA256SUMS file (Packer 1.15 has no lock file and no way to
# state a checksum in the template). That file comes from the same release as
# the zip, so on its own it does not stop a replaced release: this script
# therefore also compares the SHA-256 of the installed plugin binary with the
# value below, taken on 2026-11-21 from the v1.4.2 release zips (each zip first
# verified against that release's SHA256SUMS). To move the pin: change the
# version in packer.pkr.hcl and PACKER_PLUGIN_VERSION here, download the
# release zips of the four platforms, verify them against SHA256SUMS, extract
# the binaries and replace the four hashes; cloud_launchers_validation.rs
# fails while the template, the version here and these hashes disagree.
#
# `packer init` asks the GitHub API for the plugin's releases, which rate-limits
# anonymous callers (HTTP 403 with a reset time): export PACKER_GITHUB_API_TOKEN
# (a GitHub token, not a cloud credential; `gh auth token` gives one) to raise
# the limit. The Droplet token below is a placeholder: the digitalocean builder
# refuses to validate without one, and nothing is built.
PACKER_PLUGIN_VERSION=1.4.2
packer_plugin_binary_sha256() {
  case "$(uname -s)_$(uname -m)" in
  Linux_x86_64) echo "linux_amd64 bcc5cf9909e1903a96e728ab62866c57b45d877e16712307b40c222b635b54a7" ;;
  Linux_aarch64) echo "linux_arm64 532d8481df7629a48031bbef9480d6d5ab38ffed4ff0ee13297f19805c288695" ;;
  Darwin_x86_64) echo "darwin_amd64 1f83c93c0f6f1b8d390effca3326e172e0478c3b417fe97269f009116edc4829" ;;
  Darwin_arm64) echo "darwin_arm64 8438c12a8678988a08b2e46e5ed824e533b73df20a172b609dda8960862b0c79" ;;
  *) return 1 ;;
  esac
}

# The plugin binary Packer installed must be the pinned one.
verify_packer_plugin() {
  local platform want file got
  read -r platform want < <(packer_plugin_binary_sha256) || {
    echo "no pinned plugin checksum for $(uname -s) $(uname -m)" >&2
    return 1
  }
  file="$PACKER_PLUGIN_PATH/github.com/digitalocean/digitalocean/packer-plugin-digitalocean_v${PACKER_PLUGIN_VERSION}_x5.0_${platform}"
  [ -f "$file" ] || {
    echo "plugin binary not installed at $file" >&2
    return 1
  }
  got=$(python3 -I -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$file")
  [ "$got" = "$want" ] || {
    echo "plugin checksum mismatch: $file is $got, pinned $want" >&2
    return 1
  }
  echo "plugin binary sha256 matches the pin ($platform $want)"
}

packer_validate() {
  # A plugin directory of our own (not Packer's default one, so no plugin of
  # another version can satisfy the pin), kept between runs: once the pinned
  # plugin is installed `packer init` makes no GitHub API call, so the step is
  # not at the mercy of the anonymous rate limit (60 requests an hour per
  # address, shared by every run on the host). The checksum below is checked on
  # every run, so a tampered cache fails. Set PACKER_PLUGIN_PATH to use another
  # directory, for example an empty one to force a fresh download.
  #
  # The default is under $HOME, not under XDG_CACHE_HOME: scripts/run-test-suite.sh
  # (every `just test-*` recipe, and with it the Rust tests that run this
  # script) points XDG_CACHE_HOME at a fresh directory per run so that tests do
  # not share state, which would make every test run a cold download and put it
  # back at the mercy of the GitHub rate limit. This is a download cache keyed
  # by the pinned version and verified against the pinned hash, like
  # ~/.cache/ah/cargo-target for build output.
  export PACKER_PLUGIN_PATH="${PACKER_PLUGIN_PATH:-$HOME/.cache/agent-harbor/packer-plugins}"
  mkdir -p "$PACKER_PLUGIN_PATH"
  packer init "$copy/digitalocean" &&
    verify_packer_plugin &&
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
