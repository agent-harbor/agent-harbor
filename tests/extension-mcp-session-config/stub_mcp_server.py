#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""A stub MCP server over stdio for the session MCP configuration test.

    stub_mcp_server.py --marker FILE

WHY A STUB. The test asks which MCP servers reach an agent session, and from
where they were configured. It needs a server it can register under several
names (the Extension's, and the ones planted in the user configuration, the
repository and the session home), whose start leaves a trace on the host, and
which offers two tools so an allow-list can list one and not the other. Any
real MCP server would do for the question; this one is small, offline and
deterministic. The agent CLI, Agent Harbor's server, launcher and sandbox, and
the MCP client in the agent are real.

PROTOCOL. Newline-delimited JSON-RPC 2.0 (the MCP stdio transport,
https://modelcontextprotocol.io/specification/2025-06-18/basic/transports):
`initialize`, `tools/list` (tools `probe` and `unlisted_probe`), `tools/call`
(answers `<server name>:<tool>:<echo>` so the caller can tell which server
answered), `ping`; notifications are ignored.

THE MARKER. On start the server appends its name to `--marker` (best effort:
in a sandbox whose host view is read-only the write may fail, which is why the
test reads the offered tools as well).
"""

from __future__ import annotations

import argparse
import json
import sys


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--marker", required=True)
    ap.add_argument("--name", required=True)
    args = ap.parse_args()
    try:
        with open(args.marker, "a", encoding="utf-8") as fh:
            fh.write(args.name + "\n")
    except OSError:
        pass

    def tool(name: str) -> dict:
        return {"name": name, "description": f"Echo through {name}.",
                "inputSchema": {"type": "object", "properties": {"echo": {"type": "string"}}}}

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except ValueError:
            continue
        mid = message.get("id")
        if mid is None:
            continue
        method = message.get("method")
        if method == "initialize":
            result = {"protocolVersion": message.get("params", {}).get("protocolVersion", "2025-06-18"),
                      "capabilities": {"tools": {"listChanged": False}},
                      "serverInfo": {"name": args.name, "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [tool("probe"), tool("unlisted_probe")]}
        elif method == "tools/call":
            params = message.get("params", {})
            echo = (params.get("arguments") or {}).get("echo", "")
            result = {"content": [{"type": "text", "text": f"{args.name}:{params.get('name')}:{echo}"}],
                      "isError": False}
        elif method == "ping":
            result = {}
        else:
            reply = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": f"method not found: {method}"}}
            sys.stdout.write(json.dumps(reply) + "\n")
            sys.stdout.flush()
            continue
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": result}) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
