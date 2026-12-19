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
#   clippy_depinfo_workaround_env "<its target directory>"
#   env "${CLIPPY_DEPINFO_WORKAROUND_ENV[@]}" \
#     cargo clippy <cargo args> "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}"
#
# WORKAROUND (rustc and clippy 1.94.1, e408947bf 2026-03-25, the toolchain
# nix/package-sets/rust-toolchain.nix pins). Under `cargo clippy --no-deps`,
# clippy-driver compiles a workspace path dependency that is not the primary
# package with plain rustc callbacks (`RustcCallbacks` in rust-clippy's
# src/driver.rs). Those still record the clippy arguments in the crate's
# dep-info, keyed by clippy's pre-interned symbol `sym::CLIPPY_ARGS`, which is
# `PREDEFINED_SYMBOLS_COUNT + 5` (clippy_utils/src/sym.rs). Only the
# linting callbacks give the session clippy's extra symbols
# (`config.extra_symbols`), so in a plain session that index is whatever string
# the session happened to intern sixth after rustc's own symbols: a target cfg
# value or a cargo feature of that crate. Sources, at the pinned release:
# https://github.com/rust-lang/rust/blob/1.94.1/src/tools/clippy/src/driver.rs,
# https://github.com/rust-lang/rust/blob/1.94.1/src/tools/clippy/clippy_utils/src/sym.rs
# and `Interner` in
# https://github.com/rust-lang/rust/blob/1.94.1/compiler/rustc_span/src/symbol.rs.
# The dep-info then reads, for example,
#
#   # env-dep:macos=--no-deps__CLIPPY_HACKERY__-D__CLIPPY_HACKERY__warnings__CLIPPY_HACKERY__
#
# with `linux` or `macos` for a crate without features, and `64`, `32`, `128`,
# `gnu`, `little` or a feature name (`neovim`, `copilot-cli`) for others
# (issues/2026-12-15-clippy-records-clippy-args-under-names-other-than-linux-so-the-depinfo-workaround-misses-some-crates.org).
# cargo then finds that variable unset on every later run, marks the crate
# dirty (`ChangedEnv { var: "linux", .. }`) and re-checks it and every crate
# above it, every run: a warm 37-package pre-commit scope took 49-61 minutes
# (issues/2026-12-04-under-no-deps-clippy-records-clippy-args-as-linux-so-every-run-re-checks-path-dependencies.org).
#
# No fixed name covers every crate, so the hook reads the names from the
# dep-info its earlier runs left in the target directory and sets each one to
# exactly the recorded value, for its one `cargo clippy` only. A crate checked
# for the first time is checked anyway; from the next run on its variable is
# set and the crate stays fresh.
#
# REMOVE the workaround (the clippy_depinfo_workaround_* functions and the
# `env` prefix in the hook entry) once the pinned toolchain records
# `CLIPPY_ARGS` for non-primary crates. The `clippy-depinfo-workaround-check`
# hook (scripts/hooks/check-clippy-depinfo-workaround.sh) runs whenever the
# toolchain pin or this file changes and prints a WARNING when that is the
# case, or when the workaround no longer keeps a repeated run warm.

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

# The value the affected toolchain records for the hook's arguments.
CLIPPY_DEPINFO_WORKAROUND_VALUE="$(clippy_args_encoding "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}")"

# The awk program behind clippy_depinfo_recorded_names; the suffix it matches
# (`=<value>`) comes from the environment, because `awk -v` would expand
# backslashes in it.
CLIPPY_DEPINFO_NAMES_AWK='
  BEGIN { prefix = "# env-dep:"; suffix = ENVIRON["CLIPPY_DEPINFO_SUFFIX"] }
  index($0, prefix) == 1 && length($0) > length(prefix) + length(suffix) &&
    substr($0, length($0) - length(suffix) + 1) == suffix {
    name = substr($0, length(prefix) + 1, length($0) - length(prefix) - length(suffix))
    if (name != "CLIPPY_ARGS") print name
  }'

# clippy_depinfo_recorded_names <value> <dep-info file>...
#
# Prints every variable name the files record exactly <value> under
# (`# env-dep:<name>=<value>`), other than CLIPPY_ARGS itself, one per line in
# order of appearance; a name can repeat. rustc escapes `\`, newline and
# carriage return in dep-info names and values (`escape_dep_env` in
# rustc_interface's passes.rs); the hook's value has none of them.
clippy_depinfo_recorded_names() {
  local value="$1"
  shift
  [ "$#" -gt 0 ] || return 0
  CLIPPY_DEPINFO_SUFFIX="=$value" awk "$CLIPPY_DEPINFO_NAMES_AWK" "$@"
}

# clippy_depinfo_workaround_may_set <name>
#
# Succeeds when the workaround may set the variable <name> for cargo. The names
# this defect produces are interned cfg values and feature names: lower-case
# letters, digits, `_`, `-` and `.`. Anything else (an upper-case name such as
# a tool's configuration variable, one with `=` in it) is refused, and so are
# the lower-case proxy variables cargo and curl read and any name the
# environment already sets: overriding one could change what the build does,
# not just how cargo fingerprints it. A crate recorded under a refused name is
# re-checked on every run, as without the workaround.
# clippy_depinfo_workaround_env also refuses the names a crate or build script
# in the target directory is seen to read.
clippy_depinfo_workaround_may_set() {
  case "$1" in
  "" | [!a-z0-9]* | *[!a-z0-9_.-]* | *proxy) return 1 ;;
  esac
  ! printenv "$1" >/dev/null 2>&1
}

# The awk program behind clippy_depinfo_workaround_env. For every
# `# env-dep:` line of a dep-info file it prints `set<TAB><name>` when the line
# records exactly the suffix's value (`=<value>`) under a name other than
# CLIPPY_ARGS, and `read<TAB><name>` when it records the name unset or with a
# value that is not a clippy argument encoding (no `__CLIPPY_HACKERY__`): that
# is a crate reading the variable with `env!`, `option_env!` or
# `tracked_env::var`. For a build script's `output` file it prints
# `read<TAB><name>` for each `cargo:rerun-if-env-changed=<name>` (or
# `cargo::`) line: the script reads that variable when it runs. A crate that
# read one of the names while the workaround set it records the workaround's
# value, so it cannot be told from the defect; the names are cfg values and
# feature names, which nothing is known to read.
CLIPPY_DEPINFO_WORKAROUND_AWK='
  BEGIN { prefix = "# env-dep:"; suffix = ENVIRON["CLIPPY_DEPINFO_SUFFIX"] }
  index($0, prefix) == 1 {
    entry = substr($0, length(prefix) + 1)
    if (length(entry) > length(suffix) && substr(entry, length(entry) - length(suffix) + 1) == suffix) {
      name = substr(entry, 1, length(entry) - length(suffix))
      if (name != "CLIPPY_ARGS") print "set\t" name
    } else {
      eq = index(entry, "=")
      if (eq == 0) print "read\t" entry
      else if (index(substr(entry, eq + 1), "__CLIPPY_HACKERY__") == 0) print "read\t" substr(entry, 1, eq - 1)
    }
    next
  }
  /^cargo::?rerun-if-env-changed=/ { sub(/^cargo::?rerun-if-env-changed=/, ""); print "read\t" $0 }'

# clippy_depinfo_workaround_env <target directory> [<value>]
#
# Reads the dep-info files a dev-profile clippy run leaves in <target
# directory> (`<profile dir>/deps/*.d` for the crates, `<profile
# dir>/build/*/*.d` for their build scripts, for the host and for any
# `--target` triple), and the `output` files of the build scripts that ran
# (`<profile dir>/build/*/output`), and sets
#
#   CLIPPY_DEPINFO_WORKAROUND_ENV      one `<name>=<value>` per distinct name
#                                      the dep-info records <value> under, for
#                                      `env`
#   CLIPPY_DEPINFO_WORKAROUND_REFUSED  the names among them the workaround may
#                                      not set: those
#                                      clippy_depinfo_workaround_may_set
#                                      refuses, and those a crate or build
#                                      script there reads (see
#                                      CLIPPY_DEPINFO_WORKAROUND_AWK)
#
# Both are sorted by name. <value> defaults to CLIPPY_DEPINFO_WORKAROUND_VALUE.
# A missing or empty target directory leaves both arrays empty. Reading ~9,000
# dep-info files takes about a second.
clippy_depinfo_workaround_env() {
  local target="$1" value="${2-$CLIPPY_DEPINFO_WORKAROUND_VALUE}" profile kind name
  local -a profiles=()
  CLIPPY_DEPINFO_WORKAROUND_ENV=()
  CLIPPY_DEPINFO_WORKAROUND_REFUSED=()
  for profile in "$target/debug" "$target"/*/debug; do
    if [ -d "$profile" ]; then profiles+=("$profile"); fi
  done
  [ "${#profiles[@]}" -gt 0 ] || return 0
  while IFS=$'\t' read -r kind name; do
    if [ "$kind" = set ] && clippy_depinfo_workaround_may_set "$name"; then
      CLIPPY_DEPINFO_WORKAROUND_ENV+=("$name=$value")
    else
      CLIPPY_DEPINFO_WORKAROUND_REFUSED+=("$name")
    fi
  done < <(
    for profile in "${profiles[@]}"; do
      find "$profile/deps" -maxdepth 1 -type f -name '*.d' -print0 2>/dev/null
      find "$profile/build" -mindepth 2 -maxdepth 2 -type f \( -name '*.d' -o -name output \) -print0 2>/dev/null
    done | CLIPPY_DEPINFO_SUFFIX="=$value" xargs -0 awk "$CLIPPY_DEPINFO_WORKAROUND_AWK" | LC_ALL=C sort -u |
      awk -F '\t' '
        $1 == "read" { readers[$2] = 1; next }
        { recorded[$2] = 1 }
        END { for (name in recorded) print ((name in readers) ? "read" : "set") "\t" name }' |
      LC_ALL=C sort -t "$(printf '\t')" -k2,2
  )
}
