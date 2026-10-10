#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build the WPF computer-use fixture (fixtures/computer-use/wpf).
#
# One build path, three callers: `just computer-use-wpf-fixture-build`, the
# fixture smoke suite
# (tests/computer-use/smoke_all_fixture_apps_build_and_match_golden_contracts.sh),
# and a developer at a prompt.  The AppKit fixture's build is spelled inline in
# the smoke suite because it is one `clang` invocation; this one needs an SDK
# lookup, a path-flavour conversion and an out-of-tree output directory, and
# duplicating that into every caller is how the two copies start to differ.
#
# `dotnet` comes from the Reprobuild dev environment, which `repro.nim`
# declares (`dotnet-sdk >=10`) and `just`'s `windows-shell` activates.  There
# is deliberately no fallback that downloads or installs an SDK: an ad-hoc
# installer pins nothing, and the repository already rejects that pattern for
# `appium driver install mac2`.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FIXTURE_DIR="$REPO_ROOT/fixtures/computer-use/wpf"
OUT_DIR="${AH_WPF_FIXTURE_OUT:-$REPO_ROOT/target/computer-use/wpf-fixture}"
CONFIG="${AH_WPF_FIXTURE_CONFIG:-Release}"

case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) ;;
*)
  echo "error: the WPF fixture is a Windows application; this host is $(uname -s)." >&2
  echo "       Build it on a Windows host, under \`repro exec\`." >&2
  exit 2
  ;;
esac

if ! command -v dotnet >/dev/null 2>&1; then
  echo "error: \`dotnet\` is not on PATH." >&2
  echo "       It is provisioned by the Reprobuild dev environment; run this" >&2
  echo "       through \`just computer-use-wpf-fixture-build\` or inside" >&2
  echo "       \`repro exec\`.  Do not install an SDK by hand: the pin lives in" >&2
  echo "       repro.nim." >&2
  exit 127
fi

# MSBuild is a native Windows process and does not understand the POSIX-flavour
# paths this shell hands out.  `cygpath` ships with the Git-for-Windows and
# MSYS2 bash that run this script; if some other bash is in play, pass the
# paths through untouched rather than mangling them.
to_win() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -w "$1"
  else
    printf '%s' "$1"
  fi
}

mkdir -p "$OUT_DIR"

# Output *and* intermediates go outside the fixture directory.  `fixtures/` is
# source that five suites read; a build that drops `bin/` and `obj/` into it
# makes "the fixture's files" mean two different things depending on whether
# anyone has built it.
dotnet build "$(to_win "$FIXTURE_DIR/Fixture.csproj")" \
  --configuration "$CONFIG" \
  --output "$(to_win "$OUT_DIR")" \
  -p:BaseIntermediateOutputPath="$(to_win "$OUT_DIR/obj")\\" \
  --nologo

if [[ ! -f "$OUT_DIR/Fixture.exe" ]]; then
  echo "error: build reported success but produced no Fixture.exe in $OUT_DIR" >&2
  exit 1
fi

echo "WPF fixture built: $OUT_DIR/Fixture.exe"
