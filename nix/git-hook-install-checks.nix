# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# checks.git-hook-install-real-tools: scripts/install-git-hooks.sh against the
# REAL python pre-commit and the REAL prek.
#
# The dev shell carries prek but not python pre-commit, so the suite's classes
# that need python pre-commit skip there unless it happens to be on the
# caller's PATH, and every real-tool class skips on a machine without prek.
# This check pins both tools to this flake's nixpkgs and runs each such class
# in the sandbox:
#
#   * RealHookManagerClobberTests: python `pre-commit install` displaces the
#     Reprobuild dispatcher to `pre-commit.legacy`, prek's install would then
#     overwrite it (asserted by the class's control test), and the installer
#     must restore it so that a real `git commit` runs both prek's hook and the
#     managed hook. See "Keeping Reprobuild's dispatchers" in the script.
#   * RealPrekStrandedShimTests: prek's own shim stranded at `pre-push.legacy`
#     fails a real push (control), the installer repairs it, its scratch-dir
#     install writes prek's real path and ID, concurrent real installs strand
#     nothing, and combined short options (`-ft`, `-tf`) mean to the installer
#     what they mean to prek. See "Concurrent installs" in the script.
#   * RealPreCommitStrandedShimTests: python pre-commit's real shim in the slot
#     is recognised and replaced, not left at `.legacy` behind the wrapper, and
#     a commit runs the hook once.
#
# flock(1) is the dev shell's (nix/flock-only.nix), so the lock these classes
# take is the one a dev shell takes.
#
# Only these classes run here. The rest of the suite drives stub tools written
# with `#!/usr/bin/env` lines, which the sandbox cannot execute; it runs as the
# `git-hook-install` pre-commit hook and `just test-git-hook-install`.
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
              pkgs.git
              pkgs.gnugrep
              pkgs.gnused
              pkgs.python3
              (import ./flock-only.nix { inherit pkgs; })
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
              scripts.test_install_git_hooks.RealHookManagerClobberTests \
              scripts.test_install_git_hooks.RealPrekStrandedShimTests \
              scripts.test_install_git_hooks.RealPreCommitStrandedShimTests \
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
