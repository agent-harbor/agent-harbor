#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Runs `just lint-specs`' checks on the given spec paths only, so that a plan
# can verify its own specs without failing on other lanes' files: markdownlint
# (the lint-specs pre-commit hook), cspell (`just md-spell`) and lychee
# (`just md-links`), with the same configuration as the whole-repo recipes.
# Markdown files get all three; other files (a JSON schema) get cspell.
#
# Unlike `just lint-specs`, a link error here is fatal: the paths are few and
# the author owns them. Every check runs even when an earlier one fails, and
# the script exits non-zero if any failed.
#
# Usage: scripts/lint-spec-paths.sh <file-or-directory>...
# A directory is expanded to its *.md files, recursively, in sorted order.

set -uo pipefail

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <file-or-directory>..." >&2
  exit 2
fi

md_files=()
all_files=()
for path in "$@"; do
  if [ -d "$path" ]; then
    while IFS= read -r f; do
      md_files+=("$f")
      all_files+=("$f")
    done < <(find "$path" -name '*.md' -type f | LC_ALL=C sort)
  elif [ -f "$path" ]; then
    all_files+=("$path")
    case "$path" in *.md) md_files+=("$path") ;; esac
  else
    echo "lint-spec-paths: no such file or directory: $path" >&2
    exit 2
  fi
done

if [ "${#all_files[@]}" -eq 0 ]; then
  # Nothing to check would pass vacuously; refuse instead.
  echo "lint-spec-paths: the given paths contain no files to check" >&2
  exit 2
fi

failed=0

if [ "${#md_files[@]}" -gt 0 ]; then
  # --no-globs: lint only these files, not the config's "specs/**/*.md" glob
  # (as the lint-specs pre-commit hook does).
  echo "== markdownlint (${#md_files[@]} files)"
  python3 scripts/hooks/run-node-tool.py markdownlint-cli2 --no-globs -- "${md_files[@]}" || failed=1
fi

echo "== cspell (${#all_files[@]} files)"
# --no-must-find-files would hide a path cspell ignores; keep the default, so
# an ignored path fails loudly rather than passing unchecked.
cspell --no-progress "${all_files[@]}" || failed=1

# Links are checked in Markdown only, as `just md-links` does. A JSON schema's
# `$id` is an identifier, not a link that must resolve
# (https://json-schema.org/draft/2020-12/json-schema-core#section-8.2.1).
if [ "${#md_files[@]}" -gt 0 ]; then
  echo "== lychee (${#md_files[@]} files)"
  lychee --config .lychee.toml --accept "200..=299,403" --no-progress --require-https \
    --max-concurrency 8 "${md_files[@]}" || failed=1
fi

if [ "$failed" -ne 0 ]; then
  echo "lint-spec-paths: FAILED" >&2
  exit 1
fi
echo "lint-spec-paths: OK"
