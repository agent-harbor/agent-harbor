#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Custom git merge driver for spell-check dictionary files.

This driver merges .cspell.json and .dic files by taking the union of all words
from the ancestor, current, and other branch versions, then sorting them using
the same logic as `allow_words.py`.

Usage (called by git during merge):
    merge-spell-dicts.py %O %A %B %P

Where:
    %O = ancestor version (temp file)
    %A = current/ours version (temp file) - result should be written here
    %B = other/theirs version (temp file)
    %P = pathname of the file being merged

Git configuration (add to .git/config or ~/.gitconfig):
    [merge "spell-dict"]
        name = Spell dictionary merge driver
        driver = python3 scripts/merge-spell-dicts.py %O %A %B %P

Gitattributes (add to .gitattributes):
    .cspell.json merge=spell-dict
    .vale/config/dictionaries/*.dic merge=spell-dict

After merge completes, run `just sync-spell-dicts` to ensure cspell and vale
dictionaries stay synchronized.
"""

import json
import sys
from pathlib import Path

# Add the scripts directory to the path so we can import allow_words
scripts_dir = Path(__file__).resolve().parent
sys.path.insert(0, str(scripts_dir))

# Import the sort_key function from allow_words.py to ensure consistent ordering
from allow_words import sort_key


def load_cspell_words_from_file(path: Path) -> tuple[dict, set[str]]:
    """
    Load words from a cspell.json file.

    Returns the full JSON data structure and the set of words.
    """
    try:
        with open(path, "r", encoding="utf-8") as f:
            data = json.load(f)
            words = set(data.get("words", []))
            return data, words
    except (json.JSONDecodeError, FileNotFoundError):
        return {"words": []}, set()


def load_dic_words_from_file(path: Path) -> set[str]:
    """
    Load words from a Hunspell .dic file, skipping the count header.
    """
    words = set()
    try:
        with open(path, "r", encoding="utf-8") as f:
            for i, line in enumerate(f):
                line = line.strip()
                # Skip empty lines and the first line if it's just a count
                if not line:
                    continue
                if i == 0 and line.isdigit():
                    continue
                words.add(line)
    except FileNotFoundError:
        pass
    return words


def merge_cspell_json(ancestor: Path, ours: Path, theirs: Path) -> bool:
    """
    Merge .cspell.json files by unioning the 'words' arrays.

    Returns True if merge succeeded (no conflicts), False otherwise.
    """
    # Load words from all three versions
    ancestor_data, ancestor_words = load_cspell_words_from_file(ancestor)
    ours_data, our_words = load_cspell_words_from_file(ours)
    _, their_words = load_cspell_words_from_file(theirs)

    # Union all words
    merged_words = ancestor_words | our_words | their_words

    # Sort using the same key as allow_words.py
    sorted_words = sorted(merged_words, key=sort_key)

    # Use the structure from our version (to preserve other settings like "version", "language", etc.)
    # Fall back to ancestor if ours is broken
    result_data = ours_data if ours_data.get("words") is not None else ancestor_data

    # Update words with sorted union
    result_data["words"] = sorted_words

    # Write result to ours (as required by git merge driver)
    with open(ours, "w", encoding="utf-8") as f:
        json.dump(result_data, f, indent=2, ensure_ascii=False)
        f.write("\n")  # Trailing newline

    return True


def merge_dic_file(ancestor: Path, ours: Path, theirs: Path) -> bool:
    """
    Merge Hunspell .dic files by unioning all words.

    Returns True if merge succeeded (no conflicts), False otherwise.
    """
    # Load words from all three versions
    ancestor_words = load_dic_words_from_file(ancestor)
    our_words = load_dic_words_from_file(ours)
    their_words = load_dic_words_from_file(theirs)

    # Union all words
    merged_words = ancestor_words | our_words | their_words

    # Sort using the same key as allow_words.py for consistency
    sorted_words = sorted(merged_words, key=sort_key)

    # Write result with count header (Hunspell format)
    with open(ours, "w", encoding="utf-8") as f:
        f.write(f"{len(sorted_words)}\n")
        for word in sorted_words:
            f.write(f"{word}\n")

    return True


def main():
    if len(sys.argv) != 5:
        print(f"Usage: {sys.argv[0]} <ancestor> <ours> <theirs> <pathname>", file=sys.stderr)
        print("This script is meant to be called by git as a merge driver.", file=sys.stderr)
        sys.exit(1)

    ancestor = Path(sys.argv[1])
    ours = Path(sys.argv[2])
    theirs = Path(sys.argv[3])
    pathname = sys.argv[4]

    # Determine file type and call appropriate merger
    if pathname.endswith(".cspell.json") or pathname == ".cspell.json":
        success = merge_cspell_json(ancestor, ours, theirs)
    elif pathname.endswith(".dic"):
        success = merge_dic_file(ancestor, ours, theirs)
    else:
        print(f"Unknown file type: {pathname}", file=sys.stderr)
        sys.exit(1)

    # Exit 0 = merge succeeded, non-zero = conflicts
    sys.exit(0 if success else 1)


if __name__ == "__main__":
    main()
