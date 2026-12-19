#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Report when a resumed session recorded the pasted note as a user message.

Usage: classify.py <transcript.jsonl> <note marker> <launch> <paste> <enter1>
                   <enter2> <run>   (times as Unix seconds)
"""

import datetime
import json
import sys

path, marker = sys.argv[1], sys.argv[2]
launch, paste, enter1, enter2 = (float(x) for x in sys.argv[3:7])
run = sys.argv[7]


def text_of(entry):
    content = entry.get("message", {}).get("content")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if isinstance(part, dict))
    return ""


recorded = None
startup_notice = None
with open(path) as transcript:
    for line in transcript:
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if entry.get("type") != "user":
            continue
        when = datetime.datetime.fromisoformat(entry["timestamp"].replace("Z", "+00:00")).timestamp()
        if when < launch:
            continue
        text = text_of(entry)
        if marker in text and recorded is None:
            recorded = when
        elif startup_notice is None and "didn't finish before the previous session ended" in text:
            startup_notice = when


def rel(t):
    return "-" if t is None else f"+{t - launch:5.1f}s"


if recorded is None:
    verdict = "HELD: never submitted"
elif recorded < enter1:
    verdict = "submitted before any Enter"
elif recorded < enter2:
    verdict = "submitted by the first Enter"
else:
    verdict = "HELD: the first Enter was ignored; submitted by the second"

print(
    f"run {run}: paste {rel(paste)}, startup notice {rel(startup_notice)}, "
    f"Enter {rel(enter1)} and {rel(enter2)}, note recorded {rel(recorded)} -> {verdict}"
)
