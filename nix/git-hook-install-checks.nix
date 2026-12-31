# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# checks.git-hook-install-real-tools: scripts/install-git-hooks.sh against the
# REAL prek and the REAL python pre-commit (specs/Repository-Git-Hooks.md).
#
# The dev shell carries prek but not python pre-commit, so the suite's classes
# that need a real tool skip where it is missing. This check pins both tools to
# this flake's nixpkgs and runs each such class in the sandbox:
#
#   * RealPrekFacetTests: the real prek, run by Agent Harbor's facet from
#     `<hooks>/<event>.d/`, finds its hook with `$0` there and runs the
#     configuration once; its real shim in the slot is recognised (K8) and
#     left for its owner, never adopted as unknown content.
#   * RealPreCommitShimTests: python pre-commit's real shim in the slot is
#     recognised (K4) and left for its owner.
#   * WorktreeLauncherTests: Agent Harbor's pinned launcher in a hooks
#     directory several work trees share runs each work tree's own
#     configuration with the real prek from its store path, and fails closed
#     by name; it skips where prek has no store path, which here is a failure.
#   * LauncherInstallTests: the installer writes that launcher into such a
#     directory, after its copy of the closure rows and the garbage-collection
#     root (a stub nix-store over a fixture state; the real store is never
#     touched), and writes nothing, naming why, where it cannot.
#   * PinnedLauncherTemplateTests: the launcher template's sha256, its
#     substitution, the closure rows' reader and the checker.
#
# Only these classes run here. The rest of the suite drives stub tools written
# with `#!/usr/bin/env` lines, which the sandbox cannot execute; it runs as the
# `verify-git-hook-install` pre-commit hook and `just test-git-hook-install`.
#
#   nix build .#checks.x86_64-linux.git-hook-install-real-tools

{ lib, ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      source = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          ../scripts/install-git-hooks.sh
          ../scripts/test_install_git_hooks.py
          ../scripts/hook_test_env.py
          ../scripts/hooks/facet-dispatcher-v1.sh
          ../scripts/hooks/facet-writer-lib.sh
          ../scripts/hooks/facet-bridge-v1.sh
          ../scripts/hooks/facet-superseded-v1.sh
          ../scripts/hooks/agent-harbor-prek-v1.sh
          ../scripts/hooks/agent-harbor-prek-v2.sh
          ../scripts/hooks/pinned-launcher-lib.sh
          ../hook-launchers
          ../scripts/fixtures/git-hook-facets
        ];
      };
    in
    {
      checks.git-hook-install-real-tools =
        pkgs.runCommand "git-hook-install-real-tools"
          {
            nativeBuildInputs = [
              pkgs.bash
              pkgs.coreutils
              pkgs.git-from-nixpkgs-agents
              pkgs.gnugrep
              pkgs.gnused
              pkgs.python3
              (import ./flock-only.nix { inherit pkgs; })
              pkgs.findutils
              pkgs.gawk
              pkgs.diffutils
            ];
            AH_TEST_REAL_PREK = lib.getExe pkgs.prek;
            AH_TEST_REAL_PRE_COMMIT = lib.getExe pkgs.pre-commit;
          }
          ''
            set -euo pipefail
            cp -r ${source} src
            chmod -R u+w src
            patchShebangs src/scripts/install-git-hooks.sh >/dev/null
            export HOME="$TMPDIR/home" AH_TEST_LOG_DIR="$TMPDIR/logs"
            mkdir -p "$HOME"
            cd src
            status=0
            python3 -m unittest -v \
              scripts.test_install_git_hooks.RealPrekFacetTests \
              scripts.test_install_git_hooks.RealPreCommitShimTests \
              scripts.test_install_git_hooks.WorktreeLauncherTests \
              scripts.test_install_git_hooks.LauncherInstallTests \
              scripts.test_install_git_hooks.PinnedLauncherTemplateTests \
              2>&1 | tee "$TMPDIR/unittest.out" || status=$?
            if [ "$status" -ne 0 ]; then
              cat "$TMPDIR"/logs/git-hook-install/*.log >&2 || true
              exit "$status"
            fi
            # A skipped class is not a pass: the tools must have been found.
            if grep -q 'skipped' "$TMPDIR/unittest.out"; then
              echo "FAIL: a real-tool class skipped; the real tools were not found" >&2
              exit 1
            fi
            touch "$out"
          '';
    };
}
