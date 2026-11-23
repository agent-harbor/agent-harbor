#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Keep ONE Cargo target dir that several sessions build into at different
# revisions within a per-profile size cap, by pruning whole Cargo units, least
# recently used first, never one a live build, test or session uses; and, with
# --max-unused-days, prune every unit nobody has used in that many days,
# whatever the cap.
#
# WHY THIS EXISTS
# ---------------
# scripts/sweep-cargo-target-lru.sh bounds the shared cargo-target ROOT by
# evicting whole per-workspace target dirs. It cannot bound a single dir that
# is in use all day: on a fleet host on 2026-11-05 one dir, shared by four
# sessions each running scripts/run-test-suite.sh at its own revision, grew
# 142 -> 296 GB in 12 h. `debug/deps` held one set of test binaries per
# revision (`ah_rest_server` 62 times). Every checkout gets its own unit hashes
# for the workspace members (scripts/rustc-workspace-wrapper.sh is part of the
# hash), so every new worktree adds a full set, and nothing ever removes the
# old ones. Age does not help either: every revision is rebuilt within the day
# (issues/2026-10-20-neither-cargo-target-sweep-reclaims-the-space-the-fleet-loses.org).
#
# THE RULE (specs/Cargo-Target-Lifetime.md CTL-AREQ2..5;
# docs/contributors/Cargo-Target-Disk-Policy.md § 7)
# ----------------------------------------------------------------------------
#   1. Profile: every `<target>/<profile>` and `<target>/<triple>/<profile>`
#      dir that has a `.fingerprint/`. The cap (--cap) applies to each
#      profile's `deps/`, `build/`, `.fingerprint/`, `examples/` and
#      `incremental/` together.
#   2. Unit: the files that share a Cargo unit hash (`<name>-<16 hex>`):
#      `.fingerprint/<name>-<hash>/`, `build/<name>-<hash>/` and every
#      `deps/` and `examples/` file whose name carries `-<hash>`. A unit is
#      pruned whole, fingerprint first: Cargo treats a unit without its
#      fingerprint as never built and rebuilds it cleanly, so a run killed
#      half-way leaves nothing Cargo would trust. An `incremental/<crate>-<id>`
#      dir is its own entry: rustc names it by its stable crate id, which is
#      not Cargo's hash, and it is a pure cache.
#   3. Last use: Cargo writes nothing for a unit that is fresh, and access
#      times are not kept (`relatime`, ZFS `atime=off`). So a unit's last use
#      is the latest of
#        * the newest mtime among its files (fingerprints and dep-info are
#          rewritten whenever it is rebuilt);
#        * the last suite-end of a checkout that recorded it as used (below);
#        * the last use of any unit that depends on it, through the dependency
#          edges in its dependents' `.fingerprint/*/*.json`. That is what keeps
#          the dependency crates every revision shares, built once and never
#          rewritten, alive as long as anything that links them is.
#   4. Prune least recently used first, until the profile is within --cap.
#      Never pruned: a unit used within --min-age-minutes (60); a unit of a
#      suite that is still running (written since its use-stamp, or recorded by
#      its checkout's last suite, and everything those depend on); a unit with
#      a held file; a unit that contains a symlink.
#   5. Age (--max-unused-days=M, CTL-AREQ7), cargo-sweep style: also prune
#      every unit whose last use (rule 3) is M or more days old, within the cap
#      or not, with every protection of rule 4. On 2026-11-12 the fleet's live
#      dirs held `debug/deps` and `debug/build` entries unused for days, under
#      a cap they never reached (#692). Off by default here; the scheduled
#      entry point (scripts/prune-cargo-target-root.sh) passes 3.
#
# A run does not make the dir look built: the mtimes of the dirs whose entries
# it removes (the profile and its unit categories), and of the target dir when
# it creates its state dir there, are put back afterwards. The LRU sweep ranks
# and ages whole dirs by those mtimes (ah_target_dir_last_write), and a
# scheduled run of this script over a dead dir would otherwise keep it alive.
#
# USE-STAMPS AND RECORDS (written by scripts/run-test-suite.sh)
# --------------------------------------------------------------
#   --suite-start  writes `<target>/.unit-prune/suites/<run-id>`: the suite
#                  owner's pid and start time, and its checkout's id. Its mtime
#                  is the suite start. While the owner lives, every unit
#                  written since then, and every unit its checkout recorded
#                  last time, belongs to a running suite.
#   --suite-end    records the units the suite's build wrote since its stamp,
#                  plus the still-valid entries of the checkout's previous
#                  record, in `<target>/.unit-prune/used/<checkout-id>`, and
#                  removes the stamp. A suite that rebuilt nothing renews the
#                  previous record, so the checkout's units stay used. An entry
#                  whose fingerprint is gone is dropped. One that a new unit
#                  with the same name and kinds supersedes (another feature
#                  set: a focused `-p` run and a workspace run unify features
#                  differently) is kept but not renewed: it carries the time
#                  of its last use and ages from there, yet still belongs to
#                  the checkout's running suites, because the next one may go
#                  back to it and find it fresh.
# Both are written even when pruning is switched off: another session that
# does prune must still see this one.
#
# HELD (scripts/lib/cargo-target-holders.sh, the detector CTL-M1 uses)
# --------------------------------------------------------------------
# Read from /proc on Linux and from lsof(8) and ps(1) on macOS. A unit is held
# when a live process other than this script has its cwd, exe, an open fd or a
# mapped file in it (by path, or by inode, which catches a binary run through
# its uplifted hard link `<profile>/<name>`); names a path
# in it in its argv or CARGO_TARGET_DIR; or when a mount point lies in it. A
# path a live process holds at or above a profile dir -- a nested target dir
# under the target named by CARGO_TARGET_DIR, a mount -- defers that profile.
# CARGO_TARGET_DIR naming the target dir ITSELF does not: every dev shell and
# agent session on the checkout carries it, so honouring it would mean never
# pruning the dir this script exists for. The use-stamps protect those
# sessions' suites instead. A process that may hold everything (see the
# library) stops the run.
#
# CONCURRENCY
# -----------
# One run per target dir (`<target>/.unit-prune/lock`, skipped when busy), and
# rate-limited (--min-interval-minutes). Each profile is pruned while holding
# its `.cargo-lock` -- the lock Cargo itself takes for the whole build -- so no
# build can start in it while units are removed; when a build already holds
# it, the profile is deferred to the next run instead of waiting. The holder
# scan runs after that lock is taken, immediately before deleting.
# A run that hangs would hold that .cargo-lock, and every build into the
# target would wait for it: so the run is bounded (--max-run-seconds, default
# 3600), and the run lock's holder records itself so that a later run can
# report one held past its bound (CTL-AREQ11;
# scripts/lib/cargo-target-run-bound.sh).
#
# STAYS INSIDE THE ROOT
# ---------------------
# The target must be a dir directly under a `cargo-target` root, spelled
# without `.`/`..` components, and not itself a symlink. Nothing is followed
# out of it: inventory is `find -xdev` (no symlinks followed, no other
# filesystem entered), symlinked profile and category dirs are skipped, a unit
# containing a symlink is kept, and removal is `rm --one-file-system`.
#
# WHERE HOLDERS CANNOT BE SEEN, IT SAYS SO
# ----------------------------------------
# "Held" is read from /proc on Linux (cwd, exe, fds, maps, environ and argv of
# every process) and from lsof and ps on macOS (CTL-AREQ8). A host with
# neither could prove no unit unheld, and CTL-AREQ3 (never remove what a live
# process uses) wins over the cap: the spec puts such hosts out of scope. There
# the script refuses before it reads or writes anything -- no use-stamp, no
# record, no state dir, no detached worker -- says why and what reclaims space
# there instead, and exits 78 (EX_CONFIG, this repo's "the host cannot supply
# what this run needs"), so a caller that asked for pruning learns it did not
# happen instead of seeing a quiet success. scripts/run-test-suite.sh calls it
# only on Linux and macOS, and the dev shell launches it with its output
# discarded and its status ignored. On macOS it needs GNU coreutils,
# findutils, grep, sed and awk and util-linux's flock(1) ahead of the
# system's tools; the dev shell and the `cargo-target-prune` flake package
# both put them on PATH.
#
# Usage:
#   scripts/prune-cargo-target-units.sh [options]
#
# See --help for the options and their defaults.

set -euo pipefail
# No `< <(...)` and no here-string (`<<<`) anywhere in this script: a loop walks
# a listing with ah_split_lines. A here-string is a pipe that this process
# writes in full before reading it, and when the kernel does not let the pipe
# hold it all the write blocks for ever -- here, while holding a profile's
# .cargo-lock. Both are explained in scripts/lib/cargo-target-holders.sh.

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
self="$script_dir/$(basename "${BASH_SOURCE[0]}")"
# The holder detector, and the unsupported-host refusal and alternatives that
# --help prints, so sourced before the arguments are read.
# shellcheck source=scripts/lib/cargo-target-holders.sh
. "$script_dir/lib/cargo-target-holders.sh"
# shellcheck source=scripts/lib/cargo-target-run-bound.sh
. "$script_dir/lib/cargo-target-run-bound.sh"

target_arg=""
cap_spec="${AH_CARGO_TARGET_PRUNE_CAP:-}"
min_age_minutes=60
max_unused_days=""
report_file=""
min_interval_minutes=""
max_run_seconds=3600
dry_run=0
background=0
apparent=0
no_prune=0
suite_mode=""
run_id=""
checkout=""
owner_pid=""
forward_args=()

# The default per-profile cap. docs/contributors/Cargo-Target-Disk-Policy.md
# § 7 has the measurements: one revision of this workspace's debug units is
# 20-40 GiB, and 120 GiB holds the current revisions of about three sessions
# together with the dependency crates they share.
DEFAULT_CAP=120G
# Trim the log when it passes 1 MiB, keeping the last 256 KiB.
LOG_MAX_BYTES=1048576
LOG_KEEP_BYTES=262144
usage() {
  cat <<'EOF'
Prune whole Cargo units inside one target dir, least recently used first,
until each profile (debug, release, ...) is within a size cap. Units used
within the last hour, units of a suite that is still running, and units with a
file a live process holds are never pruned.

Usage: scripts/prune-cargo-target-units.sh [options]

  --target=DIR          The target dir (default: $CARGO_TARGET_DIR). Must lie
                        directly under a `cargo-target` root.
  --cap=SIZE            Per-profile cap, with a K, M, G or T suffix (binary
                        units; a bare number is GiB). Default 120G, or
                        $AH_CARGO_TARGET_PRUNE_CAP.
  --min-age-minutes=N   Never prune a unit used within N minutes (default 60).
  --max-unused-days=N   Also prune every unit last used N or more days ago,
                        within the cap or not (default: off;
                        scripts/prune-cargo-target-root.sh passes 3). Every
                        other protection still applies.
  --min-interval-minutes=N
                        Skip the pruning if the last run started under N
                        minutes ago (default 0; 60 with --background).
  --suite-start         Write the use-stamp of suite --run-id (owner
                        --owner-pid, checkout --checkout), then prune.
  --suite-end           Record what suite --run-id used for --checkout, drop
                        its stamp, then prune.
  --run-id=ID           The suite's id ([A-Za-z0-9._-]).
  --checkout=PATH       The suite's checkout.
  --owner-pid=PID       The process whose life is the suite's (default: the
                        caller).
  --no-prune            With --suite-start/--suite-end: only write the stamp or
                        the record.
  --background          Launch detached (niced, idle I/O class), log to
                        <target>/.unit-prune/prune.log, and return at once.
  --max-run-seconds=N   Stop the pruning, and every process it started, after
                        N seconds (default 3600; 0 turns the bound off), which
                        releases the run lock and the profile's .cargo-lock.
                        Needs timeout(1). A later run that finds the run lock
                        held past its holder's bound reports it as stale and
                        exits 75; it never stops the holder.
  --apparent-size       Measure apparent sizes instead of allocated blocks.
                        For tests: ZFS reports a new file's blocks only seconds
                        after it is written.
  --dry-run             Report what would be pruned; write and delete nothing.
  --report=FILE         Append a line "prune TAB <target> TAB <profile> TAB
                        <units> TAB <KiB>" per profile pruned (or, with
                        --dry-run, that would be). For
                        scripts/prune-cargo-target-root.sh.
  -h, --help            Show this help.

Holders are read from /proc on Linux and from lsof and ps on macOS
(AH_CARGO_TARGET_HOLDERS=proc|lsof overrides the choice). On a host with
neither, nothing can be proved unheld, so the script prunes and writes nothing
and exits 78 (specs/Cargo-Target-Lifetime.md, "Out of scope").

See the comment block at the top of this script and
docs/contributors/Cargo-Target-Disk-Policy.md § 7.

EOF
  ah_no_proc_alternatives
}

for arg in "$@"; do
  case "$arg" in
  --target=*) target_arg="${arg#*=}" ;;
  --cap=*) cap_spec="${arg#*=}" ;;
  --min-age-minutes=*) min_age_minutes="${arg#*=}" ;;
  --max-unused-days=*) max_unused_days="${arg#*=}" ;;
  --report=*) report_file="${arg#*=}" ;;
  --min-interval-minutes=*) min_interval_minutes="${arg#*=}" ;;
  --max-run-seconds=*) max_run_seconds="${arg#*=}" ;;
  --suite-start) suite_mode=start ;;
  --suite-end) suite_mode=end ;;
  --run-id=*) run_id="${arg#*=}" ;;
  --checkout=*) checkout="${arg#*=}" ;;
  --owner-pid=*) owner_pid="${arg#*=}" ;;
  --no-prune) no_prune=1 ;;
  --apparent-size) apparent=1 ;;
  --dry-run) dry_run=1 ;;
  --background)
    background=1
    continue
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "ERROR: unknown argument: $arg (try --help)" >&2
    exit 2
    ;;
  esac
  forward_args+=("$arg")
done

require_whole() {
  local name="$1" value="$2"
  if [[ ! "$value" =~ ^[0-9]+$ ]]; then
    echo "ERROR: $name must be a whole number; got \"$value\"" >&2
    exit 2
  fi
}
require_whole --min-age-minutes "$min_age_minutes"
if [[ -n "$max_unused_days" ]]; then
  require_whole --max-unused-days "$max_unused_days"
  if ((max_unused_days < 1)); then
    echo "ERROR: --max-unused-days must be at least 1; got $max_unused_days" >&2
    exit 2
  fi
fi
[[ -z "$min_interval_minutes" ]] || require_whole --min-interval-minutes "$min_interval_minutes"
require_whole --max-run-seconds "$max_run_seconds"
[[ -z "$owner_pid" ]] || require_whole --owner-pid "$owner_pid"
if [[ -n "$suite_mode" ]]; then
  if [[ ! "$run_id" =~ ^[A-Za-z0-9._-]+$ || "$run_id" == . || "$run_id" == .. ]]; then
    echo "ERROR: --suite-$suite_mode needs a --run-id of [A-Za-z0-9._-]; got \"$run_id\"" >&2
    exit 2
  fi
  if [[ -z "$checkout" || ! -d "$checkout" ]]; then
    echo "ERROR: --suite-$suite_mode needs an existing --checkout; got \"$checkout\"" >&2
    exit 2
  fi
fi
if ((dry_run)) && [[ -n "$suite_mode" ]]; then
  echo "ERROR: --dry-run writes nothing, so it cannot be combined with --suite-$suite_mode" >&2
  exit 2
fi

# SIZE -> KiB. K/M/G/T are binary; a bare number is GiB.
size_to_kib() {
  [[ "$1" =~ ^([0-9]+)([KkMmGgTt]?)$ ]] || return 1
  local n="${BASH_REMATCH[1]}" unit="${BASH_REMATCH[2]^^}"
  case "$unit" in
  K) echo "$n" ;;
  M) echo "$((n * 1024))" ;;
  G | "") echo "$((n * 1024 * 1024))" ;;
  T) echo "$((n * 1024 * 1024 * 1024))" ;;
  esac
}
cap_kib="$(size_to_kib "${cap_spec:-$DEFAULT_CAP}")" || {
  echo "ERROR: --cap must be a size such as 120G or 500M; got \"$cap_spec\"" >&2
  exit 2
}

# ── A host where holders can be seen ──────────────────────────────────────
# Before anything is located, created or launched. A prune needs the holder
# scan, so on a host without /proc or lsof the script would report a run that
# could never remove anything. A host whose /proc is unreadable or namespaced
# is different: it is refused later, by ah_holders_unavailable, after the
# stamps and records, which stay useful to the sessions that can prune.
ah_refuse_unsupported_host prune-cargo-target-units unit \
  "Nothing was pruned, stamped or recorded." || exit $?

# ── Locate the target ─────────────────────────────────────────────────────
# shellcheck source=scripts/lib/cargo-target-root.sh
. "$script_dir/lib/cargo-target-root.sh"

target="${target_arg:-${CARGO_TARGET_DIR:-}}"
if [[ -z "$target" ]]; then
  echo "ERROR: no --target, and CARGO_TARGET_DIR is not set" >&2
  exit 2
fi
[[ "$target" == /* ]] || target="$PWD/$target"
while [[ "$target" == */ && "$target" != / ]]; do target="${target%/}"; done
# Everything below deletes inside this dir, so its spelling must say plainly
# where that is: no `.`/`..` component that could walk it out of the root.
case "/$target/" in
*/../* | */./*)
  echo "ERROR: refusing to prune $target: the path has . or .. components" >&2
  exit 2
  ;;
esac
if [[ -L "$target" ]]; then
  echo "ERROR: refusing to prune $target: it is a symlink, so its contents are not under the root it is named in" >&2
  exit 2
fi
if ! ah_cargo_target_root_is_sane "$(dirname "$target")"; then
  echo "ERROR: refusing to prune $target: it is not a dir directly under a cargo-target root" >&2
  exit 2
fi
# A knob that changes how a running suite is recognised means an experiment:
# only ever against a throwaway root (ah_cargo_target_root_allowed_under_test_hooks).
if ! refusal="$(ah_cargo_target_root_allowed_under_test_hooks "$(dirname "$target")")"; then
  echo "ERROR: prune-cargo-target-units: $refusal" >&2
  exit 2
fi
if [[ ! -d "$target" ]]; then
  if [[ -z "$suite_mode" ]]; then
    ((background)) || echo "prune-cargo-target-units: nothing to do; $target does not exist"
    exit 0
  fi
  # A suite's first build creates the target; its stamp must exist before
  # that build writes anything, or nothing would tell another session's
  # pruning that the new units are in use.
  mkdir -p "$target"
fi
canonical_target="$(cd "$target" && pwd -P)"

state_dir="$target/.unit-prune"
suites_dir="$state_dir/suites"
used_dir="$state_dir/used"
log_file="$state_dir/prune.log"
stamp_file="$state_dir/last-run"
lock_file="$state_dir/lock"

now="$(date +%s)"
gib() { awk -v k="$1" 'BEGIN { if (k >= 1048576) printf "%.1fGiB", k / 1048576; else printf "%.1fMiB", k / 1024 }'; }

# The owner's start identity, which tells a live owner from a reused pid: field
# 22 of /proc/PID/stat, or its `lstart` where there is no /proc -- the value
# scripts/run-test-suite.sh records as AH_TEST_SUITE_OWNER_START_TIME
# (ah_process_start_identity), with its spaces turned into `_`, because a
# use-stamp is one space-separated line.
start_time_of() {
  local identity
  identity="$(ah_process_start_identity "$1")" || return 1
  printf '%s\n' "${identity// /_}"
}

# The mtime of PATH to the nanosecond, to put back with restore_mtime.
mtime_of() {
  find "$1" -maxdepth 0 -printf '%T@\n' 2>/dev/null
}
# Put back an mtime that mtime_of read, when it was read.
restore_mtime() {
  [[ -n "$2" ]] || return 0
  touch -c -m -d "@$2" "$1" 2>/dev/null || true
}

# The profiles: `<target>/<p>` or `<target>/<x>/<p>` holding a `.fingerprint/`,
# relative to the target. Symlinked dirs are not followed, and the state dir is
# not a profile.
list_profiles() {
  local d e
  shopt -s nullglob
  for d in "$target"/*; do
    [[ -d "$d" && ! -L "$d" ]] || continue
    if [[ -d "$d/.fingerprint" && ! -L "$d/.fingerprint" ]]; then
      printf '%s\n' "${d#"$target"/}"
      continue
    fi
    for e in "$d"/*; do
      [[ -d "$e" && ! -L "$e" && -d "$e/.fingerprint" && ! -L "$e/.fingerprint" ]] &&
        printf '%s\n' "${e#"$target"/}"
    done
  done
  shopt -u nullglob
  return 0
}

# ── Use-stamps and records ────────────────────────────────────────────────
if [[ -n "$suite_mode" ]]; then
  mkdir -p "$suites_dir" "$used_dir"
  checkout_id="$(ah_workspace_id "$(cd "$checkout" && pwd -P)")"
  stamp="$suites_dir/$run_id"
  record="$used_dir/$checkout_id"
  if [[ "$suite_mode" == start ]]; then
    owner_pid="${owner_pid:-$PPID}"
    owner_start="$(start_time_of "$owner_pid")" || owner_start=""
    if [[ -z "$owner_start" ]]; then
      echo "ERROR: --owner-pid $owner_pid is not a live process" >&2
      exit 2
    fi
    printf '%s %s %s\n' "$owner_pid" "$owner_start" "$checkout_id" >"$stamp.tmp-$$"
    mv -f "$stamp.tmp-$$" "$stamp"
  else
    # The units this suite's build wrote: a fingerprint dir with a file newer
    # than the stamp. Plus the previous record's entries that still exist:
    # renewed ("<profile> <unit>", used as of the record's mtime) unless a new
    # unit supersedes them (same profile, name and fingerprint kinds, another
    # hash: a dependency or feature change re-hashed it). A superseded entry
    # keeps the time of its last use ("<profile> <unit> <epoch>"), so it ages
    # as if unused, but it still names a unit of this checkout: a later suite
    # that switches back finds it fresh and writes nothing for it, and only
    # the record keeps it from being pruned while that suite runs.
    new_entries=""
    profile_list=()
    ah_split_lines profile_list "$(list_profiles)"
    if [[ -f "$stamp" ]]; then
      for profile in "${profile_list[@]}"; do
        new_entries+="$(cd "$target/$profile/.fingerprint" 2>/dev/null &&
          find . -mindepth 2 -maxdepth 2 -newer "$stamp" -printf '%h\n' 2>/dev/null |
          sort -u | awk -v p="$profile" '{ print p, substr($0, 3) }')"$'\n'
      done
    else
      echo "prune-cargo-target-units: no use-stamp for suite $run_id; recording only the previous use of its checkout"
    fi
    # One listing of every fingerprint kind, "<profile> <unit> <kind>.json",
    # from which awk keeps the previous record's entries that still exist and
    # are not superseded: same profile, crate name and kinds as a new entry,
    # another hash. (A record names thousands of units; nothing here may cost
    # a process per entry, because the suite's time bound covers it.)
    kinds=""
    for profile in "${profile_list[@]}"; do
      kinds+="$(cd "$target/$profile/.fingerprint" 2>/dev/null &&
        find . -mindepth 2 -maxdepth 2 -name '*.json' -printf '%h %f\n' 2>/dev/null |
        awk -v p="$profile" '{ print p, substr($1, 3), $2 }')"$'\n'
    done
    printf '%s\n' "$new_entries" >"$record.new-$$"
    kept_entries="$(
      [[ -f "$record" ]] || exit 0
      printf '%s\n' "$kinds" | sort | awk -v new_entries="$record.new-$$" -v record="$record" \
        -v record_at="$(stat -c %Y "$record")" '
        # The kinds of each unit, in sorted order; its signature is the
        # profile, the crate name (the unit minus its hash) and those kinds.
        NF == 3 { k = $1 SUBSEP $2; kinds[k] = kinds[k] " " $3; next }
        END {
          for (k in kinds) {
            split(k, pu, SUBSEP); name = pu[2]; sub(/-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]$/, "", name)
            sig[k] = pu[1] " " name kinds[k]
          }
          while ((getline line < new_entries) > 0) {
            split(line, f, " ")
            if (f[2] == "") continue
            is_new[f[1] SUBSEP f[2]] = 1
            if ((f[1] SUBSEP f[2]) in sig) new_sig[sig[f[1] SUBSEP f[2]]] = 1
          }
          while ((getline line < record) > 0) {
            split(line, f, " ")
            k = f[1] SUBSEP f[2]
            if (f[2] == "" || f[2] ~ /\// || f[1] ~ /\.\./ || !(k in sig)) continue
            if ((sig[k] in new_sig) && !(k in is_new)) {
              print f[1], f[2], (f[3] ~ /^[0-9]+$/ ? f[3] : record_at)
              continue
            }
            print f[1], f[2]
          }
        }'
    )"
    rm -f "$record.new-$$"
    printf '%s\n%s\n' "$new_entries" "$kept_entries" | sed '/^$/d' | sort -u >"$record.tmp-$$"
    mv -f "$record.tmp-$$" "$record"
    rm -f "$stamp"
    echo "prune-cargo-target-units: suite $run_id recorded $(wc -l <"$record" | tr -d ' ') unit(s) as used by checkout $checkout_id"
  fi
  ((no_prune)) && exit 0
fi

# ── --background: decide cheaply, launch detached, return ─────────────────
if [[ -z "$min_interval_minutes" ]]; then
  if ((background)); then min_interval_minutes=60; else min_interval_minutes=0; fi
fi
minutes_since_last_run() {
  if [[ ! -e "$stamp_file" ]]; then
    echo 999999
    return
  fi
  echo $(((now - $(stat -c %Y "$stamp_file")) / 60))
}
run_is_due() {
  ((min_interval_minutes == 0)) || (($(minutes_since_last_run) >= min_interval_minutes))
}
if ((background)); then
  run_is_due || exit 0
  mkdir -p "$state_dir"
  worker_args=()
  for a in "${forward_args[@]:-}"; do
    case "$a" in
    --suite-start | --suite-end | --run-id=* | --checkout=* | --owner-pid=* | --no-prune | --target=*) ;;
    *) [[ -n "$a" ]] && worker_args+=("$a") ;;
    esac
  done
  worker_args+=("--target=$target" "--min-interval-minutes=$min_interval_minutes")
  launcher=()
  command -v setsid >/dev/null 2>&1 && launcher+=(setsid)
  command -v nice >/dev/null 2>&1 && launcher+=(nice -n 19)
  command -v ionice >/dev/null 2>&1 && launcher+=(ionice -c 3)
  ("${launcher[@]}" "$self" "${worker_args[@]}" </dev/null >>"$log_file" 2>&1 &)
  exit 0
fi

# ── A bound on the whole run (CTL-AREQ11) ─────────────────────────────────
# The pruning runs again under timeout(1), so a hang cannot hold the run lock
# or, worse, a profile's .cargo-lock for ever: every build into this target
# waits for that one (scripts/lib/cargo-target-run-bound.sh). The use-stamp
# and the record are done by now, in this process, so the bounded run gets
# the pruning arguments only, and its owner pid is never the timeout.
# Default 3600 s: the longest run measured, the scheduled entry point's dry
# run on nixos-ci-bare-001 (2026-11-13), took about 11 minutes, nearly all of
# it inventorying one 945 GiB target dir
# (docs/contributors/Cargo-Target-Disk-Policy.md).
run_args=()
for a in "${forward_args[@]:-}"; do
  case "$a" in
  --suite-start | --suite-end | --run-id=* | --checkout=* | --owner-pid=* | --no-prune | --target=*) ;;
  *) [[ -n "$a" ]] && run_args+=("$a") ;;
  esac
done
run_args+=("--target=$target")
lock_for_report=""
((dry_run)) || lock_for_report="$lock_file"
ah_run_bounded prune-cargo-target-units "$max_run_seconds" "$lock_for_report" \
  "$BASH" "$self" "${run_args[@]}"

# ── Preconditions for deleting anything ───────────────────────────────────
if unavailable="$(ah_holders_unavailable)"; then
  echo "prune-cargo-target-units: $unavailable; nothing pruned"
  exit 0
fi
if ! command -v flock >/dev/null 2>&1; then
  echo "prune-cargo-target-units: flock(1) not found; cannot take the locks; nothing pruned"
  exit 0
fi

# ── One run at a time, rate-limited ───────────────────────────────────────
# A dry run writes nothing under the target: no state dir, lock or stamp.
if ((!dry_run)); then
  if [[ ! -d "$state_dir" ]]; then
    # Creating the state dir writes the target dir; that is not a build.
    target_mtime="$(mtime_of "$target")"
    mkdir -p "$state_dir"
    restore_mtime "$target" "$target_mtime"
  fi
  # Fd 9, with a record of the holder in $state_dir/lock-holder; a later run
  # reports a holder past its bound as stale and never stops it.
  ah_run_lock_take prune-cargo-target-units "$lock_file" "$state_dir/lock-holder"
  trap ah_run_lock_drop_record EXIT
fi
if ! run_is_due; then
  echo "prune-cargo-target-units: rate limit: last run $(minutes_since_last_run) min ago (< ${min_interval_minutes} min); skipping"
  exit 0
fi
if ((!dry_run)); then
  touch "$stamp_file"
  if [[ -f "$log_file" ]] && (($(stat -c %s "$log_file") > LOG_MAX_BYTES)); then
    tail -c "$LOG_KEEP_BYTES" "$log_file" >"$log_file.tmp" && cat "$log_file.tmp" >"$log_file"
    rm -f "$log_file.tmp"
  fi
fi

mode=""
((dry_run)) && mode=" DRY RUN"
echo "== prune-cargo-target-units $(date '+%F %T %z') pid $$$mode"
echo "target=$target cap=$(gib "$cap_kib") per profile, min age ${min_age_minutes} min${max_unused_days:+, max unused ${max_unused_days}d}, holders via $(ah_holder_backend)"
# Nothing this script starts may look like it holds the target, and it must
# not hold a dir open itself.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
cd /

work="$(mktemp -d "${TMPDIR:-/tmp}/prune-cargo-target-units.XXXXXX")"
trap 'ah_run_lock_drop_record; rm -rf "$work"' EXIT

# ── Live suites ───────────────────────────────────────────────────────────
# A stamp whose owner is gone (or whose pid now names another process) is a
# suite that died without --suite-end; it is removed, and protects nothing.
# Times are compared to the sub-second: a small build finishes within the
# second in which the next suite starts.
live_since=""
live_stamps=""
declare -A live_checkout=()
shopt -s nullglob
for stamp in "$suites_dir"/*; do
  [[ -f "$stamp" && ! -L "$stamp" && "$stamp" != *.tmp-* ]] || continue
  read -r s_pid s_start s_checkout _ <"$stamp" || true
  if [[ "${s_pid:-}" =~ ^[0-9]+$ ]] && [[ -n "${s_start:-}" ]] &&
    [[ "$(start_time_of "$s_pid" 2>/dev/null)" == "$s_start" ]]; then
    at="$(find "$stamp" -maxdepth 0 -printf '%T@')"
    live_stamps+="$at"$'\n'
    [[ -n "${s_checkout:-}" ]] && live_checkout[$s_checkout]=1
    echo "live suite ${stamp##*/} (pid $s_pid, since $(date -d "@${at%.*}" '+%F %T'))"
  elif ((!dry_run)); then
    rm -f "$stamp"
  fi
done
shopt -u nullglob
[[ -z "$live_stamps" ]] || live_since="$(printf '%s' "$live_stamps" | sort -g | sed '/^$/d' | head -1)"

# Records: "<profile> <unit> <epoch> <live 0|1>" for every recorded unit. An
# entry is used as of its record's mtime, or at its own epoch when a newer
# unit superseded it (see --suite-end); either way it is live while a suite of
# its checkout runs.
{
  shopt -s nullglob
  for rec in "$used_dir"/*; do
    [[ -f "$rec" && ! -L "$rec" && "$rec" != *.tmp-* ]] || continue
    at="$(stat -c %Y "$rec")"
    live=0
    [[ -n "${live_checkout[${rec##*/}]:-}" ]] && live=1
    awk -v at="$at" -v live="$live" '
      NF == 2 { print $1, $2, at, live }
      NF == 3 && $3 ~ /^[0-9]+$/ { print $1, $2, $3, live }' "$rec"
  done
  shopt -u nullglob
} >"$work/records"

# ── Holders ───────────────────────────────────────────────────────────────
# "<path relative to the target> TAB <why>" for every held path under it,
# and the inodes of those paths, for hard links that spell a unit file
# another way. Returns non-zero when some process may hold everything.
hold_all=""
scan_holders() {
  local pid how path rel prefix desc entry entries=() _rec_a _rec_b _rec_c
  local -A comm_of=() desc_of=()
  : >"$work/held"
  : >"$work/held-inodes"
  hold_all=""
  ah_split_lines entries "$(ah_holder_scan "$canonical_target/" "$target/")"
  for entry in "${entries[@]}"; do
    ah_split_record "$entry"
    pid="$_rec_a" how="$_rec_b" path="$_rec_c"
    [[ -n "$pid" ]] || continue
    if [[ "$pid" == ALL ]]; then
      hold_all="$how"
      continue
    fi
    path="${path% (deleted)}"
    for prefix in "$canonical_target/" "$target/"; do
      [[ "$path" == "$prefix"* ]] || continue
      rel="${path#"$prefix"}"
      rel="${rel%/}"
      [[ -n "${comm_of[$pid]:-}" ]] || comm_of[$pid]="$(ah_holder_comm "$pid")"
      desc="pid $pid (${comm_of[$pid]}) $how"
      printf '%s\t%s\n' "$rel" "$desc" >>"$work/held"
      [[ -z "$rel" ]] || desc_of["$prefix$rel"]="$desc"
      break
    done
  done
  # The inodes of every held path, in one stat: a running build's argv alone
  # names hundreds of paths.
  if ((${#desc_of[@]})); then
    printf '%s\0' "${!desc_of[@]}" | xargs -0 -r stat -L --printf '%d:%i\t%n\n' 2>/dev/null |
      while IFS=$'\t' read -r ino path; do
        printf '%s\t%s\n' "$ino" "${desc_of[$path]:-held}"
      done >>"$work/held-inodes"
  fi
  ah_split_lines entries "$(ah_mount_points_under "$canonical_target/" "$target/")"
  for path in "${entries[@]}"; do
    for prefix in "$canonical_target/" "$target/"; do
      [[ "$path" == "$prefix"* ]] || continue
      rel="${path#"$prefix"}"
      printf '%s\t%s\n' "${rel%/}" "mount point" >>"$work/held"
      break
    done
  done
  [[ -z "$hold_all" ]]
}

# ── Inventory of one profile ──────────────────────────────────────────────
# "<category> TAB <type> TAB <dev:inode> TAB <mtime> TAB <KiB> TAB <bytes> TAB
# <path relative to the category dir>" for every file and dir below the
# profile's unit dirs. Names with a newline or a tab are left out (and so
# never planned); find never follows a symlink and -xdev keeps it on one
# filesystem.
inventory() {
  local pdir="$target/$1" cat
  for cat in deps build .fingerprint examples incremental; do
    [[ -d "$pdir/$cat" && ! -L "$pdir/$cat" ]] || continue
    find "$pdir/$cat" -xdev -mindepth 1 \( -name "*"$'\n'"*" -prune \) -o \( -name "*"$'\t'"*" -prune \) -o \
      -printf "$cat\t%y\t%D:%i\t%T@\t%k\t%s\t%P\n" 2>/dev/null
  done
  return 0
}

# Dependency edges of one profile, from Cargo's fingerprints:
#   `<unit>/<kind>`       the unit's fingerprint, a u64 as 16 hex digits,
#                         little-endian (cargo's util::to_hex);
#   `<unit>/<kind>.json`  its "deps", `[pkg_id, "name", public, fingerprint]`,
#                         each fingerprint a decimal u64.
# Prints "F <unit> <decimal fingerprint>" and "E <unit> <decimal dep
# fingerprint>" lines. Cargo's format: src/cargo/core/compiler/fingerprint/mod.rs
# (DepFingerprint's Serialize impl, and write_fingerprint).
fingerprint_graph() {
  local fpdir="$target/$1/.fingerprint" pairs=()
  (
    cd "$fpdir" 2>/dev/null || exit 0
    find . -mindepth 2 -maxdepth 2 -type f -name '*.json' -print0 |
      xargs -0 -r grep -oHE '\[[0-9]+,"[^"]*",(true|false),[0-9]+\]' 2>/dev/null |
      awk -F: '{ split($1, p, "/"); n = split($2, f, ","); v = f[n]; sub(/\]$/, "", v); print "E", p[2], v }'
    # "<unit> 0x<big-endian hex>" per fingerprint, then one printf turns every
    # pair into decimal (bash's printf reads 0x as unsigned 64-bit; awk's
    # doubles cannot hold a u64).
    ah_split_lines pairs "$(find . -mindepth 2 -maxdepth 2 -type f -name '*.json' -printf '%p\0' |
      sed -z 's/\.json$//' | xargs -0 -r grep -H -E '^[0-9a-f]{16}$' 2>/dev/null |
      sed -E 's#^\./([^/ ]+)/[^:]*:(..)(..)(..)(..)(..)(..)(..)(..)$#\1 0x\9\8\7\6\5\4\3\2#;t;d')"
    [[ -n "${pairs[0]:-}" ]] || exit 0
    # shellcheck disable=SC2068 # each element is "<unit> <hex>", split on purpose
    printf 'F %s %u\n' ${pairs[@]}
  )
}

# Plan one profile. Reads the inventory, the graph, the records and the
# holders; prints, tab-separated:
#   DEFER <why>                    (alone) the profile is not to be touched;
#   TOTAL <KiB> <entries> <units>  first;
#   PRUNE <report line>            per unit to prune, least recently used first;
#   FP <key> <.fingerprint/name>   the fingerprint dir of a unit to prune;
#   OUT <key> <category/name>      every other entry of it;
#   KEEP <reason> <label> <why>    per older candidate that is kept;
#   SUM <units> <KiB>              last.
plan_profile() {
  local profile="$1"
  awk -F'\t' -v profile="$profile" -v now="$now" -v min_age="$((min_age_minutes * 60))" \
    -v max_unused="$((${max_unused_days:-0} * 86400))" -v cap="$cap_kib" -v apparent="$apparent" -v live_since="${live_since:-0}" \
    -v inv="$work/inv" -v graph="$work/graph" -v records="$work/records" \
    -v held="$work/held" -v held_inodes="$work/held-inodes" -v order_file="$work/order" '
    # The unit key of a category entry: its Cargo hash, an incremental dir of
    # its own, or "" (never pruned, still counted).
    function key_of(cat, name) {
      if (cat == "incremental") return "inc:" name
      if (cat == "deps" || cat == "examples") {
        if (match(name, /-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f](\.|$)/)) return substr(name, RSTART + 1, 16)
        return ""
      }
      if (match(name, /-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]$/)) return substr(name, RSTART + 1, 16)
      return ""
    }
    BEGIN {
      while ((getline line < inv) > 0) {
        split(line, f, "\t")
        cat = f[1]; type = f[2]; ino = f[3]; mt = f[4] + 0; rel = f[7]
        kib = apparent ? int((f[6] + 1023) / 1024) : f[5]
        total += kib
        slash = index(rel, "/")
        name = slash ? substr(rel, 1, slash - 1) : rel
        if (name == "" || name == "." || name == "..") continue
        k = key_of(cat, name)
        if (k == "") continue
        entry = cat "/" name
        if (!((k SUBSEP entry) in seen)) { seen[k, entry] = 1; entries[k] = entries[k] "\n" entry; nentries++ }
        size[k] += kib
        if (mt > own[k]) own[k] = mt
        if (type == "l") symlink[k] = 1
        if (type == "f") inode_key[ino] = k
        if (cat == ".fingerprint" && slash == 0 && k !~ /:/) unit_name[k] = name
      }
      while ((getline line < held_inodes) > 0) {
        split(line, f, "\t")
        if ((f[1] in inode_key) && !(inode_key[f[1]] in held_by)) held_by[inode_key[f[1]]] = f[2]
      }
      plen = length(profile)
      while ((getline line < held) > 0) {
        split(line, f, "\t")
        rel = f[1]
        if (rel == "") continue
        # At or above the profile: the whole profile is deferred.
        if (rel == profile || substr(profile, 1, length(rel) + 1) == rel "/") {
          if (defer == "") defer = f[2] " at " rel
          continue
        }
        if (substr(rel, 1, plen + 1) != profile "/") continue
        rest = substr(rel, plen + 2)
        slash = index(rest, "/")
        if (!slash) {
          # A unit category dir itself (cwd in deps/ is harmless; a mount
          # there is not).
          if (f[2] == "mount point" && defer == "") defer = "mount point at " rel
          continue
        }
        cat = substr(rest, 1, slash - 1)
        rest = substr(rest, slash + 1)
        slash = index(rest, "/")
        name = slash ? substr(rest, 1, slash - 1) : rest
        k = key_of(cat, name)
        if (k != "" && !(k in held_by)) held_by[k] = f[2]
      }
      if (defer != "") { print "DEFER\t" defer; exit }
      while ((getline line < records) > 0) {
        split(line, f, " ")
        if (f[1] != profile) continue
        if (!match(f[2], /-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]$/)) continue
        k = substr(f[2], RSTART + 1, 16)
        if (int(f[3]) > rec[k]) rec[k] = int(f[3])
        if (f[4] == 1) live[k] = 1
      }
      while ((getline line < graph) > 0) {
        split(line, f, " ")
        if (!match(f[2], /-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]$/)) continue
        k = substr(f[2], RSTART + 1, 16)
        if (f[1] == "F") fp_key[f[3]] = k
        else { ne++; edge_from[ne] = k; edge_fp[ne] = f[3] }
      }
      for (k in size) {
        eff[k] = own[k]
        if (rec[k] > eff[k]) eff[k] = rec[k]
        if (live_since > 0 && own[k] >= live_since) live[k] = 1
        units++
      }
      # Propagate last use and "used by a live suite" from each unit to the
      # units it depends on, until nothing changes (the graph is a DAG; the
      # bound only guards against a malformed fingerprint).
      for (i = 1; i <= ne; i++) {
        if ((edge_fp[i] in fp_key) && (edge_from[i] in size) && fp_key[edge_fp[i]] != edge_from[i]) {
          nd++; dep_from[nd] = edge_from[i]; dep_to[nd] = fp_key[edge_fp[i]]
        }
      }
      for (pass = 0; pass < 256; pass++) {
        changed = 0
        for (i = 1; i <= nd; i++) {
          a = dep_from[i]; b = dep_to[i]
          if (eff[a] > eff[b]) { eff[b] = eff[a]; changed = 1 }
          if ((a in live) && !(b in live)) { live[b] = 1; changed = 1 }
        }
        if (!changed) break
      }
      print "TOTAL\t" total "\t" nentries "\t" units
      if (total <= cap && !max_unused) exit
      # Least recently used first: sorted by sort(1), since a profile holds
      # tens of thousands of units.
      cmd = "sort > \"" order_file "\""
      for (k in size) printf "%020.6f\t%s\n", eff[k], k | cmd
      close(cmd)
      planned = 0
      while ((getline line < order_file) > 0) {
        split(line, f, "\t"); k = f[2]
        # Within the cap, only units unused for --max-unused-days remain
        # candidates; the order is oldest first, so the first younger one ends
        # the plan.
        if (total - planned <= cap && !(max_unused && now - eff[k] >= max_unused)) break
        label = (k in unit_name) ? unit_name[k] : k
        if (k in held_by) { print "KEEP\theld\t" label "\t" held_by[k]; continue }
        if (k in symlink) { print "KEEP\tsymlink\t" label "\tcontains a symlink"; continue }
        if (k in live) { print "KEEP\tlive\t" label "\tused by a running suite"; continue }
        if (now - eff[k] < min_age) { print "KEEP\trecent\t" label "\tused " int((now - eff[k]) / 60) " min ago"; continue }
        printf "PRUNE\t%s  %s  last used %dh ago\n", label, human(size[k]), (now - eff[k]) / 3600
        emit(k)
        planned += size[k]
        pruned++
      }
      print "SUM\t" pruned + 0 "\t" planned
    }
    function human(k) { return k >= 1048576 ? sprintf("%.1fGiB", k / 1048576) : sprintf("%.1fMiB", k / 1024) }
    function emit(k,   m, e, i) {
      m = split(entries[k], e, "\n")
      for (i = 1; i <= m; i++) if (e[i] != "") print (e[i] ~ /^\.fingerprint\// ? "FP" : "OUT") "\t" k "\t" e[i]
    }'
}

# Remove the entries of kind $2 (FP or OUT) listed in plan $3 under profile
# dir $1, skipping the units listed in $4, in batches. `rm -r` removes a
# symlink rather than following it, and --one-file-system never enters a
# mount; a unit with a symlink or a mount in it is never planned anyway.
remove_entries() {
  awk -F'\t' -v kind="$2" -v pdir="$1" -v skip="$4" '
    BEGIN { while ((getline line < skip) > 0) skipped[line] = 1 }
    $1 == kind && !($2 in skipped) && $3 !~ /(^|\/)\.\.?(\/|$)/ { printf "%s/%s\0", pdir, $3 }' "$3" |
    xargs -0 -r rm -rf --one-file-system -- 2>/dev/null || true
}

# ── Prune each profile ────────────────────────────────────────────────────
pruned_total_kib=0
pruned_total=0
deferred=0
profiles="$(list_profiles)"
[[ -n "$profiles" ]] || echo "no profile dirs under $target"
# The age rule reads a unit's last use from what builds and suites write, and
# running a binary writes nothing: a test run that rebuilt nothing, outside
# scripts/run-test-suite.sh, would have its binaries pruned between two of
# them. So while a live cargo builds into this target, the age rule waits for
# the next run; the cap and its protections still apply. It is asked again for
# every profile, once that profile's .cargo-lock is held: a cargo that started
# while an earlier profile was pruned, built nothing and let go of the lock is
# running its binaries by then.
age_days="$max_unused_days"
age_rule_for_profile() {
  local live lc_pid lc_name lc_how
  max_unused_days="$age_days"
  [[ -n "$age_days" ]] || return 0
  live="$(ah_live_cargo_for_target "$target")"
  [[ -n "$live" ]] || return 0
  local fields=()
  ah_split_words fields "$live"
  lc_pid="${fields[0]:-}" lc_name="${fields[1]:-}" lc_how="${fields[2]:-}"
  echo "profile $1: age rule deferred: a live cargo uses this target: pid $lc_pid ($lc_name) through its $lc_how"
  max_unused_days=""
}
profile_list=()
ah_split_lines profile_list "$profiles"
for profile in "${profile_list[@]}"; do
  pdir="$target/$profile"
  # Hold the profile's .cargo-lock while working on it, so that no build
  # starts in it; a build that holds it already defers the profile.
  lock_fd=""
  if [[ -e "$pdir/.cargo-lock" ]] || ((!dry_run)); then
    if ((dry_run)); then
      exec {lock_fd}<"$pdir/.cargo-lock"
    elif [[ -e "$pdir/.cargo-lock" ]]; then
      exec {lock_fd}>>"$pdir/.cargo-lock"
    else
      # Creating the lock writes the profile dir; that is not a build.
      pdir_mtime="$(mtime_of "$pdir")"
      exec {lock_fd}>>"$pdir/.cargo-lock"
      restore_mtime "$pdir" "$pdir_mtime"
    fi
    if ! flock -n "$lock_fd"; then
      echo "profile $profile: deferred: a cargo holds $profile/.cargo-lock"
      exec {lock_fd}>&-
      deferred=$((deferred + 1))
      continue
    fi
  fi
  # Test hook: hang here, holding the profile's .cargo-lock, the way the m3
  # sweep hung holding its lock. Only under a throwaway root.
  if [[ -n "${AH_CARGO_TARGET_UNITS_TEST_SELF_DEADLOCK:-}" ]] && ((!dry_run)); then
    ah_test_self_deadlock "$state_dir/test-self-deadlock.fifo"
  fi
  age_rule_for_profile "$profile"
  inventory "$profile" >"$work/inv"
  total_kib="$(awk -F'\t' -v a="$apparent" '{ s += a ? int(($6 + 1023) / 1024) : $5 } END { printf "%d\n", s }' "$work/inv")"
  if ((total_kib <= cap_kib)) && [[ -z "$max_unused_days" ]]; then
    echo "profile $profile: $(gib "$total_kib") <= cap; nothing to do"
    [[ -z "$lock_fd" ]] || exec {lock_fd}>&-
    continue
  fi
  if ! scan_holders; then
    echo "keeping everything: $hold_all"
    exit "$AH_EXIT_HOLDERS_UNKNOWN"
  fi
  fingerprint_graph "$profile" >"$work/graph"
  plan_profile "$profile" >"$work/plan"
  if grep -q '^DEFER' "$work/plan"; then
    echo "profile $profile: deferred: held: $(grep '^DEFER' "$work/plan" | cut -f2)"
    [[ -z "$lock_fd" ]] || exec {lock_fd}>&-
    deferred=$((deferred + 1))
    continue
  fi
  plan_fields=()
  ah_split_words plan_fields "$(grep '^TOTAL' "$work/plan")"
  p_entries="${plan_fields[2]:-}" p_units="${plan_fields[3]:-}"
  if ((total_kib > cap_kib)); then
    over="over the cap"
  else
    over="within the cap; looking for units unused for ${max_unused_days}d"
  fi
  echo "profile $profile: $(gib "$total_kib") in ${p_entries:-0} entries, ${p_units:-0} units and caches, $over"
  awk -F'\t' '$1 == "PRUNE" { print "prune  " $2 }' "$work/plan"
  awk -F'\t' '$1 == "KEEP" { n[$2]++ } END { for (r in n) printf "  kept %d (%s)\n", n[r], r }' "$work/plan"
  ah_split_words plan_fields "$(grep '^SUM' "$work/plan")"
  pruned="${plan_fields[1]:-}" pruned_kib="${plan_fields[2]:-}"
  if [[ -n "$report_file" ]] && ((${pruned:-0} > 0)); then
    printf 'prune\t%s\t%s\t%s\t%s\n' "${target##*/}" "$profile" "$pruned" "${pruned_kib:-0}" >>"$report_file"
  fi
  if ((!dry_run)) && ((${pruned:-0} > 0)); then
    # Removing entries rewrites these dirs' mtimes, which the LRU sweep reads
    # as a build (see the header). The profile's .cargo-lock is held, so no
    # build can write them meanwhile.
    declare -A kept_mtime=()
    for d in "$pdir" "$pdir"/deps "$pdir"/build "$pdir"/.fingerprint "$pdir"/examples "$pdir"/incremental; do
      [[ -d "$d" && ! -L "$d" ]] && kept_mtime[$d]="$(mtime_of "$d")"
    done
    # Every fingerprint first: with it gone Cargo treats its unit as never
    # built, so a run killed part-way leaves nothing Cargo would trust. Then
    # the rest of each unit whose fingerprint is really gone.
    remove_entries "$pdir" FP "$work/plan" /dev/null
    awk -F'\t' '$1 == "FP" { print $2 "\t" $3 }' "$work/plan" >"$work/fp-entries"
    : >"$work/not-removed"
    while IFS=$'\t' read -r key entry; do
      if [[ -e "$pdir/$entry" || -L "$pdir/$entry" ]]; then
        printf '%s\n' "$key" >>"$work/not-removed"
        echo "keep   ${entry#.fingerprint/}  -- its fingerprint could not be removed"
      fi
    done <"$work/fp-entries"
    remove_entries "$pdir" OUT "$work/plan" "$work/not-removed"
    for d in "${!kept_mtime[@]}"; do
      restore_mtime "$d" "${kept_mtime[$d]}"
    done
    unset kept_mtime
  fi
  [[ -z "$lock_fd" ]] || exec {lock_fd}>&-
  pruned_total=$((pruned_total + ${pruned:-0}))
  pruned_total_kib=$((pruned_total_kib + ${pruned_kib:-0}))
done

verb="pruned"
((dry_run)) && verb="would prune"
echo "prune-cargo-target-units: $verb $pruned_total unit(s), $(gib "$pruned_total_kib"); deferred $deferred profile(s)"
