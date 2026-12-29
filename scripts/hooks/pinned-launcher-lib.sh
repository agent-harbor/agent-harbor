# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor's pinned launcher: its listed template, the reader of its
# closure rows, the substitution that writes a launcher and the check that
# accepts one. Sourced, never run; it writes nothing.
#
# The rules are those of a pinned launcher in Reprobuild's hook specification,
# §"Facet Composition" ("A template with per-system closures"). What depends
# on them is kept in this file (specs/Repository-Git-Hooks.md, "Agent Harbor's
# facet"):
#
#   * The TEMPLATE (scripts/hooks/<template name>.sh) holds two per-install
#     lines as placeholders: line 2, `# facet-config: -`, and the line
#     `PREK=@PREK@`. Its listed sha256 is taken with both placeholders, and it
#     lists the configuration paths it may declare.
#   * The CLOSURE ROWS live in this repository at
#     hook-launchers/<template name>.closures: one row per line,
#     `<system> <framework version> <absolute store path> <sha256>`, single
#     spaces. The sha256 is that of the launcher with its configuration line
#     left as the placeholder, so one row serves every configuration path the
#     template lists; in the rows of agent-harbor-prek-v1 it is that of the
#     launcher as written (ah_launcher_row_sha256). Empty and `#` lines are
#     ignored; any other malformed line, or two rows for one system and store
#     path, rejects the whole file. Rows are append-only.
#   * A checker never reads the rows from the tree it checks: it reads the
#     copy the installer keeps at
#     <state folder>/hook-launchers/<template name>.closures, whose first line
#     is `# revision <40-hex commit>`.
#   * An installer writes a launcher only from the listed template and a row
#     for the host's own system (ah_launcher_render). A checker accepts a body
#     only when it equals the template with both lines substituted: the
#     configuration path the body declares, which the template must list, and
#     a listed store path for the host's system (ah_launcher_accepts). It
#     checks by substituting, never by parsing the body.
#
# Requires bash, cmp, sed, grep, tr, wc, and sha256sum or shasum.

# The template's listed name and sha256 (with both placeholders), and the
# configuration paths it may declare, space-separated. Proposed for the facet
# composition's list of launcher templates.
readonly AH_LAUNCHER_TEMPLATE_NAME=agent-harbor-prek-v2
readonly AH_LAUNCHER_TEMPLATE_SHA256=0b1b79702b75aca89ba14e64ddc3a609ee589c25652a0aedefd61c680f1c4943
# The earlier listed template, `<name>=<sha256>`: older checkouts still write it
# (one hooks directory can be shared by both), so a checker accepts it, from its
# own rows. It is never written here.
readonly AH_LAUNCHER_OLDER_TEMPLATE=agent-harbor-prek-v1=65e6177f7c15577dfb96ae0628d3e0ae82f8bbf2ee56e3ab1305d8ed13a8a9de
readonly AH_LAUNCHER_CONFIG_PATHS=".pre-commit-config.yaml"

# The template's two per-install lines, as the template holds them.
readonly AH_LAUNCHER_CONFIG_PLACEHOLDER='# facet-config: -'
readonly AH_LAUNCHER_PREK_PLACEHOLDER='PREK=@PREK@'

# The systems a closure row may name.
readonly AH_LAUNCHER_SYSTEMS=" x86_64-linux aarch64-linux x86_64-darwin aarch64-darwin "

AH_LAUNCHER_HOOKS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly AH_LAUNCHER_HOOKS_DIR
# The vendored template, and this repository's rows file (what an installer
# is built with; a checker never reads it).
readonly AH_LAUNCHER_TEMPLATE="$AH_LAUNCHER_HOOKS_DIR/$AH_LAUNCHER_TEMPLATE_NAME.sh"
readonly AH_LAUNCHER_ROWS_FILE="${AH_LAUNCHER_HOOKS_DIR%/*/*}/hook-launchers/$AH_LAUNCHER_TEMPLATE_NAME.closures"

# The sha256 of file $1, or of stdin when $1 is `-`: sha256sum, or shasum
# (macOS).
ah_launcher_sha256() {
  local out src="$1"
  [ "$src" != - ] || src=/dev/stdin
  if command -v sha256sum >/dev/null 2>&1; then
    out="$(sha256sum <"$src")" || return 1
  elif command -v shasum >/dev/null 2>&1; then
    out="$(shasum -a 256 <"$src")" || return 1
  else
    echo "pinned launcher: neither sha256sum nor shasum is on PATH" >&2
    return 1
  fi
  printf '%s\n' "${out%% *}"
}

# The host's system in the closure rows' terms. Any other host (native
# Windows among them) has no system a row can name, and this fails.
ah_launcher_system() {
  local machine kernel
  machine="$(uname -m 2>/dev/null)" || return 1
  kernel="$(uname -s 2>/dev/null)" || return 1
  case "$machine" in
  x86_64 | amd64) machine=x86_64 ;;
  aarch64 | arm64) machine=aarch64 ;;
  *) return 1 ;;
  esac
  case "$kernel" in
  Linux) kernel=linux ;;
  Darwin) kernel=darwin ;;
  *) return 1 ;;
  esac
  printf '%s-%s\n' "$machine" "$kernel"
}

# Agent Harbor's state folder, and in it the copy of the closure rows the
# installer keeps (a checker reads only this copy).
ah_launcher_state_dir() {
  printf '%s/agent-harbor\n' "${XDG_STATE_HOME:-$HOME/.local/state}"
}
ah_launcher_rows_copy() {
  printf '%s/hook-launchers/%s.closures\n' "$(ah_launcher_state_dir)" "${1:-$AH_LAUNCHER_TEMPLATE_NAME}"
}

# The listed sha256 of the template named $1; fails for any other name.
ah_launcher_template_sha256() {
  case "$1" in
  "$AH_LAUNCHER_TEMPLATE_NAME") printf '%s\n' "$AH_LAUNCHER_TEMPLATE_SHA256" ;;
  "${AH_LAUNCHER_OLDER_TEMPLATE%%=*}") printf '%s\n' "${AH_LAUNCHER_OLDER_TEMPLATE#*=}" ;;
  *) return 1 ;;
  esac
}

# The name of the listed template that launcher file $1 says it was written
# from (its line 3, which no substitution changes); fails for any other file.
ah_launcher_template_of() {
  local line name
  line="$(sed -n 3p "$1" 2>/dev/null)" || return 1
  name="${line#"# Agent Harbor's pinned launcher, template "}"
  [ "$name" != "$line" ] && ah_launcher_template_sha256 "$name" >/dev/null || return 1
  printf '%s\n' "$name"
}

# Whether $1 is a store path a launcher may name: `/nix/store/`, a
# 32-character Nix base-32 hash, `-` and a store name, nothing below it. The
# substituted line is shell text, so anything else (a relative path, a space,
# a quote, `$`, a newline) is refused rather than escaped.
ah_launcher_valid_store_path() {
  [[ "$1" =~ ^/nix/store/[0123456789abcdfghijklmnpqrsvwxyz]{32}-[A-Za-z0-9+._?=-]+$ ]] &&
    [[ "$1" != */. && "$1" != */.. ]]
}

# Whether $1 is a configuration path the template lists.
ah_launcher_listed_config() {
  [ -n "$1" ] || return 1
  case " $AH_LAUNCHER_CONFIG_PATHS " in *" $1 "*) return 0 ;; esac
  return 1
}

# Print the rows of rows file $1, each checked, and fail with nothing on
# stdout when the file is unreadable or any line is malformed: one bad line
# rejects the whole file. With $2 = copy, the file is the installer's copy,
# and its first line must be `# revision <40-hex commit>`.
ah_launcher_read_rows() {
  local file="$1" mode="${2:-}" line n=0 rows="" seen=" " system version path sha rest
  if [ ! -f "$file" ] || [ ! -r "$file" ]; then
    echo "pinned launcher: closure rows unreadable: $file" >&2
    return 1
  fi
  # bash's read drops NUL bytes without a word, which would join the bytes
  # around one into a field: a file holding one is malformed.
  if [ "$(($(wc -c <"$file")))" != "$(($(tr -d '\000' <"$file" | wc -c)))" ]; then
    echo "pinned launcher: $file holds a NUL byte; rejecting the file" >&2
    return 1
  fi
  # A final line without its newline is still read.
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    if [ "$mode" = copy ] && [ "$n" = 1 ]; then
      [[ "$line" =~ ^#\ revision\ [0-9a-f]{40}$ ]] || {
        echo "pinned launcher: $file: line 1 is not '# revision <40-hex commit>'; rejecting the file" >&2
        return 1
      }
      continue
    fi
    [ -n "$line" ] || continue
    [ "${line#\#}" = "$line" ] || continue
    # Exactly four fields, single spaces, nothing around them.
    IFS=' ' read -r system version path sha rest <<<"$line"
    if [ -n "$rest" ] || [ -z "$sha" ] || [ "$line" != "$system $version $path $sha" ] ||
      [[ "$line" == *[[:cntrl:]]* ]] ||
      [[ "$AH_LAUNCHER_SYSTEMS" != *" $system "* ]] ||
      ! [[ "$sha" =~ ^[0-9a-f]{64}$ ]] ||
      ! ah_launcher_valid_store_path "$path"; then
      echo "pinned launcher: $file:$n: not a closure row ('<system> <framework version> <store path> <sha256>'); rejecting the file" >&2
      return 1
    fi
    if [[ "$seen" == *" $system:$path "* ]]; then
      echo "pinned launcher: $file:$n: a second row for $system and $path; rejecting the file" >&2
      return 1
    fi
    seen="$seen$system:$path "
    rows="$rows$line"$'\n'
  done <"$file"
  if [ "$mode" = copy ] && [ "$n" = 0 ]; then
    echo "pinned launcher: $file is empty: no '# revision <40-hex commit>' line; rejecting the file" >&2
    return 1
  fi
  printf '%s' "$rows"
}

# Write to stdout the launcher for store path $1 and configuration path $2,
# from template $3 (default: the vendored one). The template must match its
# listed sha256, hold the configuration placeholder as line 2 and the prek
# placeholder line exactly once; the result is the template with those two
# lines substituted and every other byte unchanged.
ah_launcher_render() {
  local path="$1" config="$2" template="${3:-$AH_LAUNCHER_TEMPLATE}" sha listed count line n=0 last=0
  ah_launcher_valid_store_path "$path" || {
    echo "pinned launcher: '$path' is not a store path a launcher may name" >&2
    return 1
  }
  ah_launcher_listed_config "$config" || {
    echo "pinned launcher: '$config' is not a configuration path the template lists ($AH_LAUNCHER_CONFIG_PATHS)" >&2
    return 1
  }
  sha="$(ah_launcher_sha256 "$template")" || return 1
  line="${template##*/}"
  listed="$(ah_launcher_template_sha256 "${line%.sh}")" || listed="$AH_LAUNCHER_TEMPLATE_SHA256"
  [ "$sha" = "$listed" ] || {
    echo "pinned launcher: $template has sha256 $sha, not the listed $listed" >&2
    return 1
  }
  count="$(grep -c -x -F -e "$AH_LAUNCHER_PREK_PLACEHOLDER" "$template")" || count=0
  [ "$count" = 1 ] || {
    echo "pinned launcher: $template holds the line $AH_LAUNCHER_PREK_PLACEHOLDER $count times, not once" >&2
    return 1
  }
  [ "$(sed -n 2p "$template")" = "$AH_LAUNCHER_CONFIG_PLACEHOLDER" ] || {
    echo "pinned launcher: line 2 of $template is not $AH_LAUNCHER_CONFIG_PLACEHOLDER" >&2
    return 1
  }
  # Line by line: only the two placeholder lines change; every other line,
  # and whether the last one ends in a newline, is copied as it is.
  while IFS= read -r line || {
    last=1
    [ -n "$line" ]
  }; do
    n=$((n + 1))
    if [ "$n" = 2 ]; then
      line="# facet-config: $config"
    elif [ "$line" = "$AH_LAUNCHER_PREK_PLACEHOLDER" ]; then
      line="PREK=$path"
    fi
    if [ "$last" = 1 ]; then printf '%s' "$line"; else printf '%s\n' "$line"; fi
  done <"$template"
}

# The sha256 a closure row holds for the launcher in file $1, written from the
# template named $2: with its configuration line (line 2) put back to the
# placeholder, so that it is the same for every configuration path; for
# agent-harbor-prek-v1, of the launcher as written.
ah_launcher_row_sha256() {
  if [ "$2" = agent-harbor-prek-v1 ]; then
    ah_launcher_sha256 "$1"
  else
    sed "2s/.*/$AH_LAUNCHER_CONFIG_PLACEHOLDER/" "$1" | ah_launcher_sha256 -
  fi
}

# Whether the launcher body in file $1 is one this host accepts. It is judged
# by the listed template it names on line 3. The rows
# come from the installer's copy $3 (default: that template's own), never
# from a work tree; $2 names the system (default: this host's). Accepted when
# the body equals the template with the configuration path it declares on
# line 2 (one the template lists) and the store path of a row for that system
# substituted in, and its row sha256 is that row's. Exit 0 accepted, 1 refused,
# with the reason on stderr.
ah_launcher_accepts() {
  local body="$1" system="${2:-}" copy="${3:-}" name rows body_sha declared config row_system version path sha
  name="$(ah_launcher_template_of "$body")" || name="$AH_LAUNCHER_TEMPLATE_NAME"
  [ -n "$copy" ] || copy="$(ah_launcher_rows_copy "$name")"
  if [ -z "$system" ]; then
    system="$(ah_launcher_system)" || {
      echo "pinned launcher: this host has no system a closure row can name" >&2
      return 1
    }
  fi
  rows="$(ah_launcher_read_rows "$copy" copy)" || {
    echo "pinned launcher: $body: not listed (the closure rows cannot be read)" >&2
    return 1
  }
  [ -f "$body" ] && [ -r "$body" ] || {
    echo "pinned launcher: $body is not a readable file" >&2
    return 1
  }
  declared="$(sed -n 2p "$body")"
  config="${declared#\# facet-config: }"
  if [ "$config" = "$declared" ] || ! ah_launcher_listed_config "$config"; then
    echo "pinned launcher: $body declares no configuration the template lists; not listed" >&2
    return 1
  fi
  body_sha="$(ah_launcher_row_sha256 "$body" "$name")" || return 1
  while read -r row_system version path sha; do
    [ "$row_system" = "$system" ] && [ "$sha" = "$body_sha" ] || continue
    if ah_launcher_render "$path" "$config" "$AH_LAUNCHER_HOOKS_DIR/$name.sh" | cmp -s - "$body"; then
      return 0
    fi
  done <<<"$rows"
  echo "pinned launcher: $body is not the listed template with a listed store path for $system; not listed" >&2
  return 1
}
