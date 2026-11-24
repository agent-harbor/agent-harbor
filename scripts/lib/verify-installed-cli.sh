# shellcheck shell=sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# verify_installed_cli PM PACKAGE: prove that an installed `agent-harbor`
# package works and is the package the release built. (`agent-harbor` is the
# only package that carries `ah`; the CLI-only package is retired: BPP-M2p,
# PKG-AREQ10.)
#
# For each of `ah` and `oq` it requires that:
#   1. /usr/bin/<cmd> exists and is executable, and is what PATH runs;
#   2. `<cmd> --version` succeeds and prints something;
#   3. the package manager names exactly PACKAGE as the owner of
#      /usr/bin/<cmd>. A same-named package that does not ship the file
#      (electron-builder's `agent-harbor` .rpm), a file that a script created
#      instead of the package, or a second owner all fail here.
#
# specs/Packaging.md § "Package Components": the nFPM `agent-harbor` package
# installs /usr/bin/ah and /usr/bin/oq in all four formats. The installer runs the same
# two commands (install/lib/common.sh, verify_commands).
#
# PM is the package manager whose database is asked:
#   dpkg    dpkg-query -S PATH            ("pkg: PATH", "a, b: PATH"; dpkg-query(1))
#   rpm     rpm -qf --queryformat ...     (one name per owner; rpm(8))
#   pacman  pacman -Qqo PATH              (one name per owner; pacman(8))
#   apk     apk info -q --who-owns PATH   (one name per owner; apk-info(8))
#
# It is POSIX sh, because Alpine's busybox ash sources it as well as bash.
# The release's repository checks mount it into their containers
# (scripts/verify-{apt,yum,arch,alpine}-repo.sh). It prints progress to
# stdout and errors to stderr, and returns non-zero on the first failure;
# it never exits the caller's shell.
#
# AH_VERIFY_BIN_DIR (default /usr/bin) is where the package puts the
# commands. Only the release contract test (tests/release-linux-repo-packages-test)
# sets it, to run this function against fakes.

# _ah_owners PM PATH: the packages that own PATH, one per line.
_ah_owners() {
  case "$1" in
  dpkg)
    # "agent-harbor: /usr/bin/ah", or "a, b: /usr/bin/ah" for two owners;
    # a Multi-Arch package is "name:arch". Only lines for exactly PATH count.
    dpkg-query -S "$2" 2>/dev/null | sed -n "s|^\(.*\): $2\$|\1|p" |
      sed 's/, /,/g' | tr ',' '\n' | sed 's/:.*$//'
    ;;
  rpm)
    # rpm prints "file PATH is not owned by any package" on stdout and exits 1.
    _ah_rpm_out="$(rpm -qf --queryformat '%{NAME}\n' "$2" 2>/dev/null)" &&
      printf '%s\n' "$_ah_rpm_out"
    ;;
  pacman) pacman -Qqo "$2" 2>/dev/null ;;
  apk) apk info -q --who-owns "$2" 2>/dev/null ;;
  *) return 2 ;;
  esac
}

verify_installed_cli() {
  _ah_pm="$1"
  _ah_pkg="$2"
  _ah_bin="${AH_VERIFY_BIN_DIR:-/usr/bin}"
  case "$_ah_pm" in
  dpkg | rpm | pacman | apk) ;;
  *)
    echo "ERROR: verify_installed_cli: unknown package manager '${_ah_pm}' (dpkg, rpm, pacman or apk)" >&2
    return 2
    ;;
  esac
  if [ -z "$_ah_pkg" ]; then
    echo "ERROR: verify_installed_cli: no package name given" >&2
    return 2
  fi

  for _ah_cmd in ah oq; do
    _ah_path="${_ah_bin}/${_ah_cmd}"
    if [ ! -x "$_ah_path" ]; then
      echo "ERROR: ${_ah_cmd} is not installed: ${_ah_path} is missing or not executable after installing ${_ah_pkg}" >&2
      return 1
    fi
    # The same file, not the same string: Arch (and Fedora 42+) make
    # /usr/sbin a symlink to /usr/bin and put it first on PATH. `-ef` is not
    # in POSIX test(1) but bash, dash and busybox ash all have it.
    _ah_resolved="$(command -v "$_ah_cmd" 2>/dev/null || true)"
    # shellcheck disable=SC3013 # -ef: every shell that sources this has it (above)
    if [ -z "$_ah_resolved" ] || ! [ "$_ah_resolved" -ef "$_ah_path" ]; then
      echo "ERROR: PATH runs '${_ah_resolved}' for ${_ah_cmd}, not the package's ${_ah_path}" >&2
      return 1
    fi

    if ! _ah_out="$("$_ah_path" --version 2>&1)"; then
      echo "ERROR: ${_ah_cmd} --version failed: ${_ah_out}" >&2
      return 1
    fi
    if [ -z "$_ah_out" ]; then
      echo "ERROR: ${_ah_cmd} --version printed nothing" >&2
      return 1
    fi
    echo "      ${_ah_cmd} --version: ${_ah_out}"

    # Joined with spaces, so that one owner reads as its bare name.
    _ah_owner="$(_ah_owners "$_ah_pm" "$_ah_path" | tr '\n' ' ' | sed 's/ *$//')"
    if [ "$_ah_owner" != "$_ah_pkg" ]; then
      echo "ERROR: ${_ah_path} is owned by '${_ah_owner}', not ${_ah_pkg} (${_ah_pm})" >&2
      return 1
    fi
    echo "      ${_ah_path} belongs to ${_ah_pkg}"
  done
  echo "      PASSED: ah and oq from ${_ah_pkg} work."
}
