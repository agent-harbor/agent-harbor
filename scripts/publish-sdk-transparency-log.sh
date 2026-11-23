#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Carry the SDK release transparency log between runs of the release job and
# the public origin that serves it (TPWI M13 residual 1, blocker 2).
#
# `log.agent-harbor.com` is provisioned and serving: the R2 bucket is
# `agent-harbor-transparency-log` (infra PR #545, declared in
# `infra/terraform/cloudflare/agent-harbor-prod/default.nix`), the host is
# declared as `TRANSPARENCY_LOG_HOST` in
# `platform/crates/ah-platform-api/src/third_party/origins.rs`, and a `curl`
# against it returns 404 rather than 000 — the custom domain answers, the keys
# are not there yet. This script is what puts them there.
#
# Two modes, because persistence needs both directions:
#
#   fetch    Download the log's accumulated entries BEFORE the job runs, so
#            `ah-sdk-release --log <file>` has the previous entries to append
#            to and the previous head to prove consistency against.
#
#   publish  Upload the new tree head and the new log state AFTER the job runs,
#            and ONLY if the head is signed.
#
# Usage:
#   ./scripts/publish-sdk-transparency-log.sh fetch --log target/sdk-release/sdk-log.txt
#   ./scripts/publish-sdk-transparency-log.sh publish \
#       --out target/sdk-release \
#       --log target/sdk-release/sdk-log.txt \
#       --channel production
#
# ---------------------------------------------------------------------------
# AN EMPTY LOG AND A FAILED FETCH ARE NOT THE SAME THING
# ---------------------------------------------------------------------------
#
# This is the one correctness property the script exists for. If a network
# error could read as "the log is empty", the next run would start a fresh
# `MerkleTree`, publish a head no earlier head is consistent with, and DESTROY
# the append-only property — the very property the log is there to provide.
#
# So emptiness is never inferred from a failure. It is read out of a SUCCESS:
#
#   1. `rclone lsf` lists the bucket. A non-zero exit from the listing is a
#      FETCH FAILURE and aborts, full stop — the script never continues past
#      it, so a failure has no path to the "empty" verdict at all. The listing
#      is taken from STDOUT ALONE; rclone's stderr is captured separately and
#      only ever printed, because a diagnostic line parsed as a key name is a
#      listing the bucket did not produce.
#   2. Only a listing that exited 0 is consulted. Reaching the bucket is thereby
#      already proven, and the question left is purely about its contents: the
#      log key is in the listing, or it is not. "Not in a listing we obtained"
#      is a fact about the bucket; "we could not obtain a listing" is a fact
#      about the network, and they are produced by two different observations
#      rather than by two readings of one exit code.
#   3. If the key IS listed, it is downloaded, and a failed download also
#      aborts: the key existed a moment ago, so a failure to read it is real.
#   4. The empty verdict additionally requires that the bucket hold NEITHER
#      key. A listing with `sdk-tree-head.json` but no `sdk-log.txt` is not an
#      empty log: a head is served that commits to entries, and this run cannot
#      reconstruct them. Starting a fresh tree there would orphan the served
#      head, so that asymmetry aborts rather than counting as "first release".
#      The two keys are read out of the ONE listing already obtained, so this
#      costs no extra observation and cannot fail independently.
#
# RESIDUAL, stated rather than implied: step 1 rests on rclone's exit-code
# contract — that a transport, auth or permission failure exits non-zero. That
# is rclone's documented behaviour and the reason `lsf` is used here rather
# than a `copyto` whose absence-vs-failure is genuinely ambiguous, but it is an
# assumption about a third-party tool and not a property this script enforces.
# Step 4 is what narrows it: a swallowed failure would have to coincide with a
# bucket holding neither key to reach the empty verdict.
#
# The verdict is also recorded, in `<log file>.origin`, as the single word
# `fetched`, `empty` or `dry-run`. The reviewer and the job log can then see
# which branch ran, and `publish` refuses unless that marker holds EXACTLY
# `fetched` or `empty`:
#
#   * absent      a skipped or crashed `fetch`
#   * `dry-run`   a `fetch --dry-run`, which contacted nothing and therefore
#                 established nothing. It writes an EMPTY log file, so a real
#                 publish on top of it would upload an empty log over the
#                 served one — the exact log-destroying outcome this script
#                 exists to prevent, reachable with no network failure at all.
#   * anything    a truncated or garbage marker. Checking only that the file
#     else        EXISTS would admit a half-written one, and a marker that is
#                 not read is not a check.
#
# ---------------------------------------------------------------------------
# HOW THIS FILE IS TESTED
# ---------------------------------------------------------------------------
#
# Both properties above are statements about what must NEVER happen, so no
# successful release run demonstrates either. `tests/publish-sdk-transparency-log-test`
# (`just test-publish-sdk-transparency-log`, run by `ci.yml`) is what does: it
# drives both modes against a FAKE `rclone` and a FAKE gate, injected through
# the `RCLONE` and `AH_SDK_RELEASE_BIN` hooks below, so it needs no credentials,
# touches no network and never writes to the live bucket. It covers the failed
# listing in two of rclone's exit shapes, the listed-but-undownloadable key,
# the orphan head, a refused head uploading NOTHING, a gate binary too old to
# know the flag, `preview` uploading nothing, and each marker state.
#
# `platform/crates/ah-platform-api/tests/tpwi_m28_sdk_release_pipeline.rs` pins
# the NAMES in this file against the crate's own constants, and pins that the
# test above exists and is run. It cannot see behaviour: a `contains`
# assertion passes against a script that calls the gate and discards its exit
# status. Four defects of exactly that shape were in the first version of this
# file. CHANGE THIS SCRIPT THROUGH THAT TEST, not past it.

set -euo pipefail

# The parent repository root, resolved from this script's own location rather
# than from the caller's working directory: the `cargo run` fallback in
# `check_publishable` names `platform/Cargo.toml` relative to it.
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

LOG_BUCKET="${LOG_BUCKET:-agent-harbor-transparency-log}"
LOG_DOMAIN="${LOG_DOMAIN:-log.agent-harbor.com}"
# The log's accumulated entries, as the bucket keys them.
LOG_STATE_KEY="${LOG_STATE_KEY:-sdk-log.txt}"
# The head an auditor fetches. Must match `SDK_TREE_HEAD_FILE`.
TREE_HEAD_KEY="${TREE_HEAD_KEY:-sdk-tree-head.json}"

# Injected so the preflight can exercise both modes with no credentials and no
# network. `publish` consults the REAL gate through this binary unless it is
# overridden.
RCLONE="${RCLONE:-rclone}"
AH_SDK_RELEASE_BIN="${AH_SDK_RELEASE_BIN:-}"
# Injected so the behavioural test can drive the FALLBACK branch of
# `check_publishable` -- the one that builds the gate -- without a toolchain.
CARGO="${CARGO:-cargo}"

RED=''
GREEN=''
YELLOW=''
BLUE=''
NC=''

if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
fi

log_info() {
  printf '%b[INFO]%b %s\n' "${BLUE}" "${NC}" "$*"
}

log_error() {
  printf '%b[ERROR]%b %s\n' "${RED}" "${NC}" "$*" >&2
}

log_ok() {
  printf '%b[OK]%b %s\n' "${GREEN}" "${NC}" "$*"
}

usage() {
  cat <<EOF
Carry the SDK release transparency log between the release job and the public
origin that serves it.

Usage:
  $0 fetch --log FILE
  $0 publish --out DIR --log FILE [--channel production|preview]

Modes:
  fetch     Download the accumulated log entries before the job runs. Writes
            FILE (empty on a first run against an empty bucket) and the marker
            FILE.origin, which is "fetched", "empty", or "dry-run" under
            --dry-run.
  publish   Upload the tree head and the log state after the job runs. Refuses
            unless FILE.origin says exactly "fetched" or "empty" AND the head
            is signed; publishes nothing on --channel preview.

Options:
  --log FILE          The log-state file ah-sdk-release reads and appends to
  --out DIR           The job's output directory (holds ${TREE_HEAD_KEY})
  --channel CHANNEL   production publishes; preview publishes nothing
  --dry-run           Show the intended transfers without credentials
  -h, --help          Show this help message

Environment Variables:
  CLOUDFLARE_ACCOUNT_ID   Required for actual transfers
  R2_ACCESS_KEY_ID        Required for actual transfers
  R2_SECRET_ACCESS_KEY    Required for actual transfers
  LOG_BUCKET              Optional R2 bucket name (default: agent-harbor-transparency-log)
  LOG_DOMAIN              Optional public domain (default: log.agent-harbor.com)
  AH_SDK_RELEASE_BIN      Optional path to the ah-sdk-release binary that hosts
                          the unsigned-publish gate (default: cargo run)
  RCLONE                  Optional rclone command (default: rclone)
  CARGO                   Optional cargo command used only by the gate's fallback
                          build (default: cargo)
EOF
}

MODE=""
LOG_FILE=""
OUT_DIR=""
CHANNEL="production"
DRY_RUN=false
RCLONE_CONFIG=""
RCLONE_STDERR=""

cleanup() {
  if [[ -n "${RCLONE_CONFIG}" ]] && [[ -f "${RCLONE_CONFIG}" ]]; then
    rm -f "${RCLONE_CONFIG}"
  fi
  # The listing's stderr sidecar. Removed on both of `do_fetch`'s own paths
  # too; this is the one that covers an abort between creating and reading it,
  # so a later run cannot find a stale file beside the log state.
  if [[ -n "${RCLONE_STDERR}" ]] && [[ -f "${RCLONE_STDERR}" ]]; then
    rm -f "${RCLONE_STDERR}"
  fi
}
trap cleanup EXIT

require_env() {
  local name="$1"
  if [[ -z "${!name:-}" ]]; then
    log_error "Required environment variable not set: ${name}"
    exit 1
  fi
}

# The same `r2:` remote shape `upload-linux-portable-cloudflare.sh` writes:
# written at run time into a temp file the trap removes, so the credentials
# never reach a committed config or a command line.
create_rclone_config() {
  RCLONE_CONFIG="$(mktemp)"
  cat >"${RCLONE_CONFIG}" <<EOF
[r2]
type = s3
provider = Cloudflare
access_key_id = ${R2_ACCESS_KEY_ID}
secret_access_key = ${R2_SECRET_ACCESS_KEY}
endpoint = https://${CLOUDFLARE_ACCOUNT_ID}.r2.cloudflarestorage.com
acl = private
no_check_bucket = true
EOF
}

require_credentials() {
  require_env CLOUDFLARE_ACCOUNT_ID
  require_env R2_ACCESS_KEY_ID
  require_env R2_SECRET_ACCESS_KEY

  if ! command -v "${RCLONE}" >/dev/null 2>&1 && [[ ! -x "${RCLONE}" ]]; then
    log_error "rclone is required (RCLONE=${RCLONE})"
    exit 1
  fi

  create_rclone_config
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

# ---------------------------------------------------------------------------
# fetch
# ---------------------------------------------------------------------------

do_fetch() {
  if [[ -z "${LOG_FILE}" ]]; then
    log_error "fetch requires --log FILE"
    exit 1
  fi

  local marker="${LOG_FILE}.origin"
  mkdir -p "$(dirname "${LOG_FILE}")"
  rm -f "${LOG_FILE}" "${marker}"

  if [[ "${DRY_RUN}" == "true" ]]; then
    log_info "dry run: would list r2:${LOG_BUCKET}/ and fetch ${LOG_STATE_KEY}"
    : >"${LOG_FILE}"
    # `dry-run`, NOT `empty`. A dry run contacted nothing, so it established
    # nothing -- and it leaves an EMPTY log file behind. Recording `empty` here
    # would make it indistinguishable from a real first-release fetch, and a
    # real `publish` on top of it would upload that empty log over the served
    # one. `publish` refuses this value by name.
    printf 'dry-run\n' >"${marker}"
    return 0
  fi

  require_credentials

  log_info "listing r2:${LOG_BUCKET}/ to establish reachability"

  # STEP 1. Reachability. `lsf` is used rather than `copyto` because its
  # SUCCESS is the proof we need and its failure is the one rclone reports
  # unambiguously: `copyto`'s absence-vs-failure genuinely is ambiguous, while a
  # listing that could not be obtained exits non-zero. See the RESIDUAL
  # paragraph in this file's header for what that rests on and what narrows it.
  #
  # `|| rc=$?` rather than letting `set -e` fire, so the abort below is this
  # script's own diagnostic rather than an unexplained non-zero exit.
  #
  # STDERR GOES TO ITS OWN FILE, not into `listing`. Merging them lets a
  # diagnostic line be matched as a key name, which is a listing the bucket did
  # not produce: an rclone that exits 0 while printing `sdk-log.txt` in a
  # retry notice would otherwise be read as "the key is present".
  local listing rc=0
  RCLONE_STDERR="${LOG_FILE}.rclone-stderr"
  local errors="${RCLONE_STDERR}"
  listing="$("${RCLONE}" lsf --config="${RCLONE_CONFIG}" "r2:${LOG_BUCKET}/" 2>"${errors}")" || rc=$?

  if [[ "${rc}" -ne 0 ]]; then
    log_error "could not list r2:${LOG_BUCKET}/ (rclone exit ${rc})"
    log_error "$(cat "${errors}" 2>/dev/null)"
    rm -f "${errors}"
    RCLONE_STDERR=""
    log_error "ABORTING. This is a FETCH FAILURE, not an empty log. Treating it as an"
    log_error "empty log would start a fresh Merkle tree and publish a head no earlier"
    log_error "head is consistent with, which would destroy the append-only property."
    exit 1
  fi
  if [[ -s "${errors}" ]]; then
    log_info "rclone reported this while succeeding (NOT read as listing content):"
    log_info "$(cat "${errors}")"
  fi
  rm -f "${errors}"
  RCLONE_STDERR=""

  # STEP 2. Emptiness, read out of a listing we are now certain we obtained.
  if printf '%s\n' "${listing}" | grep -qxF "${LOG_STATE_KEY}"; then
    log_info "${LOG_STATE_KEY} is present in the bucket; downloading it"

    # STEP 3. The key was listed, so a failed download is a real failure.
    if ! "${RCLONE}" copyto \
      --config="${RCLONE_CONFIG}" \
      "r2:${LOG_BUCKET}/${LOG_STATE_KEY}" \
      "${LOG_FILE}"; then
      log_error "ABORTING. ${LOG_STATE_KEY} is listed in the bucket but could not be"
      log_error "downloaded. This is a FETCH FAILURE, not an empty log."
      exit 1
    fi

    if [[ ! -f "${LOG_FILE}" ]]; then
      log_error "ABORTING. rclone reported success but wrote no ${LOG_FILE}."
      exit 1
    fi

    printf 'fetched\n' >"${marker}"
    log_ok "fetched $(wc -l <"${LOG_FILE}" | tr -d ' ') log entries"
    printf '  sha256: %s\n' "$(sha256_of "${LOG_FILE}")"
    return 0
  fi

  # STEP 4. The log key is not in the listing. Before that is called the FIRST
  # RELEASE, the other key has to be absent too. A bucket holding
  # `sdk-tree-head.json` but no `sdk-log.txt` is NOT an empty log: a head is
  # served that commits to entries this run cannot reconstruct, and a fresh
  # tree started here would publish a head inconsistent with the one an auditor
  # already holds. Read out of the SAME listing, so it is not a second
  # observation that could fail on its own.
  if printf '%s\n' "${listing}" | grep -qxF "${TREE_HEAD_KEY}"; then
    log_error "ABORTING. r2:${LOG_BUCKET}/ holds ${TREE_HEAD_KEY} but NOT ${LOG_STATE_KEY}."
    log_error "That is not an empty log: a tree head is served that commits to entries this"
    log_error "run cannot reconstruct. Starting a fresh Merkle tree here would publish a head"
    log_error "no auditor's copy is consistent with. Restore ${LOG_STATE_KEY} or retire the"
    log_error "served head deliberately before the next release."
    exit 1
  fi

  # The log is genuinely empty: we hold a listing the bucket produced, and
  # neither key is in it. This is the first release.
  : >"${LOG_FILE}"
  printf 'empty\n' >"${marker}"
  log_ok "the bucket answered and holds neither ${LOG_STATE_KEY} nor ${TREE_HEAD_KEY}:"
  log_ok "this is the FIRST release"
  log_info "starting from an empty log, with no previous head to be consistent with"
}

# ---------------------------------------------------------------------------
# publish
# ---------------------------------------------------------------------------

# Consult the unsigned-publish gate. The decision lives in
# `ah_platform_api::sdk_release_job::admit_tree_head_for_publication`, not here:
# whether a head is signed is a fact about the record schema, and the schema is
# Rust's. See that function's doc comment.
# Set by `check_publishable` to say WHICH question its non-zero answer answers:
#   verdict  a gate RAN and refused the head
#   build    no gate ran, because it could not be built
# Both are refusals -- an unbuildable gate is no permission to publish -- but
# the operator's next action is completely different, so the caller must be
# able to tell them apart.
GATE_FAILURE_CAUSE=""

check_publishable() {
  local head="$1"
  GATE_FAILURE_CAUSE="verdict"

  if [[ -n "${AH_SDK_RELEASE_BIN}" ]]; then
    "${AH_SDK_RELEASE_BIN}" --check-publishable "${head}"
    return $?
  fi

  # The gate is BUILT as its own step, and this is the point of the split. A
  # bare `cargo run` collapses two unrelated failures into one exit status: a
  # compile error and a signed-ness refusal both arrive as non-zero, and the
  # caller then reports whichever it assumed. It reported the refusal, so a
  # broken build was announced as "the tree head is NOT publishable" -- a
  # statement about the head that nothing had examined.
  if ! "${CARGO}" build --locked --manifest-path "${REPO_ROOT}/platform/Cargo.toml" \
    -p ah-platform-api --bin ah-sdk-release; then
    GATE_FAILURE_CAUSE="build"
    return 1
  fi

  # Only now is a non-zero status the binary's own verdict, because the build
  # it would otherwise have included has already succeeded.
  "${CARGO}" run --locked --manifest-path "${REPO_ROOT}/platform/Cargo.toml" \
    -p ah-platform-api --bin ah-sdk-release -- --check-publishable "${head}"
}

do_publish() {
  if [[ -z "${OUT_DIR}" ]] || [[ -z "${LOG_FILE}" ]]; then
    log_error "publish requires --out DIR and --log FILE"
    exit 1
  fi

  local head="${OUT_DIR}/${TREE_HEAD_KEY}"
  local marker="${LOG_FILE}.origin"

  if [[ ! -f "${head}" ]]; then
    log_error "no tree head at ${head}; the release job did not run"
    exit 1
  fi

  # A missing marker is a skipped or crashed `fetch`. Publishing then would
  # upload a log state whose provenance nobody established, so refuse.
  if [[ ! -f "${marker}" ]]; then
    log_error "no fetch marker at ${marker}: the fetch step did not complete."
    log_error "Publishing now could overwrite the served log with a state that was not"
    log_error "built on top of it. Run the fetch mode first."
    exit 1
  fi

  # And the marker's VALUE is read, not merely its existence. A marker that is
  # not read is not a check: `fetch --dry-run` contacted nothing and left an
  # EMPTY log file behind, so admitting its marker would upload an empty log
  # over the served one -- the log-destroying outcome this script exists to
  # prevent, reachable with no network failure at all. A truncated or
  # half-written marker is refused by the same test, because only the two exact
  # verdicts a completed real fetch writes are admitted.
  local provenance
  provenance="$(cat "${marker}")"
  case "${provenance}" in
  fetched | empty) ;;
  dry-run)
    log_error "the fetch marker at ${marker} says \`dry-run\`."
    log_error "A dry-run fetch contacted nothing and left an EMPTY log file, so this publish"
    log_error "would overwrite the served log with nothing. Run \`fetch\` for real first."
    exit 1
    ;;
  *)
    log_error "the fetch marker at ${marker} is \`${provenance}\`, which is not a verdict"
    log_error "this script writes (\`fetched\` or \`empty\`). A truncated or hand-edited marker"
    log_error "establishes no provenance for the log state, so uploading NOTHING."
    exit 1
    ;;
  esac
  log_info "log state provenance: ${provenance}"

  # `preview` is a measurement, not a release. Nothing it produces is served to
  # the public, so nothing it produces is uploaded — and this is a clean exit
  # rather than a refusal, because a preview run that published nothing did
  # exactly what it was asked to.
  #
  # THIS CHECK COMES FIRST, before the gate, and the order is load-bearing in the
  # direction opposite to the obvious one. A preview record is unsigned by design
  # (no key is passed), so a gate consulted first would REFUSE it and turn a
  # CORRECT preview run red. Skipping the gate here is safe precisely because
  # this branch uploads nothing at all: the gate guards the upload, and there is
  # no upload on this path to guard.
  if [[ "${CHANNEL}" != "production" ]]; then
    log_info "--channel ${CHANNEL} is not production: publishing NOTHING, by design"
    log_info "the publish gate is not consulted, because nothing on this path is uploaded"
    return 0
  fi

  # THE GUARD. An unsigned head must never reach the public origin: a document
  # served at a transparency-log URL with no signature claims an assurance that
  # does not exist, which is the same defect family as a host declared with no
  # infra behind it. Checked BEFORE the credentials are even assembled, so a
  # refusal cannot be a partial upload.
  if ! check_publishable "${head}"; then
    if [[ "${GATE_FAILURE_CAUSE}" == "build" ]]; then
      log_error "the publish gate could not be BUILT (compiler output above)."
      log_error "This is NOT a verdict about the tree head: no gate ran, so nothing here"
      log_error "established whether the head is signed. Uploading NOTHING, because an"
      log_error "unbuildable gate is no permission to publish."
      log_error "Fix the build, or point AH_SDK_RELEASE_BIN at an ah-sdk-release binary."
      exit 1
    fi
    log_error "the tree head is NOT publishable (see the refusals above); uploading NOTHING"
    exit 1
  fi
  log_ok "the tree head is signed and publishable"

  log_info "publishing to r2:${LOG_BUCKET} (served at https://${LOG_DOMAIN}/)"
  printf '  %s\n' "${TREE_HEAD_KEY}  sha256: $(sha256_of "${head}")"
  printf '  %s\n' "${LOG_STATE_KEY}  sha256: $(sha256_of "${LOG_FILE}")"
  printf '  head url: https://%s/%s\n' "${LOG_DOMAIN}" "${TREE_HEAD_KEY}"
  printf '  log url:  https://%s/%s\n' "${LOG_DOMAIN}" "${LOG_STATE_KEY}"

  if [[ "${DRY_RUN}" == "true" ]]; then
    log_info "dry run complete; nothing uploaded"
    return 0
  fi

  require_credentials

  # The log state FIRST, then the head. If the second upload fails, the served
  # head is still the OLD one and still consistent with the entries now served
  # — a head committing to entries the bucket does not hold would be the worse
  # of the two intermediate states.
  "${RCLONE}" copyto \
    --config="${RCLONE_CONFIG}" \
    --header-upload="Cache-Control: no-cache, max-age=0, must-revalidate" \
    --header-upload="Content-Type: text/plain; charset=utf-8" \
    "${LOG_FILE}" \
    "r2:${LOG_BUCKET}/${LOG_STATE_KEY}"

  "${RCLONE}" copyto \
    --config="${RCLONE_CONFIG}" \
    --header-upload="Cache-Control: no-cache, max-age=0, must-revalidate" \
    --header-upload="Content-Type: application/json" \
    "${head}" \
    "r2:${LOG_BUCKET}/${TREE_HEAD_KEY}"

  log_ok "the signed tree head and the log state are served at https://${LOG_DOMAIN}/"
}

# ---------------------------------------------------------------------------
# Arguments
# ---------------------------------------------------------------------------

if [[ $# -eq 0 ]]; then
  usage >&2
  exit 1
fi

case "$1" in
fetch | publish)
  MODE="$1"
  shift
  ;;
-h | --help)
  usage
  exit 0
  ;;
*)
  log_error "Unknown mode: $1 (expected fetch or publish)"
  usage >&2
  exit 1
  ;;
esac

while [[ $# -gt 0 ]]; do
  case "$1" in
  --log)
    LOG_FILE="${2:-}"
    shift 2
    ;;
  --out)
    OUT_DIR="${2:-}"
    shift 2
    ;;
  --channel)
    CHANNEL="${2:-}"
    shift 2
    ;;
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    log_error "Unknown option: $1"
    usage >&2
    exit 1
    ;;
  esac
done

case "${MODE}" in
fetch) do_fetch ;;
publish) do_publish ;;
esac
