# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words vstatus vdetail tolower inprimary RSTART RLENGTH keyver vurl aurl vpath apath descs
# shellcheck shell=bash
#
# Library behind scripts/check-public-channels.sh: one probe per public release
# channel, each reading the version the channel serves WITHOUT credentials.
# The channel list, the order and the "Version read from" rules are those of
# specs/Packaging.md, "Public Release Channels" (PKG-AREQ1 to PKG-AREQ4).
#
# Source this file; it defines functions only and runs nothing. It never calls
# `exit` and keeps no state between calls: a probe is told its scratch
# directory and the version it expects, prints one or more result records on
# stdout, and returns 0. A channel that cannot be read is a result
# (UNREADABLE), not a failure of the library, so a consumer decides how to
# react. Works with bash 3.2 and later (no mapfile, no associative arrays).
#
# Result record, one per line, fields separated by a TAB (an empty field is
# written `-`, because `read` collapses adjacent tabs):
#
#   channel  version-found  source-url  STATUS  detail
#
# STATUS is one of
#   OK          the channel serves the expected version
#   LAGS        the channel serves another version, or lacks the expected one
#   UNREADABLE  the version could not be read anonymously (404, timeout,
#               unparsable index, missing tool)
#   MACOS       the version is right but PKG-AREQ4 is violated: the channel's
#               macOS entry names or offers an Intel build, or the website
#               does not say Apple Silicon
#   RETIRED     the channel still serves a package that PKG-AREQ10 retired:
#               a package repository that carries the CLI-only
#               agent-harbor-cli, or a Homebrew tap with the CLI-only formula
#               Formula/agent-harbor.rb. It is not current, so it fails the run
#   INFO        informational only: the row is reported but is not a public
#               channel today, so it never fails the run. Only the GitHub
#               release repository (channel 2) uses it, while that repository
#               is internal (specs/Packaging.md, "Not a public channel")
# and a probe reports the worst status among its checks, in the order
# UNREADABLE, LAGS, RETIRED, MACOS, OK. INFO is not part of that order: it
# replaces the whole result of a row that cannot be a failure.
#
# Parsing is separate from fetching. The fetchers are `channel_head` and
# `channel_get`; every parser (`pc_parse_*`) takes text or a file and does no
# I/O of its own, so it is tested against recorded bytes.
#
# Environment (read at call time):
#   CHANNEL_FIXTURES_DIR  serve every request from files in this directory
#                         instead of the network (tests; see channel_head)
#   CHANNEL_RECORD_DIR    after a live request, store its response in this
#                         directory in the fixture layout (how fixtures are
#                         recorded: run the probe live with this set)
#   CHANNEL_MAX_TIME      per-request time limit in seconds (default 30)
#   CHANNEL_CONNECT_TIME  per-request connect limit in seconds (default 10)

# Public endpoints, from the Public Release Channels table of
# specs/Packaging.md. Constants, not configuration: the table is the contract.
PC_WEBSITE_URL="https://get.agent-harbor.com"
PC_RELEASE_REPO_LATEST_URL="https://github.com/agent-harbor/agent-harbor-public/releases/latest"
PC_DOWNLOADS_URL="https://downloads.agent-harbor.com"
PC_APT_URL="https://apt.agent-harbor.com"
PC_YUM_URL="https://yum.agent-harbor.com"
PC_ARCH_URL="https://arch.agent-harbor.com"
PC_APK_URL="https://apk.agent-harbor.com"
PC_TAP_RELEASES_URL="https://github.com/agent-harbor/homebrew-tap/releases/latest"
PC_TAP_RAW_URL="https://raw.githubusercontent.com/agent-harbor/homebrew-tap/main"
PC_INSTALL_URL="https://install.agent-harbor.com/install.sh"
PC_NIXPKGS_PACKAGE_URL="https://raw.githubusercontent.com/agent-harbor/nixpkgs/agent-harbor/pkgs/by-name/ag/agent-harbor/package.nix"

# ---------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------

# Print "x" if $1 is a plain release version (no leading v): 1.2.3, optionally
# with a -prerelease suffix. Rejects everything else, so a version taken from
# the command line can be put into a URL and a pattern safely.
pc_valid_version() {
  [[ "${1:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]
}

# Rank of a status, higher is worse.
pc_rank() {
  case "$1" in
  UNREADABLE) echo 4 ;;
  LAGS) echo 3 ;;
  RETIRED) echo 2 ;;
  MACOS) echo 1 ;;
  *) echo 0 ;;
  esac
}

# The worst of the given statuses (OK when none is given).
pc_worst() {
  local best=OK s
  for s in "$@"; do
    if [ "$(pc_rank "$s")" -gt "$(pc_rank "$best")" ]; then
      best="$s"
    fi
  done
  printf '%s' "$best"
}

# Join the non-empty arguments with "; ".
pc_join() {
  local out="" part
  for part in "$@"; do
    [ -n "$part" ] || continue
    out="${out:+$out; }$part"
  done
  printf '%s' "$out"
}

# pc_result CHANNEL VERSION URL STATUS [DETAIL]: print one result record.
pc_result() {
  local detail="${5:-}"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\t%s\t%s\t%s\t%s\n' "$1" "${2:--}" "$3" "$4" "${detail:--}"
}

# Reduce a package manager's version string to the upstream version: drop an
# epoch ("0:") and a trailing packaging revision ("-1", "-r1").
#   0:0.6.17-1 -> 0.6.17    0.6.17-r1 -> 0.6.17    1.0 -> 1.0
pc_upstream_version() {
  local v="${1#[0-9]*:}"
  case "$v" in
  *-*) v="${v%-r[0-9]*}" ;;
  esac
  case "$v" in
  *-[0-9]*) v="${v%-[0-9]*}" ;;
  esac
  printf '%s' "$v"
}

# ---------------------------------------------------------------------------
# Fetching (the only functions that touch the network or the fixtures)
# ---------------------------------------------------------------------------

# Fixture file name stem for a URL: scheme dropped, "/" written "__".
pc_fixture_key() {
  local k="${1#*://}"
  printf '%s' "${k//\//__}"
}

# The last HTTP response's header block of raw `curl -i` output, CRs removed.
# A proxy's "200 Connection Established" and any "100 Continue" come first and
# are dropped; only the response to the request itself counts.
pc_last_header_block() {
  tr -d '\r' | awk '/^HTTP\//{buf=""} {buf = buf $0 "\n"} END{printf "%s", buf}'
}

# Drop the response headers a fixture does not need and a secret scanner would
# flag: cookies (GitHub hands an anonymous visitor a session cookie), the
# bulky content-security-policy, and per-request ids. Applied when recording.
# The CR of each header line's CRLF ending (RFC 9112 section 2.2) is dropped
# too: fixtures are committed with LF endings (the repository's CRLF guard
# refuses a new file that has CRLF), and every reader strips CRs anyway.
pc_scrub_headers() {
  tr -d '\r' | awk 'tolower($0) !~ /^(set-cookie|content-security-policy|report-to|nel|x-github-request-id|cf-ray):/'
}

# HTTP status code of a header block.
pc_http_status() {
  awk '/^HTTP\//{code=$2} END{print code}' <<<"$1"
}

# Value of header $2 (any case) in header block $1.
pc_header_value() {
  awk -v want="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')" '
    { i = index($0, ":"); if (i == 0) next
      name = tolower(substr($0, 1, i - 1))
      if (name == want) { v = substr($0, i + 1); sub(/^[ \t]+/, "", v); print v; exit } }' <<<"$1"
}

# channel_head URL: print the response headers of an unauthenticated HEAD
# request (redirects are NOT followed: the Location header is the answer for
# a "releases/latest" URL). Returns 1 and prints a reason when no response
# could be had (transport error, timeout, no fixture).
#
# With CHANNEL_FIXTURES_DIR set, the headers come from
# $CHANNEL_FIXTURES_DIR/<pc_fixture_key URL>.head instead.
channel_head() {
  local url="$1" raw rc key
  key="$(pc_fixture_key "$url")"
  if [ -n "${CHANNEL_FIXTURES_DIR:-}" ]; then
    if [ -f "${CHANNEL_FIXTURES_DIR}/${key}.head" ]; then
      pc_last_header_block <"${CHANNEL_FIXTURES_DIR}/${key}.head"
      return 0
    fi
    printf 'no fixture for HEAD %s' "$url"
    return 1
  fi
  raw="$(curl -sS -I --connect-timeout "${CHANNEL_CONNECT_TIME:-10}" \
    --max-time "${CHANNEL_MAX_TIME:-30}" -A "agent-harbor-channel-probe" "$url" 2>&1)"
  rc=$?
  if [ "$rc" -ne 0 ]; then
    printf 'curl exit %s' "$rc"
    return 1
  fi
  if [ -n "${CHANNEL_RECORD_DIR:-}" ]; then
    printf '%s\n' "$raw" | pc_scrub_headers >"${CHANNEL_RECORD_DIR}/${key}.head"
  fi
  printf '%s' "$raw" | pc_last_header_block
}

# channel_get URL OUTFILE: download the body of an unauthenticated GET to
# OUTFILE. Returns 0 for a 2xx response. Otherwise prints a reason ("HTTP 404",
# "curl exit 28", "no fixture for ...") and returns 1.
#
# With CHANNEL_FIXTURES_DIR set, the body is <key>.body and the status line is
# read from <key>.head when that exists (200 otherwise).
channel_get() {
  local url="$1" out="$2" key status rc head
  key="$(pc_fixture_key "$url")"
  if [ -n "${CHANNEL_FIXTURES_DIR:-}" ]; then
    status=200
    if [ -f "${CHANNEL_FIXTURES_DIR}/${key}.head" ]; then
      head="$(pc_last_header_block <"${CHANNEL_FIXTURES_DIR}/${key}.head")"
      status="$(pc_http_status "$head")"
    elif [ ! -f "${CHANNEL_FIXTURES_DIR}/${key}.body" ]; then
      printf 'no fixture for GET %s' "$url"
      return 1
    fi
    case "$status" in
    2??) ;;
    *)
      printf 'HTTP %s' "$status"
      return 1
      ;;
    esac
    if [ ! -f "${CHANNEL_FIXTURES_DIR}/${key}.body" ]; then
      printf 'no fixture body for GET %s' "$url"
      return 1
    fi
    cp -- "${CHANNEL_FIXTURES_DIR}/${key}.body" "$out"
    return 0
  fi
  head="$(mktemp "${out}.head.XXXXXX")" || {
    printf 'mktemp failed'
    return 1
  }
  curl -sS --connect-timeout "${CHANNEL_CONNECT_TIME:-10}" \
    --max-time "${CHANNEL_MAX_TIME:-30}" -A "agent-harbor-channel-probe" \
    -D "$head" -o "$out" "$url" 2>/dev/null
  rc=$?
  if [ "$rc" -ne 0 ]; then
    printf 'curl exit %s' "$rc"
    rm -f -- "$head"
    return 1
  fi
  if [ -n "${CHANNEL_RECORD_DIR:-}" ]; then
    pc_scrub_headers <"$head" >"${CHANNEL_RECORD_DIR}/${key}.head"
    cp -- "$out" "${CHANNEL_RECORD_DIR}/${key}.body"
  fi
  status="$(pc_last_header_block <"$head" | awk '/^HTTP\//{c=$2} END{print c}')"
  rm -f -- "$head"
  case "$status" in
  2??) return 0 ;;
  *)
    printf 'HTTP %s' "$status"
    return 1
    ;;
  esac
}

# ---------------------------------------------------------------------------
# Parsers: text or file in, value out, no I/O
# ---------------------------------------------------------------------------

# Version from the Location header of a "releases/latest" redirect, given the
# response's header block. Prints the version without "v"; on failure prints a
# reason and returns 1 (a 404 here is how an internal repository looks to an
# anonymous visitor).
pc_parse_release_redirect() {
  local headers="$1" status loc ver
  status="$(pc_http_status "$headers")"
  case "$status" in
  301 | 302 | 303 | 307 | 308) ;;
  *)
    printf 'HTTP %s anonymously' "${status:-none}"
    return 1
    ;;
  esac
  loc="$(pc_header_value "$headers" location)"
  case "$loc" in
  */releases/tag/*)
    ver="${loc##*/releases/tag/}"
    ver="${ver#v}"
    printf '%s' "$ver"
    ;;
  *)
    printf 'redirect to %s names no release tag' "${loc:-nowhere}"
    return 1
    ;;
  esac
}

# Print the distinct "releases/latest" link targets of an HTML file, one per
# line: a GitHub releases page the website may link to as a download entry
# point.
pc_parse_release_links() {
  grep -o 'href="[^"]*/releases/latest"' "$1" | sed -e 's/^href="//' -e 's/"$//' | sort -u
}

# Print the distinct links of an HTML file to a `latest` alias on
# downloads.agent-harbor.com, one per line: the website's download entry points
# (`macosDmgUrl` and `linuxPortableUrl` in apps/agent-harbor.com).
pc_parse_download_links() {
  grep -oE 'href="https://downloads\.agent-harbor\.com/[^"/]+/latest/[^"]+"' "$1" |
    sed -e 's/^href="//' -e 's/"$//' | sort -u
}

# pc_versioned_download_url ALIAS_URL VERSION: the versioned counterpart of a
# `latest` alias on downloads.agent-harbor.com: `/latest/` becomes `/v<ver>/`
# and `-latest-` in the file name becomes `-<ver>-`.
#   .../macos/latest/AgentHarbor-latest-arm64.dmg -> .../macos/v0.6.17/AgentHarbor-0.6.17-arm64.dmg
pc_versioned_download_url() {
  local url="$1" ver="$2" dir file
  dir="${url%/*}"
  file="${url##*/}"
  dir="${dir%/latest}/v${ver}"
  printf '%s/%s' "$dir" "${file//-latest-/-${ver}-}"
}

# `name<TAB>upstream-version` per package in a Debian Packages index file.
pc_parse_apt_packages() {
  awk -F': ' '
    $1 == "Package" { name = $2 }
    $1 == "Version" && name != "" { print name "\t" $2; name = "" }' "$1" |
    while IFS=$'\t' read -r n v; do
      printf '%s\t%s\n' "$n" "$(pc_upstream_version "$v")"
    done
}

# Path (relative to the repository root) of the primary metadata file named by
# a repomd.xml file.
pc_parse_repomd_primary() {
  awk '
    /<data type="primary">/ { inprimary = 1 }
    inprimary && /<location / {
      if (match($0, /href="[^"]*"/)) { print substr($0, RSTART + 6, RLENGTH - 7); exit }
    }
    /<\/data>/ { inprimary = 0 }' "$1"
}

# `name<TAB>version` per package in an uncompressed YUM primary.xml file. The
# <name> element precedes the <version epoch= ver= rel=> element in a package.
pc_parse_yum_primary() {
  awk '
    /<name>/ { s = $0; sub(/.*<name>/, "", s); sub(/<\/name>.*/, "", s); name = s }
    /<version / && name != "" {
      if (match($0, /ver="[^"]*"/)) { print name "\t" substr($0, RSTART + 5, RLENGTH - 6); name = "" }
    }' "$1"
}

# `name<TAB>upstream-version` per package from the concatenated `desc` files
# of an Arch repository database (stdin): %NAME% and %VERSION% each precede
# their value on the next line.
pc_parse_arch_desc() {
  awk '
    $0 == "%NAME%" { want = "n"; next }
    $0 == "%VERSION%" { want = "v"; next }
    want == "n" { name = $0; want = ""; next }
    want == "v" { print name "\t" $0; want = ""; name = "" }' |
    while IFS=$'\t' read -r n v; do
      printf '%s\t%s\n' "$n" "$(pc_upstream_version "$v")"
    done
}

# `name<TAB>upstream-version` per package of an APKINDEX (stdin): the P: and
# V: lines of each blank-line separated record.
pc_parse_apkindex() {
  awk '
    /^P:/ { name = substr($0, 3) }
    /^V:/ { if (name != "") { print name "\t" substr($0, 3); name = "" } }' |
    while IFS=$'\t' read -r n v; do
      printf '%s\t%s\n' "$n" "$(pc_upstream_version "$v")"
    done
}

# Value of `RELEASE_VERSION = "x"` in a Homebrew formula file.
pc_parse_formula_version() {
  sed -n 's/^[[:space:]]*RELEASE_VERSION[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1
}

# Value of the first `version "x"` in a Homebrew cask file.
pc_parse_cask_version() {
  sed -n 's/^[[:space:]]*version[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1
}

# Value of the first `version = "x";` in the nixpkgs package expression.
pc_parse_nix_version() {
  sed -n 's/^[[:space:]]*version[[:space:]]*=[[:space:]]*"\([^"]*\)";.*/\1/p' "$1" | head -n 1
}

# ---------------------------------------------------------------------------
# Shared verdicts
# ---------------------------------------------------------------------------

# pc_packages_verdict EXPECTED KEY_PACKAGE [RETIRED_PACKAGE...]: read
# `name<TAB>version` lines from stdin and print `version<TAB>STATUS<TAB>detail`
# for the whole repository. A package manager installs the HIGHEST version it
# is offered, so each package counts at its highest version: a stale "1.0"
# package outranks 0.6.17 and makes the repository LAG. The reported version is
# KEY_PACKAGE's. A RETIRED_PACKAGE (the CLI-only agent-harbor-cli, PKG-AREQ10)
# must not be in the repository at all: its presence is RETIRED, whatever its
# version, and it takes no part in the version comparison.
pc_packages_verdict() {
  local expected="$1" key_pkg="$2" data name max keyver="" bad="" retired="" status
  shift 2
  data="$(cat)"
  if [ -z "$data" ]; then
    printf -- '-\tUNREADABLE\tno packages found in the index\n'
    return 0
  fi
  for name in $(printf '%s\n' "$data" | cut -f1 | sort -u); do
    max="$(printf '%s\n' "$data" | awk -F'\t' -v n="$name" '$1 == n { print $2 }' | sort -V | tail -n 1)"
    case " $* " in
    *" $name "*)
      retired="${retired:+$retired, }$name=$max"
      continue
      ;;
    esac
    if [ "$name" = "$key_pkg" ]; then keyver="$max"; fi
    if [ "$max" != "$expected" ]; then
      bad="${bad:+$bad, }$name=$max"
    fi
  done
  if [ -z "$keyver" ]; then
    bad="${bad:+$bad, }$key_pkg absent"
  fi
  status=OK
  [ -z "$retired" ] || status=RETIRED
  [ -z "$bad" ] || status=LAGS
  printf '%s\t%s\t%s\n' "${keyver:--}" "$status" "$(pc_join "${bad:+highest version differs from $expected: $bad}" \
    "${retired:+carries the retired $retired (PKG-AREQ10)}")" | sed 's/\t$/\t-/'
}

# pc_alias_matches HEADERS_A HEADERS_B: succeed when two header blocks describe
# the same object: equal ETag when both carry one, else equal content-length.
# The "latest" aliases on downloads.agent-harbor.com carry no version, so a
# copy of the versioned file is the only evidence of what they serve.
pc_alias_matches() {
  local ea eb la lb
  ea="$(pc_header_value "$1" etag)"
  eb="$(pc_header_value "$2" etag)"
  if [ -n "$ea" ] && [ -n "$eb" ]; then
    [ "$ea" = "$eb" ]
    return
  fi
  la="$(pc_header_value "$1" content-length)"
  lb="$(pc_header_value "$2" content-length)"
  [ -n "$la" ] && [ "$la" = "$lb" ]
}

# pc_download_pair CHANNEL EXPECTED VERSIONED_URL ALIAS_URL: print the verdict
# `version<TAB>STATUS<TAB>detail` for a versioned download and its latest alias.
pc_download_pair() {
  local expected="$1" vurl="$2" aurl="$3" vh ah reason vs as
  if ! vh="$(channel_head "$vurl")"; then
    printf -- '-\tUNREADABLE\t%s\n' "$vh"
    return 0
  fi
  vs="$(pc_http_status "$vh")"
  case "$vs" in
  200) ;;
  404)
    printf -- '-\tLAGS\tv%s is not published (HTTP 404)\n' "$expected"
    return 0
    ;;
  *)
    printf -- '-\tUNREADABLE\tHTTP %s for the versioned path\n' "${vs:-none}"
    return 0
    ;;
  esac
  if ! ah="$(channel_head "$aurl")"; then
    printf -- '-\tUNREADABLE\talias: %s\n' "$ah"
    return 0
  fi
  as="$(pc_http_status "$ah")"
  case "$as" in
  200) ;;
  *)
    reason="alias answers HTTP ${as:-none}"
    printf -- '-\tUNREADABLE\t%s\n' "$reason"
    return 0
    ;;
  esac
  if pc_alias_matches "$vh" "$ah"; then
    printf '%s\tOK\t-\n' "$expected"
  else
    printf -- 'unknown\tLAGS\tlatest alias is not v%s (etag/size differ from the versioned file)\n' "$expected"
  fi
}

# pc_intel_offered URL...: succeed (and print the URLs) when any of them
# answers 200, i.e. an Intel macOS build is offered (PKG-AREQ4).
pc_intel_offered() {
  local u h found=""
  for u in "$@"; do
    if h="$(channel_head "$u")" && [ "$(pc_http_status "$h")" = "200" ]; then
      found="${found:+$found, }$u"
    fi
  done
  [ -n "$found" ] || return 1
  printf '%s' "$found"
}

# ---------------------------------------------------------------------------
# Probes, in the order of the channel table (website first, PKG-AREQ2).
# Each: probe_X SCRATCH_DIR EXPECTED_VERSION; prints result records; returns 0.
# ---------------------------------------------------------------------------

# Channel 1: the website. Its page renders no version; the download entry
# points are links, and the version is what each link serves anonymously:
#   - a link to a `latest` alias on downloads.agent-harbor.com (the site's
#     macOS and Linux downloads) is current when the alias is the same object
#     as the versioned file (pc_download_pair);
#   - a link to a GitHub `releases/latest` page (the site once linked the
#     internal repository's) is current when it redirects to the tag.
# Also PKG-AREQ4: the page must say Apple Silicon and must not name Intel.
probe_website() {
  local scratch="$1" expected="$2" page rel_links dl_links link ver reason found="" detail="" status mac=""
  local versions="" link_status="OK" first_link="" verdict vstatus vdetail vurl
  page="$(mktemp "${scratch}/website.XXXXXX")"
  if ! reason="$(channel_get "$PC_WEBSITE_URL" "$page")"; then
    pc_result website - "$PC_WEBSITE_URL" UNREADABLE "page: $reason"
    return 0
  fi
  dl_links="$(pc_parse_download_links "$page")"
  rel_links="$(pc_parse_release_links "$page")"
  if [ -z "$dl_links$rel_links" ]; then
    pc_result website - "$PC_WEBSITE_URL" UNREADABLE "the page links to no download entry point (a downloads.agent-harbor.com latest alias or a releases/latest page)"
    return 0
  fi
  for link in $dl_links; do
    first_link="${first_link:-$link}"
    # An Intel macOS link is PKG-AREQ4's finding (below), not a version to read.
    case "$link" in
    */macos/*x86_64*) continue ;;
    esac
    vurl="$(pc_versioned_download_url "$link" "$expected")"
    verdict="$(pc_download_pair "$expected" "$vurl" "$link")"
    IFS=$'\t' read -r ver vstatus vdetail <<<"$verdict"
    if [ "$vstatus" = OK ]; then
      versions="${versions:+$versions,}$ver"
    else
      # A bad alias has no version to report ("-" or "unknown").
      link_status="$(pc_worst "$link_status" "$vstatus")"
      detail="$(pc_join "$detail" "$link: ${vdetail#-}")"
    fi
  done
  for link in $rel_links; do
    first_link="${first_link:-$link}"
    if ver="$(probe_release_redirect "$link")"; then
      versions="${versions:+$versions,}$ver"
      if [ "$ver" != "$expected" ]; then
        link_status="$(pc_worst "$link_status" LAGS)"
        detail="$(pc_join "$detail" "$link serves $ver")"
      fi
    else
      link_status="$(pc_worst "$link_status" UNREADABLE)"
      detail="$(pc_join "$detail" "$link: $ver")"
    fi
  done
  found="$(printf '%s' "$versions" | tr ',' '\n' | sort -u | paste -sd, -)"
  # PKG-AREQ4 wording check. The page must not name Intel or link an Intel
  # macOS download. It must say Apple Silicon in its text: link targets are
  # stripped first, because every DMG link names `arm64` whatever the page says.
  if grep -qiE 'intel' "$page"; then
    mac="the page names Intel"
  elif grep -qE 'downloads\.agent-harbor\.com/macos/[^"]*x86_64' "$page"; then
    mac="the page links an Intel macOS download"
  elif ! sed -e 's/href="[^"]*"//g' "$page" | grep -qiE 'apple silicon|arm64|m-series'; then
    mac="the page does not say Apple Silicon"
  fi
  status="$link_status"
  if [ -n "$mac" ]; then
    status="$(pc_worst "$status" MACOS)"
    detail="$(pc_join "$detail" "PKG-AREQ4: $mac")"
  fi
  pc_result website "${found:--}" "${first_link}" "$status" "$detail"
}

# probe_release_redirect URL: print the version a releases/latest URL
# redirects to, or a reason (return 1).
probe_release_redirect() {
  local headers
  if ! headers="$(channel_head "$1")"; then
    printf '%s' "$headers"
    return 1
  fi
  pc_parse_release_redirect "$headers"
}

# Channel 2: the GitHub release repository. NOT a public channel while the
# repository is internal (specs/Packaging.md, "Not a public channel": an
# anonymous `releases/latest` answers 404), so an anonymous reader cannot see
# it and the row is informational: INFO, which never fails the run. The check is
# not dropped: when the repository is made public (a human decision), the page
# becomes readable, and this probe then holds it to the same standard as every
# public channel (OK, or LAGS when it serves another version).
probe_release_repo() {
  local expected="$2" ver status=OK detail=""
  if ver="$(probe_release_redirect "$PC_RELEASE_REPO_LATEST_URL")"; then
    if [ "$ver" != "$expected" ]; then
      status=LAGS
      detail="latest release is $ver"
    fi
  else
    detail="not a public channel while agent-harbor-public is internal (specs/Packaging.md, \"Not a public channel\"); not readable anonymously: $ver"
    ver=-
    status=INFO
  fi
  pc_result github-release-repo "$ver" "$PC_RELEASE_REPO_LATEST_URL" "$status" "$detail"
}

# Channel 3: direct downloads. Versioned paths exist; the latest aliases carry
# no version, so each is compared with the versioned file. Intel macOS paths
# must not exist (PKG-AREQ4).
probe_downloads() {
  local expected="$2" base="$PC_DOWNLOADS_URL" out ver status detail intel mac_status
  # name:versioned path:alias path
  local spec name vpath apath rest
  for spec in \
    "downloads-macos-tarball|macos/v${expected}/ah-macos-arm64.tar.gz|macos/latest/ah-macos-arm64.tar.gz|macos/v${expected}/ah-macos-x86_64.tar.gz" \
    "downloads-macos-dmg|macos/v${expected}/AgentHarbor-${expected}-arm64.dmg|macos/latest/AgentHarbor-latest-arm64.dmg|macos/latest/AgentHarbor-latest-x86_64.dmg" \
    "downloads-linux-portable|linux/v${expected}/agent-harbor-portable-${expected}-x86_64-linux.tar.gz|linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz|"; do
    name="${spec%%|*}"
    rest="${spec#*|}"
    vpath="${rest%%|*}"
    rest="${rest#*|}"
    apath="${rest%%|*}"
    intel="${rest#*|}"
    out="$(pc_download_pair "$expected" "$base/$vpath" "$base/$apath")"
    IFS=$'\t' read -r ver status detail <<<"$out"
    detail="${detail#-}"
    if [ -n "$intel" ] && intel="$(pc_intel_offered "$base/$intel")"; then
      mac_status=MACOS
      status="$(pc_worst "$status" "$mac_status")"
      detail="$(pc_join "$detail" "PKG-AREQ4: Intel build offered at $intel")"
    fi
    pc_result "$name" "$ver" "$base/$apath" "$status" "$detail"
  done
}

# Channel 3, Windows: windows/latest/SHA256SUMS, the file the Windows install
# script and the Windows updater read (specs/Packaging.md, row 3 and "Windows
# Updates"). Its file names give the version; it must be served with
# Cache-Control: no-cache (a cached copy would hold back every updater), list
# the x64 MSI, carry the hashes of windows/v<ver>/SHA256SUMS, and name only
# files that answer 200 on HEAD at windows/v<ver>/.
#
# probe_downloads_windows SCRATCH EXPECTED [BASE]: BASE is the windows/
# directory to read, by default the published one; check-public-channels.sh
# --prefix passes a release dry run's _staging/<run id>/windows instead.
probe_downloads_windows() {
  local scratch="$1" expected="$2" base="${3:-$PC_DOWNLOADS_URL/windows}"
  local url="$base/latest/SHA256SUMS" body vbody headers reason cache versions ver name code
  local status=OK detail=""
  body="$scratch/windows-latest-SHA256SUMS"
  vbody="$scratch/windows-versioned-SHA256SUMS"
  if ! reason="$(channel_get "$url" "$body")"; then
    pc_result downloads-windows-msi - "$url" UNREADABLE "$reason"
    return 0
  fi
  versions="$(sed -n 's/^[0-9a-f]\{64\} [ *]AgentHarbor-\(.*\)-\(x64\|arm64\)\.msi$/\1/p' "$body" | sort -u)"
  if [ -z "$versions" ]; then
    pc_result downloads-windows-msi - "$url" UNREADABLE "it names no AgentHarbor-<ver>-<arch>.msi"
    return 0
  fi
  if [ "$(printf '%s\n' "$versions" | wc -l | tr -d ' ')" -ne 1 ]; then
    pc_result downloads-windows-msi - "$url" UNREADABLE "it names more than one version: $(printf '%s' "$versions" | tr '\n' ' ')"
    return 0
  fi
  ver="$versions"
  if [ "$ver" != "$expected" ]; then
    status=LAGS
    detail="$(pc_join "$detail" "names $ver, not $expected")"
  fi
  if ! grep -q "^[0-9a-f]\{64\} [ *]AgentHarbor-${ver//./\\.}-x64\.msi$" "$body"; then
    status="$(pc_worst "$status" LAGS)"
    detail="$(pc_join "$detail" "no x64 MSI is listed")"
  fi
  if headers="$(channel_head "$url")"; then
    cache="$(pc_header_value "$headers" cache-control)"
    case "$cache" in
    *no-cache*) ;;
    *)
      status="$(pc_worst "$status" LAGS)"
      detail="$(pc_join "$detail" "served with Cache-Control: ${cache:-none}, not no-cache")"
      ;;
    esac
  else
    status="$(pc_worst "$status" UNREADABLE)"
    detail="$(pc_join "$detail" "HEAD $url: $headers")"
  fi
  if reason="$(channel_get "$base/v${ver}/SHA256SUMS" "$vbody")"; then
    if ! cmp -s "$body" "$vbody"; then
      status="$(pc_worst "$status" LAGS)"
      detail="$(pc_join "$detail" "its hashes differ from v${ver}/SHA256SUMS")"
    fi
  else
    status="$(pc_worst "$status" LAGS)"
    detail="$(pc_join "$detail" "v${ver}/SHA256SUMS: $reason")"
  fi
  for name in $(sed -n 's/^[0-9a-f]\{64\} [ *]\(.*\)$/\1/p' "$body"); do
    if headers="$(channel_head "$base/v${ver}/$name")"; then
      code="$(pc_http_status "$headers")"
    else
      code="none ($headers)"
    fi
    if [ "$code" != 200 ]; then
      status="$(pc_worst "$status" LAGS)"
      detail="$(pc_join "$detail" "v${ver}/$name answers $code")"
    fi
  done
  pc_result downloads-windows-msi "$ver" "$url" "$status" "$detail"
}

# Run a package-index probe: verdict -> record.
pc_emit_repo() {
  local channel="$1" url="$2" verdict="$3" ver status detail
  IFS=$'\t' read -r ver status detail <<<"$verdict"
  pc_result "$channel" "$ver" "$url" "$status" "${detail#-}"
}

# Channel 4: APT. `Packages` lists `Version: 0:<ver>-1`.
probe_apt() {
  local scratch="$1" expected="$2" release packages reason
  local url="$PC_APT_URL/dists/stable/main/binary-amd64/Packages"
  release="$(mktemp "${scratch}/apt-release.XXXXXX")"
  packages="$(mktemp "${scratch}/apt-packages.XXXXXX")"
  if ! reason="$(channel_get "$PC_APT_URL/dists/stable/Release" "$release")"; then
    pc_result apt - "$PC_APT_URL/dists/stable/Release" UNREADABLE "Release: $reason"
    return 0
  fi
  if ! reason="$(channel_get "$url" "$packages")"; then
    pc_result apt - "$url" UNREADABLE "Packages: $reason"
    return 0
  fi
  pc_emit_repo apt "$url" "$(pc_parse_apt_packages "$packages" | pc_packages_verdict "$expected" agent-harbor agent-harbor-cli)"
}

# Channel 5: YUM. repomd.xml names the primary metadata, a compressed XML file.
probe_yum() {
  local scratch="$1" expected="$2" repomd primary_rel raw xml reason decompress_failed=0
  local url="$PC_YUM_URL/repodata/repomd.xml"
  repomd="$(mktemp "${scratch}/yum-repomd.XXXXXX")"
  if ! reason="$(channel_get "$url" "$repomd")"; then
    pc_result yum - "$url" UNREADABLE "repomd.xml: $reason"
    return 0
  fi
  primary_rel="$(pc_parse_repomd_primary "$repomd")"
  if [ -z "$primary_rel" ]; then
    pc_result yum - "$url" UNREADABLE "repomd.xml names no primary metadata"
    return 0
  fi
  url="$PC_YUM_URL/$primary_rel"
  raw="$(mktemp "${scratch}/yum-primary.XXXXXX")"
  xml="$(mktemp "${scratch}/yum-primary-xml.XXXXXX")"
  if ! reason="$(channel_get "$url" "$raw")"; then
    pc_result yum - "$url" UNREADABLE "primary metadata: $reason"
    return 0
  fi
  case "$primary_rel" in
  *.zst)
    if ! command -v zstd >/dev/null 2>&1; then
      pc_result yum - "$url" UNREADABLE "zstd is not installed, so the compressed primary metadata cannot be read"
      return 0
    fi
    zstd -dc -- "$raw" >"$xml" 2>/dev/null || decompress_failed=1
    ;;
  *.gz) gzip -dc -- "$raw" >"$xml" 2>/dev/null || decompress_failed=1 ;;
  *.xml) cp -- "$raw" "$xml" || decompress_failed=1 ;;
  *)
    pc_result yum - "$url" UNREADABLE "unknown compression of $primary_rel"
    return 0
    ;;
  esac
  if [ "$decompress_failed" -ne 0 ]; then
    pc_result yum - "$url" UNREADABLE "primary metadata does not decompress"
    return 0
  fi
  pc_emit_repo yum "$url" "$(pc_parse_yum_primary "$xml" | pc_packages_verdict "$expected" agent-harbor agent-harbor-cli)"
}

# Channel 6: Arch. The database is a tar of `<pkg>-<ver>/desc` entries.
probe_arch() {
  local scratch="$1" expected="$2" db reason descs
  # agent-harbor.db is the file pacman fetches (<Server>/<repo>.db); the
  # .db.tar.gz beside it is repo-add's name for the same bytes, and serving it
  # alone does not let pacman sync.
  local url="$PC_ARCH_URL/x86_64/agent-harbor.db"
  db="$(mktemp "${scratch}/arch-db.XXXXXX")"
  if ! reason="$(channel_get "$url" "$db")"; then
    pc_result arch - "$url" UNREADABLE "$reason"
    return 0
  fi
  if ! descs="$(tar -xzOf "$db" --wildcards '*/desc' 2>/dev/null)"; then
    pc_result arch - "$url" UNREADABLE "the database is not a readable tar.gz of desc entries"
    return 0
  fi
  pc_emit_repo arch "$url" "$(printf '%s\n' "$descs" | pc_parse_arch_desc | pc_packages_verdict "$expected" agent-harbor agent-harbor-cli)"
}

# Channel 7: Alpine. APKINDEX.tar.gz holds an `APKINDEX` member (and, when the
# index is signed, a `.SIGN.*` member before it).
probe_apk() {
  local scratch="$1" expected="$2" db reason index
  local url="$PC_APK_URL/v3.19/main/x86_64/APKINDEX.tar.gz"
  db="$(mktemp "${scratch}/apk-index.XXXXXX")"
  if ! reason="$(channel_get "$url" "$db")"; then
    pc_result apk - "$url" UNREADABLE "$reason"
    return 0
  fi
  if ! index="$(tar -xzOf "$db" APKINDEX 2>/dev/null)"; then
    pc_result apk - "$url" UNREADABLE "the archive has no readable APKINDEX member"
    return 0
  fi
  pc_emit_repo apk "$url" "$(printf '%s\n' "$index" | pc_parse_apkindex | pc_packages_verdict "$expected" agent-harbor agent-harbor-cli)"
}

# Compare one version with the expected one and print the record for a
# single-source channel: pc_single CHANNEL FOUND URL EXPECTED [EXTRA_STATUS EXTRA_DETAIL].
pc_single() {
  local channel="$1" found="$2" url="$3" expected="$4" status=OK detail="" extra_status="${5:-OK}" extra="${6:-}"
  if [ "$found" != "$expected" ]; then
    status=LAGS
    detail="serves $found"
  fi
  status="$(pc_worst "$status" "$extra_status")"
  pc_result "$channel" "$found" "$url" "$status" "$(pc_join "$detail" "$extra")"
}

# Channel 8: the Homebrew tap. Two sources: the tap's latest release and the
# cask's version. The CLI-only formula is retired in favour of the cask
# (PKG-AREQ10): while Formula/agent-harbor.rb is in the tap it is reported as a
# third line, RETIRED; once it is gone (HTTP 404) there is no line for it. A
# cask that names Intel violates PKG-AREQ4.
probe_homebrew() {
  local scratch="$1" expected="$2" ver reason file mac_status mac_detail
  local formula_url="$PC_TAP_RAW_URL/Formula/agent-harbor.rb" cask_url="$PC_TAP_RAW_URL/Casks/agent-harbor.rb"

  if ver="$(probe_release_redirect "$PC_TAP_RELEASES_URL")"; then
    pc_single homebrew-tap-release "$ver" "$PC_TAP_RELEASES_URL" "$expected"
  else
    pc_result homebrew-tap-release - "$PC_TAP_RELEASES_URL" UNREADABLE "$ver"
  fi

  file="$(mktemp "${scratch}/formula.XXXXXX")"
  if reason="$(channel_get "$formula_url" "$file")"; then
    ver="$(pc_parse_formula_version "$file")"
    pc_result homebrew-formula "${ver:--}" "$formula_url" RETIRED \
      "the CLI-only formula is retired in favour of the cask (PKG-AREQ10); agent-harbor/homebrew-tap must delete Formula/agent-harbor.rb"
  elif [ "$reason" != "HTTP 404" ]; then
    pc_result homebrew-formula - "$formula_url" UNREADABLE "$reason"
  fi

  file="$(mktemp "${scratch}/cask.XXXXXX")"
  if ! reason="$(channel_get "$cask_url" "$file")"; then
    pc_result homebrew-cask - "$cask_url" UNREADABLE "$reason"
  else
    ver="$(pc_parse_cask_version "$file")"
    if [ -z "$ver" ]; then
      pc_result homebrew-cask - "$cask_url" UNREADABLE "no version in the cask"
    else
      mac_status=OK mac_detail=""
      if grep -qiE 'x86_64|intel' "$file"; then
        mac_status=MACOS
        mac_detail="PKG-AREQ4: the cask names an Intel macOS build"
      fi
      pc_single homebrew-cask "$ver" "$cask_url" "$expected" "$mac_status" "$mac_detail"
    fi
  fi
}

# Channel 9: the install script. It embeds no version: the macOS path requests
# macos/latest/AgentHarbor-latest-<arch>.dmg, so the alias must equal the
# expected version's DMG (the Linux path installs from channels 4 to 7, and on
# NixOS it installs nothing). It bakes in no Nix store paths since IS-M2, and a
# store path an older script still carries is not read. A mapping of the Intel
# Mac architecture to a build violates PKG-AREQ4.
probe_install_script() {
  local scratch="$1" expected="$2" script reason base dmg_latest verdict ver status detail
  local mac_detail="" found
  script="$(mktemp "${scratch}/install.XXXXXX")"
  if ! reason="$(channel_get "$PC_INSTALL_URL" "$script")"; then
    pc_result install-script - "$PC_INSTALL_URL" UNREADABLE "$reason"
    return 0
  fi
  # shellcheck disable=SC2016 # the patterns match literal ${...} text of the script
  base="$(sed -n 's/^MACOS_DMG_BASE_URL="\${MACOS_DMG_BASE_URL:-\([^}]*\)}"/\1/p' "$script" | head -n 1)"
  # shellcheck disable=SC2016 # literal ${arch} in the script text
  if [ -z "$base" ] || ! grep -q 'latest/AgentHarbor-latest-\${arch}.dmg' "$script"; then
    pc_result install-script - "$PC_INSTALL_URL" UNREADABLE "cannot find the macOS DMG URL the script builds"
    return 0
  fi
  dmg_latest="${base%/}/latest/AgentHarbor-latest-arm64.dmg"
  verdict="$(pc_download_pair "$expected" "${base%/}/v${expected}/AgentHarbor-${expected}-arm64.dmg" "$dmg_latest")"
  IFS=$'\t' read -r ver status detail <<<"$verdict"
  detail="${detail#-}"
  if grep -q 'x86_64-darwin' "$script"; then
    status="$(pc_worst "$status" MACOS)"
    mac_detail="PKG-AREQ4: maps an Intel Mac to x86_64-darwin and an x86_64 DMG that is not published"
    detail="$(pc_join "$detail" "$mac_detail")"
  fi
  found="${ver:--}"
  pc_result install-script "$found" "$dmg_latest" "$status" "$detail"
}

# Channel 10: the nixpkgs fork's package, `version` in package.nix. Platforms
# are the keys of its `sources` set; x86_64-darwin would violate PKG-AREQ4.
probe_nixpkgs() {
  local scratch="$1" expected="$2" file reason ver extra_status=OK extra=""
  file="$(mktemp "${scratch}/package-nix.XXXXXX")"
  if ! reason="$(channel_get "$PC_NIXPKGS_PACKAGE_URL" "$file")"; then
    pc_result nixpkgs-fork - "$PC_NIXPKGS_PACKAGE_URL" UNREADABLE "$reason"
    return 0
  fi
  ver="$(pc_parse_nix_version "$file")"
  if [ -z "$ver" ]; then
    pc_result nixpkgs-fork - "$PC_NIXPKGS_PACKAGE_URL" UNREADABLE "no version attribute in package.nix"
    return 0
  fi
  if grep -qE '^[[:space:]]*x86_64-darwin[[:space:]]*=' "$file"; then
    extra_status=MACOS
    extra="PKG-AREQ4: the package builds for x86_64-darwin"
  fi
  pc_single nixpkgs-fork "$ver" "$PC_NIXPKGS_PACKAGE_URL" "$expected" "$extra_status" "$extra"
}

# All probes in the order of the channel table.
# probe_downloads_windows is not in the list yet: no Windows release is on
# channel 3 until one is signed (specs/Packaging.md, "Code Signing"), so the
# row would report LAGS on every release. It joins the list, after
# probe_downloads, with the first signed release (BPP-M2u row (i), IS-M11's
# probe deliverable). Until then a release dry run runs it against its staging
# upload (check-public-channels.sh --prefix).
PC_PROBES="probe_website probe_release_repo probe_downloads probe_apt probe_yum probe_arch probe_apk probe_homebrew probe_install_script probe_nixpkgs"

# run_all_probes SCRATCH EXPECTED: run every probe, print every record.
run_all_probes() {
  local p
  for p in $PC_PROBES; do
    "$p" "$1" "$2"
  done
}

# latest_release_tag [REPO_URL]: print the highest plain release tag (vX.Y.Z,
# no prerelease) of the repository, without the "v". Uses `git ls-remote`, so
# it needs whatever read access git has to that repository (the repository is
# internal: its GitHub releases are 404 to anonymous requests, the tag list is
# not public either). Returns 1 with a reason on stdout when no tag is found.
latest_release_tag() {
  local repo="${1:-https://github.com/agent-harbor/agent-harbor.git}" tags tag
  # GIT_TERMINAL_PROMPT=0: without credentials, fail at once instead of
  # blocking on a username prompt (a CI job or a script has no terminal).
  if ! tags="$(GIT_TERMINAL_PROMPT=0 git ls-remote --tags --refs "$repo" 2>&1)"; then
    printf 'git ls-remote %s failed: %s' "$repo" "$(printf '%s' "$tags" | tail -n 1)"
    return 1
  fi
  tag="$(printf '%s\n' "$tags" | sed -n 's|.*refs/tags/v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)$|\1|p' | sort -V | tail -n 1)"
  if [ -z "$tag" ]; then
    printf '%s has no vX.Y.Z tag' "$repo"
    return 1
  fi
  printf '%s' "$tag"
}
