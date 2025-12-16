#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Migrate a .status.md file to .status.org format using Claude Code.
#
# Usage: scripts/migrate-status-file.sh <path/to/file.status.md>
#
# The script uses Claude Code in --print mode to perform the conversion,
# reading the Status-Files.md specification to ensure correct formatting.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Path to the status file specification
STATUS_SPEC="$REPO_ROOT/specs/Public/Status-Files.md"

usage() {
  echo "Usage: $0 <path/to/file.status.md>"
  echo ""
  echo "Migrate a .status.md file to .status.org format using Claude Code."
  echo ""
  echo "Arguments:"
  echo "  <path/to/file.status.md>  Path to the markdown status file to migrate"
  echo ""
  echo "Options:"
  echo "  -h, --help                Show this help message"
  echo "  --delete-original         Delete the original .status.md file after successful migration"
  echo ""
  echo "Example:"
  echo "  $0 specs/Public/MVP.status.md"
  exit 1
}

# Parse arguments
DELETE_ORIGINAL=false
INPUT_FILE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  -h | --help)
    usage
    ;;
  --delete-original)
    DELETE_ORIGINAL=true
    shift
    ;;
  -*)
    echo "Error: Unknown option: $1" >&2
    usage
    ;;
  *)
    if [[ -z "$INPUT_FILE" ]]; then
      INPUT_FILE="$1"
    else
      echo "Error: Multiple input files not supported" >&2
      usage
    fi
    shift
    ;;
  esac
done

# Validate input
if [[ -z "$INPUT_FILE" ]]; then
  echo "Error: No input file specified" >&2
  usage
fi

# Convert to absolute path if relative
if [[ ! "$INPUT_FILE" = /* ]]; then
  INPUT_FILE="$PWD/$INPUT_FILE"
fi

if [[ ! -f "$INPUT_FILE" ]]; then
  echo "Error: File not found: $INPUT_FILE" >&2
  exit 1
fi

if [[ ! "$INPUT_FILE" == *.status.md ]]; then
  echo "Error: Input file must have .status.md extension: $INPUT_FILE" >&2
  exit 1
fi

if [[ ! -f "$STATUS_SPEC" ]]; then
  echo "Error: Status file specification not found: $STATUS_SPEC" >&2
  exit 1
fi

# Determine output file path
OUTPUT_FILE="${INPUT_FILE%.status.md}.status.org"

if [[ -f "$OUTPUT_FILE" ]]; then
  echo "Warning: Output file already exists: $OUTPUT_FILE" >&2
  read -p "Overwrite? [y/N] " -n 1 -r
  echo
  if [[ ! $REPLY =~ ^[Yy]$ ]]; then
    echo "Aborted." >&2
    exit 1
  fi
fi

echo "Migrating: $INPUT_FILE"
echo "       to: $OUTPUT_FILE"
echo ""

# Build the prompt for Claude Code
# We include the specification inline and ask Claude to convert the file
PROMPT=$(
  cat <<'PROMPT_END'
You are migrating a status file from Markdown (.status.md) format to Emacs Org-mode (.status.org) format.

Read the Status-Files.md specification carefully, then convert the provided .status.md file to the new .status.org format.

IMPORTANT INSTRUCTIONS:
1. Output ONLY the converted org-mode content - no explanations, no markdown code fences, no preamble
2. Preserve ALL information from the original file
3. Follow the exact structure defined in the specification:
   - Document-level properties (#+TITLE, #+PROPERTY: next_steps, etc.)
   - Introduction section with :PROPERTIES: drawer
   - Milestones section with subsections (Deliverables, Verification, etc.)
4. Convert verification entries to the new format with test_name, file (when applicable), description, status
5. Use proper org-mode syntax:
   - * for level 1 headers, ** for level 2, *** for level 3
   - :PROPERTIES: ... :END: for property drawers
   - - [ ] for unchecked items, - [x] for checked items
6. If any required properties are missing, infer reasonable values based on the content
7. Set last_updated to today's date:
PROMPT_END
)

# Append today's date
PROMPT="$PROMPT $(date +%Y-%m-%d)

Now convert the file. Remember: output ONLY the org-mode content, nothing else."

# Run Claude Code in print mode
# We pass the specification and input file as context
echo "Running Claude Code to perform conversion..."
echo ""

# Use claude with --print mode for non-interactive output
# Pass both the spec and the input file for context
RESULT=$(claude --print \
  --dangerously-skip-permissions \
  "$PROMPT

--- SPECIFICATION (Status-Files.md) ---
$(cat "$STATUS_SPEC")

--- SOURCE FILE TO CONVERT ($(basename "$INPUT_FILE")) ---
$(cat "$INPUT_FILE")
")

# Check if we got output
if [[ -z "$RESULT" ]]; then
  echo "Error: Claude Code returned empty output" >&2
  exit 1
fi

# Write the result to the output file
echo "$RESULT" >"$OUTPUT_FILE"

echo "Migration complete: $OUTPUT_FILE"
echo ""

# Show a preview of the result
echo "Preview (first 30 lines):"
echo "---"
head -n 30 "$OUTPUT_FILE"
echo "---"
echo ""

# Optionally delete the original
if [[ "$DELETE_ORIGINAL" == "true" ]]; then
  echo "Deleting original file: $INPUT_FILE"
  rm "$INPUT_FILE"
  echo "Original file deleted."
else
  echo "Original file preserved: $INPUT_FILE"
  echo "Use --delete-original to remove it after verifying the migration."
fi

echo ""
echo "Next steps:"
echo "  1. Review the converted file: $OUTPUT_FILE"
echo "  2. Run the linter (when available): just lint-status-files"
echo "  3. Delete the original if satisfied: rm '$INPUT_FILE'"
