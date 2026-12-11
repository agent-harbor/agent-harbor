# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words doas dearmor
# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# (SC2034: out, rc and calls are read by the sourcing tests; SC2154: root and
# work are set by them.)
#
# A faked host for the install script's tests (tests/install-script-*-test).
#
# The installer (install/, and the bundle scripts/bundle-install-script.sh
# makes of it) is run unchanged, as a real process, under dash, busybox sh or
# bash. Only the host is faked:
#
# - /etc/os-release is a fixture, passed through OS_RELEASE_FILE (the
#   installer's one test seam for distribution detection);
# - PATH is closed: a directory holding the host's harmless tools (coreutils,
#   grep, sed, ...) and FAKES for every tool that would change the system or
#   reach the network: the package managers (apt-get, dpkg-query, dnf, yum, rpm,
#   pacman, pacman-key, apk), sudo, doas, gpg, curl and wget, and macOS's
#   brew, hdiutil and sysctl;
# - `uname` is a fake that says Linux x86_64 unless the test asks for another
#   machine (FAKE_UNAME_S, FAKE_UNAME_M): the route depends on the machine, and
#   the tests must not depend on the one they run on;
# - `id` is a fake that reports an unprivileged user (uid 1000), so the
#   installer always routes its changes through the fake sudo. A test run as
#   root (a CI container) would otherwise run the plan's `mkdir` and `tee` for
#   real, on the host's /etc.
#
# Mock justification (Code Quality Guidelines, "mocks must be justified"): the
# property under test is which commands the installer issues, in which order,
# on which distribution, and that --dry-run issues none. The real tools would
# install packages on, or change the configuration of, the machine running the
# tests, which must never happen, and real distributions cannot be selected on
# one host without containers. The unmocked counterpart is the end-to-end run
# of the bundle in real distribution containers against real repositories
# (scripts/verify-install-script-e2e.sh, ci.yml "Verify the install script").
#
# Every fake appends one line to $FAKE_LOG:
#   "MUT <tool> <args>"  a call that would change the system;
#   "Q <tool> <args>"    a read-only query (dpkg-query, rpm -q, apk info, pacman -Q,
#                        pacman -Qqo, gpg --show-keys);
#   "NET <tool> <args>"  a download;
#   "RUN <tool> <args>"  an installed Agent Harbor command being verified.
# sudo and doas record "MUT sudo <args>" and run the command only when it is
# itself a fake (so `sudo apt-get install` reaches the fake apt-get, while
# `sudo tee /etc/...` writes nothing); a recorded tee or gpg consumes its stdin
# into the log, as the real one would read it.
#
# Behaviour knobs, read by the fakes from the environment:
#   FAKE_MISSING    space-separated packages the package-manager queries
#                   report as not installed (default: none);
#   FAKE_INSTALLED  space-separated Agent Harbor packages (agent-harbor,
#                   agent-harbor-cli, agent-harbor-fs) the queries report as
#                   installed. These three are not installed unless listed: the
#                   faked host has no Agent Harbor until a test says so;
#   FAKE_INSTALLED_VERSION  the version the queries report for them
#                   (default: 0.6.16-1);
#   FAKE_BROKEN     space-separated installed commands (ah, oq, ...) that record
#                   their run, then fail with exit status 1;
#   FAKE_UNAME_S, FAKE_UNAME_M  what `uname -s` and `uname -m` say (default:
#                   Linux and x86_64, whatever the machine running the tests is);
#   FAKE_INSTALLS   space-separated commands a package install creates
#                   (default: "ah oq agentharborfs-fuse agent-harbor-gui");
#                   agent-harbor-gui is the Electron app's launcher, created
#                   under $AH_ACTIVATED_ROOT/opt/agent-harbor/electron/ (the
#                   installer's test override of /var/lib/agent-harbor/current,
#                   which ish_run points at ${work}/activated), not on PATH;
#   FAKE_REAL_BASH  the bash `apk add bash` links into the fake PATH;
#   FAKE_READS_STDIN  non-empty: the installed commands read all of their stdin
#                   (as a program that prompts might), to show the installer
#                   gives them none of its own input;
#   FAKE_NET_404    space-separated URL substrings: a curl or wget whose
#                   arguments contain one fails as on HTTP 404 (curl -f exits
#                   22, wget 8), after recording the request. Otherwise a
#                   download serves BIN/.served/<last URL segment> when that
#                   file exists (ish_make_bin puts the stand-in Alpine key
#                   there), else the line "fake key material"; it is written
#                   to the file given with curl -o or wget -O, else to stdout;
#   FAKE_FAILS      space-separated tool names (apt-get, dnf, ...) that record
#                   their call, then fail with exit status 100;
#   FAKE_KEYRING_FPRS  space-separated fingerprints `gpg --show-keys` reports
#                   for a downloaded keyring (default: the keys committed in
#                   packaging/keys/, which the installer pins);
#   FAKE_KEYRING_OWNED  non-empty: `dpkg-query -S`, `rpm -qf`, `pacman -Qqo`
#                   and `apk info --who-owns` report the keyring files as owned
#                   by the format's keyring package from the start (a re-run).
#                   Otherwise they are owned once an install named that package
#                   (apt-get, dnf or yum agent-harbor-archive-keyring, pacman -S
#                   agent-harbor-keyring, apk add agent-harbor-keys);
#   FAKE_KEYRING_OWNER  the package those queries name as the owner (default:
#                   the format's keyring package).
#
# The bundle the tests run (ish_bundle) pins the keys of ish_keys_dir: the
# OpenPGP keys of packaging/keys/ and the stand-in Alpine key of
# tests/fixtures/apk-keys/, whose bytes the fake download serves at
# keys/<name>. packaging/keys/apk/ holds no key until the production key is
# minted, and a bundle of it refuses the APK route; the tests that check that
# bundle it with `ish_bundle DIR "${root}/packaging/keys"`.
#
# Source this file after setting `root` (the repository root) and `work` (a
# scratch directory the caller removes).

# ish_make_bin DIR [OMIT...]: populate DIR as a closed PATH. Every fake is
# created except the tools named in OMIT; the word "bash" in OMIT also leaves
# out the host's bash.
ish_make_bin() {
  local dir="$1" tool found
  shift
  local omit=" $* "
  mkdir -p "$dir"
  cat >"${dir}/.fake-tool" <<'FAKE'
#!/bin/sh
# ah-install-fake: see tests/lib/install-script-harness.sh
name="$(basename "$0")"
bin="$(dirname "$0")"
log="${FAKE_LOG:?}"
is_missing() {
  case " ${FAKE_MISSING:-} " in *" $1 "*) return 0 ;; esac
  case "$1" in
  agent-harbor | agent-harbor-cli | agent-harbor-fs)
    case " ${FAKE_INSTALLED:-} " in *" $1 "*) return 1 ;; esac
    return 0
    ;;
  esac
  return 1
}
version="${FAKE_INSTALLED_VERSION:-0.6.16-1}"
# The keyring package's ownership of its file: a marker beside the log, which
# ish_run removes before each run.
owned_marker="$(dirname "$log")/keyring-owned"
keyring_owned() { [ -n "${FAKE_KEYRING_OWNED:-}" ] || [ -e "$owned_marker" ]; }
last_arg() { for a in "$@"; do :; done; printf '%s' "${a:-}"; }
fails() { case " ${FAKE_FAILS:-} " in *" $name "*) return 0 ;; esac; return 1; }
not_found() {
  for pattern in ${FAKE_NET_404:-}; do
    case "$*" in *"$pattern"*) return 0 ;; esac
  done
  return 1
}
create_installed() {
  for c in ${FAKE_INSTALLS-ah oq agentharborfs-fuse agent-harbor-gui}; do
    if [ "$c" = agent-harbor-gui ]; then
      mkdir -p "${AH_ACTIVATED_ROOT:?}/opt/agent-harbor/electron"
      : >"${AH_ACTIVATED_ROOT}/opt/agent-harbor/electron/agent-harbor-gui"
      continue
    fi
    printf '#!/bin/sh\nprintf "RUN %%s %%s\\n" "%s" "$*" >>"${FAKE_LOG:?}"\n[ -z "${FAKE_READS_STDIN:-}" ] || cat >/dev/null\ncase " ${FAKE_BROKEN:-} " in *" %s "*) exit 1 ;; esac\nprintf "%s 0.0.0-fake\\n"\n' "$c" "$c" "$c" >"${bin}/${c}"
    chmod +x "${bin}/${c}"
  done
}
case "$name" in
sudo | doas)
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  [ "$1" = "-v" ] && exit 0
  if [ -f "${bin}/$1" ] && grep -q 'ah-install-fake' "${bin}/$1" 2>/dev/null; then
    cmd="$1"
    shift
    exec "${bin}/${cmd}" "$@"
  fi
  case "$1" in tee | gpg) sed 's/^/  | /' >>"$log" ;; esac
  exit 0
  ;;
dpkg-query)
  pkg="$(last_arg "$@")"
  printf 'Q %s %s\n' "$name" "$*" >>"$log"
  if [ "$1" = "-S" ]; then
    keyring_owned || exit 1
    printf '%s: %s\n' "${FAKE_KEYRING_OWNER:-agent-harbor-archive-keyring}" "$pkg"
    exit 0
  fi
  is_missing "$pkg" && exit 1
  case "$*" in
  *'${Version}'*) printf '%s' "$version" ;;
  *) printf 'install ok installed' ;;
  esac
  exit 0
  ;;
rpm)
  if [ "$1" = "-qf" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    keyring_owned || exit 1
    printf '%s\n' "${FAKE_KEYRING_OWNER:-agent-harbor-archive-keyring}"
    exit 0
  fi
  if [ "$1" = "-q" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    is_missing "$(last_arg "$@")" && exit 1
    case "$*" in *--qf*) printf '%s' "$version" ;; esac
    exit 0
  fi
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  exit 0
  ;;
pacman)
  if [ "$1" = "-Q" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    is_missing "$2" && exit 1
    printf '%s %s\n' "$2" "$version"
    exit 0
  fi
  if [ "$1" = "-Qqo" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    keyring_owned || { echo "error: No package owns $2" >&2; exit 1; }
    printf '%s\n' "${FAKE_KEYRING_OWNER:-agent-harbor-keyring}"
    exit 0
  fi
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  case "$1" in -S*) case " $* " in *" tmux "*) create_installed ;; esac ;; esac
  case "$1" in -S*) case " $* " in *" agent-harbor-keyring "*) : >"$owned_marker" ;; esac ;; esac
  exit 0
  ;;
apk)
  if [ "$1" = "info" ] && [ "$2" = "-q" ] && [ "$3" = "--who-owns" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    keyring_owned || { echo "ERROR: $4: Could not find owner package" >&2; exit 1; }
    printf '%s\n' "${FAKE_KEYRING_OWNER:-agent-harbor-keys}"
    exit 0
  fi
  if [ "$1" = "info" ]; then
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    pkg="$(last_arg "$@")"
    is_missing "$pkg" && exit 1
    # `apk info -e -v PKG` prints PKG-VERSION, as apk's verbose_print_pkg does.
    case " $* " in *" -v "*) printf '%s-%s\n' "$pkg" "$version" ;; esac
    exit 0
  fi
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  if [ "$1" = "add" ]; then
    case " $* " in *" bash "*) ln -sf "${FAKE_REAL_BASH:?}" "${bin}/bash" ;; esac
    case " $* " in *" tmux "*) create_installed ;; esac
    case " $* " in *" agent-harbor-keys "*) : >"$owned_marker" ;; esac
  fi
  exit 0
  ;;
apt-get | dnf | yum)
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  fails && exit 100
  case " $* " in *" install "*" tmux "*) create_installed ;; esac
  case " $* " in *" install "*" agent-harbor-archive-keyring "*) : >"$owned_marker" ;; esac
  # Installing gnupg (gnupg2 on the RPM distributions) puts gpg on PATH.
  case " $* " in *" install "*" gnupg "* | *" install "*" gnupg2 "*) ln -sf .fake-tool "${bin}/gpg" ;; esac
  exit 0
  ;;
gpg)
  # `gpg --show-keys FILE` only reads: it prints a pub and an fpr record per
  # key (doc/DETAILS of GnuPG), here the keys FAKE_KEYRING_FPRS names.
  case " $* " in
  *" --show-keys "*)
    printf 'Q %s %s\n' "$name" "$*" >>"$log"
    for fpr in ${FAKE_KEYRING_FPRS-$(cat "${bin}/.pinned-fprs")}; do
      printf 'pub:-:4096:1:%s:1796676075:::-:::scSC::::::23::0:\nfpr:::::::::%s:\n' "$fpr" "$fpr"
    done
    exit 0
    ;;
  esac
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  cat >/dev/null
  exit 0
  ;;
curl | wget)
  printf 'NET %s %s\n' "$name" "$*" >>"$log"
  if not_found "$@"; then
    [ "$name" = curl ] && exit 22
    exit 8
  fi
  # The output file (curl -o FILE, wget -O FILE; - is stdout) and the URL,
  # the last argument.
  out="-" prev=""
  for a in "$@"; do
    case "$prev" in -o | -O) out="$a" ;; esac
    prev="$a"
  done
  served="${bin}/.served/$(basename "$(last_arg "$@")")"
  if [ "$out" = "-" ]; then
    if [ -f "$served" ]; then cat "$served"; else printf 'fake key material\n'; fi
  elif [ -f "$served" ]; then
    cp "$served" "$out"
  else
    printf 'fake key material\n' >"$out"
  fi
  exit 0
  ;;
uname)
  case "${1:-}" in
  -m) echo "${FAKE_UNAME_M:-x86_64}" ;;
  *) echo "${FAKE_UNAME_S:-Linux}" ;;
  esac
  exit 0
  ;;
id)
  case "$*" in
  -u) echo 1000 ;;
  -un) echo ah-test ;;
  *) echo 'uid=1000(ah-test) gid=1000(ah-test) groups=1000(ah-test)' ;;
  esac
  exit 0
  ;;
*)
  printf 'MUT %s %s\n' "$name" "$*" >>"$log"
  exit 0
  ;;
esac
FAKE
  chmod +x "${dir}/.fake-tool"
  # The fingerprints the installer pins: the key files' names in packaging/keys/.
  find "${root}/packaging/keys" -maxdepth 1 -name '*.asc' -exec basename {} .asc \; | tr '\n' ' ' >"${dir}/.pinned-fprs"
  # What a download serves at keys/<name>: the stand-in Alpine key, which
  # ish_keys_dir pins.
  mkdir -p "${dir}/.served"
  cp "${root}"/tests/fixtures/apk-keys/*.rsa.pub "${dir}/.served/"
  for tool in id uname sudo doas apt-get dpkg-query dnf yum rpm pacman pacman-key apk gpg curl wget brew hdiutil sysctl; do
    case "$omit" in *" ${tool} "*) continue ;; esac
    ln -sf .fake-tool "${dir}/${tool}"
  done
  # The host's harmless tools. `env -i` runs leave nothing else on PATH: a real
  # `ah`, `nix` or package manager on the host would change the route taken.
  for tool in bash env sed awk grep find mktemp head tail tr cat dirname basename ls rm mkdir \
    date cut sort wc xargs tee readlink cp mv chmod ln stat touch uniq cmp diff expr sleep sha256sum; do
    case "$omit" in *" ${tool} "*) continue ;; esac
    [ -e "${dir}/${tool}" ] && continue
    found="$(command -v "$tool" 2>/dev/null || true)"
    case "$found" in /*) ln -s "$found" "${dir}/${tool}" ;; esac
  done
}

# ish_os_release FILE KEY=VALUE...: write an os-release fixture.
ish_os_release() {
  local file="$1" kv
  shift
  : >"$file"
  for kv in "$@"; do
    printf '%s="%s"\n' "${kv%%=*}" "${kv#*=}" >>"$file"
  done
}

# ish_keys_dir: a trusted keys directory for the tests' bundles, created once
# under $work: packaging/keys/'s OpenPGP key files, and in apk/ the stand-in
# Alpine key of tests/fixtures/apk-keys/ (packaging/keys/apk/ holds none until
# the production key is minted). Prints its path.
ish_keys_dir() {
  local dir="${work:?}/ish-keys"
  if [ ! -d "$dir" ]; then
    mkdir -p "${dir}/apk"
    cp "${root}"/packaging/keys/*.asc "${dir}/"
    cp "${root}"/tests/fixtures/apk-keys/*.rsa.pub "${dir}/apk/"
  fi
  printf '%s\n' "$dir"
}

# ish_bundle DIR [KEYS_DIR]: bundle install/ into DIR (DIR/install.sh), pinned
# to KEYS_DIR's keys (default: ish_keys_dir). Returns the bundler's status;
# its output goes to $log.
ish_bundle() {
  "${root}/scripts/bundle-install-script.sh" --keys-dir "${2:-$(ish_keys_dir)}" "$1" >>"${log:?}" 2>&1
}

# ish_run BIN OS_RELEASE HOW SCRIPT [ARGS...]: run SCRIPT in the faked host
# with a fresh $FAKE_LOG. AH_INSTALL_KEYS_DIR points a source-tree run of
# install/ at ish_keys_dir, so it pins what the tests' bundle pins. HOW is `stdin:<shell>` (the shell reads the script on
# stdin, as `curl ... | sh` does) or `file:<shell>` (`<shell> SCRIPT ARGS`).
# Extra environment for the run goes in the array ISH_ENV. Sets out (stdout and
# stderr), rc and calls (the fakes' log).
ISH_ENV=()
out="" rc=0 calls=""
ish_run() {
  local bin="$1" osr="$2" how="$3" script="$4" sh_cmd
  shift 4
  # The shell by absolute path ("busybox sh" is two words): PATH is closed.
  read -ra sh_cmd <<<"${how#*:}"
  sh_cmd[0]="$(command -v "${sh_cmd[0]}")"
  # Every run gets its own session, so it has no controlling terminal even
  # when the test runs in one: a confirmation prompt then cannot block, and
  # the "no terminal" behaviour is what is tested (setsid(1), util-linux).
  sh_cmd=("$(command -v setsid)" -w "${sh_cmd[@]}")
  : >"${work}/fake.log"
  rm -f "${work}/keyring-owned"
  case "$how" in
  stdin:*)
    out="$(env -i PATH="$bin" HOME="${work}/home" NO_COLOR=true OS_RELEASE_FILE="$osr" \
      FAKE_LOG="${work}/fake.log" FAKE_REAL_BASH="$(command -v bash)" AH_ACTIVATED_ROOT="${work}/activated" \
      AH_INSTALL_KEYS_DIR="$(ish_keys_dir)" "${ISH_ENV[@]}" \
      "${sh_cmd[@]}" -s -- "$@" <"$script" 2>&1)"
    rc=$?
    ;;
  file:*)
    out="$(env -i PATH="$bin" HOME="${work}/home" NO_COLOR=true OS_RELEASE_FILE="$osr" \
      FAKE_LOG="${work}/fake.log" FAKE_REAL_BASH="$(command -v bash)" AH_ACTIVATED_ROOT="${work}/activated" \
      AH_INSTALL_KEYS_DIR="$(ish_keys_dir)" "${ISH_ENV[@]}" \
      "${sh_cmd[@]}" "$script" "$@" </dev/null 2>&1)"
    rc=$?
    ;;
  esac
  calls="$(cat "${work}/fake.log")"
  {
    printf '$ [%s] %s %s (os-release %s, env %s) -> exit %s\n' "$how" "${script#"$root"/}" "$*" \
      "$(tr '\n' ' ' 2>/dev/null <"$osr")" "${ISH_ENV[*]}" "$rc"
    printf '%s\n--- calls:\n%s\n---\n' "$out" "$calls"
  } >>"${log:?}"
}

# ish_run_tty BIN OS_RELEASE ANSWERS SHELL SCRIPT [ARGS...]: run `SHELL SCRIPT
# ARGS` in the faked host on a pseudo-terminal of its own (its controlling
# terminal, so /dev/tty opens), answering its [y/N] prompts with the
# comma-separated ANSWERS (tests/lib/install-script-tty.py). Sets out, rc and
# calls as ish_run does.
ish_run_tty() {
  local bin="$1" osr="$2" answers="$3" shell="$4" script="$5"
  shift 5
  : >"${work}/fake.log"
  rm -f "${work}/keyring-owned"
  python3 -I "${root}/tests/lib/install-script-tty.py" "$answers" 120 -- \
    "$(command -v env)" -i PATH="$bin" HOME="${work}/home" NO_COLOR=true OS_RELEASE_FILE="$osr" \
    FAKE_LOG="${work}/fake.log" FAKE_REAL_BASH="$(command -v bash)" AH_ACTIVATED_ROOT="${work}/activated" \
    AH_INSTALL_KEYS_DIR="$(ish_keys_dir)" "${ISH_ENV[@]}" \
    "$(command -v "$shell")" "$script" "$@" >"${work}/tty.out" 2>&1 </dev/null
  rc=$?
  # The terminal ends its lines with CR LF.
  out="$(tr -d '\r' <"${work}/tty.out")"
  calls="$(cat "${work}/fake.log")"
  {
    printf '$ [tty:%s answers %s] %s %s (os-release %s, env %s) -> exit %s\n' "$shell" "$answers" \
      "${script#"$root"/}" "$*" "$(tr '\n' ' ' 2>/dev/null <"$osr")" "${ISH_ENV[*]}" "$rc"
    printf '%s\n--- calls:\n%s\n---\n' "$out" "$calls"
  } >>"${log:?}"
}

# Result bookkeeping shared by the tests.
failures=0
checks=0
fail() {
  printf 'FAIL %s\n' "$1" >>"${log:?}"
  printf 'FAIL %s\n' "$1" >&2
  failures=$((failures + 1))
}
pass() { checks=$((checks + 1)); }

# expect_contains WHAT HAYSTACK NEEDLE / expect_lacks WHAT HAYSTACK NEEDLE
expect_contains() {
  case "$2" in
  *"$3"*) pass ;;
  *) fail "[$1] missing: $3" ;;
  esac
}
expect_lacks() {
  case "$2" in
  *"$3"*) fail "[$1] must not contain: $3" ;;
  *) pass ;;
  esac
}
expect_rc() { # expect_rc WHAT WANT
  if [ "$rc" -eq "$2" ]; then pass; else fail "[$1] exit $rc, want $2"; fi
}
# expect_no_changes WHAT: the run made no call that changes the system or
# downloads anything (read-only package queries are allowed).
expect_no_changes() {
  if printf '%s\n' "$calls" | grep -qE '^(MUT|NET|RUN) '; then
    fail "[$1] changed the system or downloaded: $(printf '%s\n' "$calls" | grep -E '^(MUT|NET|RUN) ' | head -n 3 | tr '\n' ';')"
  else
    pass
  fi
}

# ish_finish NAME SUMMARY: print the verdict and exit.
ish_finish() {
  if [ "$failures" -ne 0 ]; then
    printf '%s: %s of %s checks failed; log: %s\n' "$1" "$failures" "$((checks + failures))" "$log" >&2
    exit 1
  fi
  printf 'ok: %s checks: %s\n' "$checks" "$2"
}

# ish_need_shells: dash and busybox come from the dev shell (nix/devshell.nix).
ish_need_shells() {
  local s
  for s in dash busybox bash setsid; do
    if ! command -v "$s" >/dev/null 2>&1; then
      printf 'FAIL %s is not on PATH; run inside the dev shell (nix develop)\n' "$s" >&2
      exit 1
    fi
  done
}
