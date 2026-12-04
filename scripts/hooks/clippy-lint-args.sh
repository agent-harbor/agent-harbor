# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The clippy hook's fixed clippy arguments, and the dep-info workaround derived
# from them. Sourced (never run) by the `clippy-entry` hook entry in
# .pre-commit-config.yaml and by scripts/hooks/check-clippy-depinfo-workaround.sh,
# so the arguments the hook lints with and the workaround value cannot drift
# apart: this file is their only definition.
#
# The hook runs
#
#   env "$CLIPPY_DEPINFO_WORKAROUND_VAR=$CLIPPY_DEPINFO_WORKAROUND_VALUE" \
#     cargo clippy <cargo args> "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}"
#
# WORKAROUND (rustc and clippy 1.94.1, e408947bf 2026-03-25, the toolchain
# nix/package-sets/rust-toolchain.nix pins). Under `cargo clippy --no-deps`,
# clippy-driver compiles a workspace path dependency that is not the primary
# package with plain rustc callbacks, and those record the clippy arguments in
# the crate's dep-info under the variable name `linux` instead of
# `CLIPPY_ARGS`:
#
#   # env-dep:linux=--no-deps__CLIPPY_HACKERY__-D__CLIPPY_HACKERY__warnings__CLIPPY_HACKERY__
#
# cargo then finds `linux` unset on every later run, marks that crate dirty
# (`ChangedEnv { var: "linux", .. }`) and re-checks it and every crate above it,
# every run: a warm 37-package pre-commit scope took 49-61 minutes.
# Setting `linux` to exactly the recorded value, for the hook's one
# `cargo clippy` only, makes the stale entry match, and a repeated run re-checks
# nothing. issues/2026-12-04-under-no-deps-clippy-records-clippy-args-as-linux-so-every-run-re-checks-path-dependencies.org
# has the diagnosis.
#
# REMOVE the workaround (the two CLIPPY_DEPINFO_WORKAROUND_* variables and the
# `env` prefix in the hook entry) once the pinned toolchain records
# `CLIPPY_ARGS` for non-primary crates. The `clippy-depinfo-workaround-check`
# hook (scripts/hooks/check-clippy-depinfo-workaround.sh) runs whenever the
# toolchain pin or this file changes and prints a WARNING when that is the
# case, or when the value below no longer matches what the toolchain records.

# Arguments of `cargo clippy` itself, before `--`. cargo-clippy takes
# `--no-deps` for clippy-driver and passes the rest to cargo.
CLIPPY_HOOK_CARGO_ARGS=(--no-deps)
# Arguments for clippy-driver, after `--`.
CLIPPY_HOOK_LINT_ARGS=(-D warnings)

# clippy_args_encoding <cargo clippy argv, without `clippy`>
#
# Prints the value cargo-clippy puts in CLIPPY_ARGS for that argv, which is the
# value clippy-driver records in dep-info: `--no-deps` (when it appears before
# `--`) first, then every argument after `--`, each followed by
# `__CLIPPY_HACKERY__`. This is `ClippyCmd::new` in rust-clippy's
# src/main.rs (https://github.com/rust-lang/rust-clippy/blob/master/src/main.rs).
clippy_args_encoding() {
  local arg after=0 encoding="" no_deps=""
  for arg in "$@"; do
    if [ "$after" = 1 ]; then
      encoding="${encoding}${arg}__CLIPPY_HACKERY__"
    elif [ "$arg" = -- ]; then
      after=1
    elif [ "$arg" = --no-deps ]; then
      no_deps="--no-deps__CLIPPY_HACKERY__"
    fi
  done
  printf '%s\n' "${no_deps}${encoding}"
}

# The name the affected toolchain records CLIPPY_ARGS under, and the value it
# records for the hook's arguments.
CLIPPY_DEPINFO_WORKAROUND_VAR=linux
CLIPPY_DEPINFO_WORKAROUND_VALUE="$(clippy_args_encoding "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}")"
