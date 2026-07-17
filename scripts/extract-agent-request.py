#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Extract the first tool-bearing request body from the AHR-agreement proxy
request log and write it as the corpus ``request.json`` for one agent version.

The session_file_ahr_agreement harness writes every LLM request the real agent
makes to ``<crate>/target/session-file-agreement-logs/<name>-requests.jsonl``
(a stream of ``{"type":"request","body":{...}}`` JSON objects). The archive
recorder only needs the first request that declares tools, so we scan for it
and write the bare request body — the recorder then canonicalises its ``tools``
array into ``agent-requests/<tool>/<version>/tools.json``.

Usage: extract-agent-request.py <request-log.jsonl> <out/request.json>
"""

import json
import pathlib
import sys


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: extract-agent-request.py <log.jsonl> <out.json>", file=sys.stderr)
        return 2
    log_path = sys.argv[1]
    out_path = pathlib.Path(sys.argv[2])

    data = pathlib.Path(log_path).read_text()
    dec = json.JSONDecoder()
    i, n = 0, len(data)
    body = None
    while i < n:
        while i < n and data[i] in " \t\r\n":
            i += 1
        if i >= n:
            break
        obj, j = dec.raw_decode(data, i)
        i = j
        if obj.get("type") == "request":
            b = obj.get("body")
            if isinstance(b, dict) and isinstance(b.get("tools"), list) and b["tools"]:
                body = b
                break

    if body is None:
        print(f"ERROR: no tool-bearing request found in {log_path}", file=sys.stderr)
        return 1

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(body, indent=2, ensure_ascii=False))
    print(f"wrote {out_path} ({len(body['tools'])} tools)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
