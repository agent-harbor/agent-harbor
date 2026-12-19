# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# gnupg_tool NAME: the path of the GnuPG program NAME (gpg, gpgv, gpgconf),
# for the repository and keyring scripts.
#
# The dev shell carries no GnuPG of its own; it carries rpm, whose rpmsign
# runs the GnuPG rpm was built with (`rpm --eval '%__gpg'`). So NAME is taken
# from the directory of the `gpg` on PATH when there is one (the release
# runner's, or a developer's), else from that GnuPG's directory, so that
# whichever gpg made a signature, a gpgv of the same installation checks it.
# Prints nothing and fails when neither has NAME.
gnupg_tool() {
  local name="$1" dir gpg
  for gpg in "$(command -v gpg 2>/dev/null || true)" "$(rpm --eval '%__gpg' 2>/dev/null || true)"; do
    [[ -n "$gpg" && -x "$gpg" ]] || continue
    dir="$(dirname "$gpg")"
    if [[ -x "${dir}/${name}" ]]; then
      printf '%s\n' "${dir}/${name}"
      return 0
    fi
  done
  return 1
}
