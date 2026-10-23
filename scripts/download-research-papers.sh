#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Download the papers a research note cites, for offline reading.
#
# Usage: scripts/download-research-papers.sh [MANIFEST]
#
# MANIFEST is a JSON file next to a research note (default:
# docs/research/Evals/LLM-As-A-Judge.papers.json). Each entry of its `papers`
# array names a `key`, a version-pinned `pdf_url` and the `sha256` of that PDF.
# Each PDF is saved as resources/papers/<manifest-stem>/<key>.pdf, where
# <manifest-stem> is the manifest's file name without `.papers.json`.
#
# `resources/` is gitignored: the PDFs are never committed. Most arXiv papers
# are under the arXiv non-exclusive distribution license, which does not permit
# redistribution, and binary bulk does not belong in git history.
#
# The script is idempotent. A file that is already present with the pinned
# hash is skipped. A downloaded file whose hash differs from the manifest is
# deleted and the script fails, naming the paper: either the download was
# corrupted, or arXiv regenerated the PDF and the manifest needs a new hash.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
MANIFEST="${1:-docs/research/Evals/LLM-As-A-Judge.papers.json}"

cd "$REPO_ROOT"

if [[ ! -f "$MANIFEST" ]]; then
  echo "error: manifest not found: $MANIFEST" >&2
  exit 1
fi

for tool in curl python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: '$tool' is required but was not found on PATH" >&2
    exit 1
  fi
done

# sha256 of a file, with whichever tool the host has (GNU coreutils on Linux,
# shasum on macOS).
sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

stem="$(basename "$MANIFEST")"
stem="${stem%.papers.json}"
stem="${stem%.json}"
dest="resources/papers/${stem}"
mkdir -p "$dest"

# Read the manifest with python3 (always present in the dev shell; jq is not
# guaranteed). Emits one tab-separated line per paper: key, URL, sha256.
# Keys are validated so that a manifest cannot write outside $dest.
entries="$(
  python3 -I - "$MANIFEST" <<'PY'
import json, re, sys
with open(sys.argv[1], encoding="utf-8") as fh:
    doc = json.load(fh)
for paper in doc["papers"]:
    key, url, digest = paper["key"], paper["pdf_url"], paper["sha256"]
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", key):
        sys.exit(f"invalid key in manifest: {key!r}")
    if not url.startswith("https://"):
        sys.exit(f"{key}: pdf_url must be https: {url!r}")
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        sys.exit(f"{key}: sha256 must be 64 lowercase hex digits")
    print(f"{key}\t{url}\t{digest}")
PY
)"

downloaded=0
skipped=0
while IFS=$'\t' read -r key url expected; do
  [[ -n "$key" ]] || continue
  file="${dest}/${key}.pdf"
  if [[ -f "$file" ]] && [[ "$(sha256_of "$file")" == "$expected" ]]; then
    skipped=$((skipped + 1))
    continue
  fi
  echo "downloading ${key} from ${url}"
  tmp="${file}.part"
  if ! curl --fail --silent --show-error --location --max-time 300 \
    --retry 2 --output "$tmp" "$url"; then
    rm -f "$tmp"
    echo "error: download failed for ${key} (${url})" >&2
    exit 1
  fi
  actual="$(sha256_of "$tmp")"
  if [[ "$actual" != "$expected" ]]; then
    rm -f "$tmp"
    echo "error: sha256 mismatch for ${key} (${url})" >&2
    echo "  expected ${expected}" >&2
    echo "  actual   ${actual}" >&2
    exit 1
  fi
  mv "$tmp" "$file"
  downloaded=$((downloaded + 1))
  # Be polite to arXiv between requests.
  sleep 1
done <<<"$entries"

echo "papers in ${REPO_ROOT}/${dest}: ${downloaded} downloaded, ${skipped} already present and verified"
