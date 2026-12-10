#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pre-push gate: compile the sandbox crates for the static musl target the
# Linux release builds, and run their libc-facing unit tests against musl
# (the `sandbox-crates-musl` Nix check, nix/packages.nix). prek runs it only
# when the pushed range touches a sandbox crate, a crate they depend on, the
# lockfile, the Cargo configuration, the flake or the Nix build of the check
# (`files` in .pre-commit-config.yaml). scripts/hooks/test_sandbox_musl_trigger.py
# checks that pattern against the `cargo metadata` closure of the gated crates.
#
# The build is heavy (the workspace dependency graph for musl, and the WebUI
# bundle it embeds), so the push must be one it concerns
# (specs/Agents-Branch-Gates.md AGG-AREQ1, AGG-AREQ2): prek passes the
# matching paths of the pushed range, and scripts/hooks/push_scope.py skips a
# push of a branch registered with the landing queue (the queue's push of the
# merged batch runs the check) and a push whose matching paths all came from
# a merge of `agents`, not from the push's own change.
#
# Why: the release builds link against musl, and the libc crate does not
# define every glibc function for musl (`statx`, for one, only under
# `cfg(musl_v1_2_3)`). Code that passes every glibc gate could otherwise fail
# only in the release build.
set -euo pipefail

if [[ "$(uname -s)" != Linux ]]; then
  echo "check-sandbox-musl: skipped (the musl release target is Linux only)" >&2
  exit 0
fi

arch="$(uname -m)"
case "$arch" in
x86_64 | aarch64) ;;
*)
  echo "check-sandbox-musl: no musl release target for $arch; skipped" >&2
  exit 0
  ;;
esac

root="$(git rev-parse --show-toplevel)"
decision="$(python3 "$root/scripts/hooks/push_scope.py" sandbox-musl -- "$@")"
if [[ "$decision" != run ]]; then
  echo "check-sandbox-musl: $decision" >&2
  exit 0
fi
exec nix build "$root#checks.$arch-linux.sandbox-crates-musl" --no-link --print-out-paths
