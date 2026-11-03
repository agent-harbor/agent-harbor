# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Where a brain turn's time goes, from timestamps (README.md, "Latency
breakdown").

Two sources, both recorded as they happen:

- The ACP trace of the turn (brain.py `Turn.trace`): when the prompt was
  sent, every `session/update` the adapter sent (tool calls and their status
  changes, reply text), every permission request and its answer, and when
  the prompt's result came back.
- Claude Code's own OpenTelemetry log events, which it sends to a receiver
  in the brain process (`OtlpLogReceiver`; Claude Code monitoring docs,
  https://docs.claude.com/en/docs/claude-code/monitoring-usage):
  `claude_code.api_request` (one model request: `duration_ms`, `ttft_ms`,
  tokens, `query_source`) and `claude_code.tool_result` (one tool:
  `duration_ms`), `claude_code.hook_execution_complete` (the user's hooks for
  one hook event: `total_duration_ms`). The receiver speaks OTLP/HTTP with JSON bodies
  (https://opentelemetry.io/docs/specs/otlp/#otlphttp), so nothing leaves
  the host.

`breakdown()` splits a turn's wall time (prompt sent → prompt result) into
model time (the union of the model requests' intervals), tool time (the
union of the tool calls' intervals, outside model time), hook time (outside
both) and the rest: Claude Code's and the adapter's own work between them
(prompt assembly, permission round trips, process plumbing). An ACP
`tool_call` is announced while the model is still writing the call, so most
of a tool's ACP interval is model time; only its part after the model
request ended counts as tool time.
"""

import json
import threading
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

def claude_code_env(endpoint):
    """Environment that makes Claude Code export its log events to the
    receiver at `endpoint`. OTEL_LOGS_EXPORT_INTERVAL is in milliseconds (its
    default, 5000, would leave a turn's events behind for seconds)."""
    return {
        "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
        "OTEL_LOGS_EXPORTER": "otlp",
        "OTEL_METRICS_EXPORTER": "none",
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL": "http/json",
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": endpoint,
        "OTEL_LOGS_EXPORT_INTERVAL": "250",
    }


# The only attributes kept. Claude Code's events also carry the account's
# identity (user.email, user.account_uuid, organization.id, session.id ...);
# those never leave the receiver, so no trace or results file holds them.
KEEP = frozenset({
    "event.name", "event.timestamp", "model", "query_source", "speed", "effort", "duration_ms", "ttft_ms",
    "input_tokens", "output_tokens", "cache_read_tokens", "cache_creation_tokens", "tool_name", "success",
    "decision", "source", "hook_event", "hook_name", "num_hooks", "num_success", "total_duration_ms",
    "prompt_length", "response_length", "attempt", "status_code", "error_type",
})


def _value(v):
    """An OTLP AnyValue in JSON form as a Python value."""
    for key in ("stringValue", "boolValue", "doubleValue"):
        if key in v:
            return v[key]
    if "intValue" in v:
        return int(v["intValue"])  # proto3 JSON encodes int64 as a string
    if "arrayValue" in v:
        return [_value(x) for x in v["arrayValue"].get("values", [])]
    return None


def num(value):
    """A numeric attribute as a float (Claude Code sends some, such as
    tool_result's duration_ms, as strings); 0.0 when missing or not a number."""
    try:
        return float(value)
    except (TypeError, ValueError):
        return 0.0


def parse_logs(body):
    """The log records of an OTLP ExportLogsServiceRequest (JSON) as
    [{"t": seconds since the epoch, "name": event name, "attrs": {...}}]."""
    out = []
    for rl in body.get("resourceLogs", []):
        for sl in rl.get("scopeLogs", []):
            for rec in sl.get("logRecords", []):
                attrs = {a["key"]: _value(a.get("value", {})) for a in rec.get("attributes", []) if a.get("key") in KEEP}
                name = attrs.get("event.name") or _value(rec.get("body", {})) or ""
                t = int(rec.get("timeUnixNano") or 0) / 1e9
                if not t and attrs.get("event.timestamp"):
                    t = datetime.fromisoformat(attrs["event.timestamp"].replace("Z", "+00:00")).timestamp()
                out.append({"t": t, "name": str(name), "attrs": attrs})
    return out


class OtlpLogReceiver:
    """POST /v1/logs on 127.0.0.1 (a free port); keeps every record."""

    def __init__(self, keep=5000):
        self.records = []
        self.keep = keep
        self.lock = threading.Lock()
        receiver = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass

            def do_POST(self):
                length = int(self.headers.get("Content-Length", 0))
                raw = self.rfile.read(length)
                try:
                    records = parse_logs(json.loads(raw or b"{}"))
                except (ValueError, KeyError, TypeError):
                    records = []
                with receiver.lock:
                    receiver.records.extend(records)
                    del receiver.records[:-receiver.keep]
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.endpoint = f"http://127.0.0.1:{self.server.server_address[1]}/v1/logs"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def between(self, start, end, slack=0.5):
        """Records stamped in [start, end + slack]."""
        with self.lock:
            return [r for r in self.records if start <= r["t"] <= end + slack]


# --------------------------------------------------------------------------
# the breakdown (pure: unit-tested on synthetic traces)
# --------------------------------------------------------------------------

def union(intervals):
    """Merged, sorted [start, end] intervals."""
    out = []
    for s, e in sorted((s, e) for s, e in intervals if e > s):
        if out and s <= out[-1][1]:
            out[-1][1] = max(out[-1][1], e)
        else:
            out.append([s, e])
    return out


def length(intervals):
    return sum(e - s for s, e in intervals)


def subtract(a, b):
    """Intervals of a not covered by b (both merged)."""
    out = []
    for s, e in a:
        cur = s
        for bs, be in b:
            if be <= cur or bs >= e:
                continue
            if bs > cur:
                out.append([cur, bs])
            cur = max(cur, be)
        if cur < e:
            out.append([cur, e])
    return out


def clip(intervals, start, end):
    return [[max(s, start), min(e, end)] for s, e in intervals if min(e, end) > max(s, start)]


def acp_tools(trace):
    """Tool calls from the ACP trace: {id: {"title", "kind", "start", "end", "status"}}."""
    tools = {}
    for e in trace:
        if e["what"] == "tool_call":
            tools.setdefault(e.get("id"), {"title": e.get("title"), "kind": e.get("kind"), "start": e["t"],
                                           "end": None, "status": e.get("status")})
        elif e["what"] == "tool_update" and e.get("id") in tools:
            tool = tools[e["id"]]
            if e.get("title"):
                tool["title"] = e["title"]
            if e.get("status"):
                tool["status"] = e["status"]
            if e.get("status") in ("completed", "failed"):
                tool["end"] = e["t"]
    return tools


def breakdown(trace, records):
    """A turn's wall time split into model, tools and the rest.

    trace: the turn's ACP trace ([{"t", "what", ...}], brain.py Turn.trace);
    records: the telemetry records stamped during it (OtlpLogReceiver.between).
    Every number is seconds and derived from timestamps; None when the
    source is missing (no telemetry: model and the rest are unknown).
    """
    sent = next((e["t"] for e in trace if e["what"] == "prompt_sent"), None)
    ended = next((e["t"] for e in trace if e["what"] == "prompt_result"), None)
    if sent is None or ended is None:
        return None
    updates = [e for e in trace if e["what"] not in ("prompt_sent", "prompt_result", "cancel_sent", "permission")]
    texts = [e["t"] for e in trace if e["what"] == "text"]
    perms = [e for e in trace if e["what"] == "permission"]
    tools = acp_tools(trace)
    tool_iv = union(clip([[t["start"], t["end"] if t["end"] is not None else ended] for t in tools.values()],
                         sent, ended))
    api = [r for r in records if r["name"].endswith("api_request")]
    calls = []
    for r in api:
        dur = num(r["attrs"].get("duration_ms")) / 1000
        ttft = r["attrs"].get("ttft_ms")
        calls.append({"start": r["t"] - dur, "end": r["t"], "secs": round(dur, 3),
                      "ttft": None if ttft is None else round(num(ttft) / 1000, 3),
                      "model": r["attrs"].get("model"), "source": r["attrs"].get("query_source"),
                      "input_tokens": r["attrs"].get("input_tokens"),
                      "cache_read_tokens": r["attrs"].get("cache_read_tokens"),
                      "cache_creation_tokens": r["attrs"].get("cache_creation_tokens"),
                      "output_tokens": r["attrs"].get("output_tokens")})
    # Hooks (the user's settings run them on every prompt and at its end):
    # hook_execution_complete is stamped when they finish, with their total.
    hooks = [{"event": r["attrs"].get("hook_event"), "hooks": r["attrs"].get("num_hooks"),
              "secs": round(num(r["attrs"].get("total_duration_ms")) / 1000, 3), "end": r["t"]}
             for r in records if r["name"].endswith("hook_execution_complete")]
    otel_tools = [{"name": r["attrs"].get("tool_name"), "secs": round(num(r["attrs"].get("duration_ms")) / 1000, 3),
                   "success": r["attrs"].get("success")} for r in records if r["name"].endswith("tool_result")]
    wall = ended - sent
    out = {
        "wall": round(wall, 3),
        "first_update": round(updates[0]["t"] - sent, 3) if updates else None,
        "first_text": round(texts[0] - sent, 3) if texts else None,
        "last_update_to_result": round(ended - updates[-1]["t"], 3) if updates else None,
        "acp_updates": len(updates),
        "permission_requests": len(perms),
        "permission_answer_max": round(max((p.get("answer_secs", 0.0) for p in perms), default=0.0), 4),
        "tools": [{"title": t["title"], "kind": t["kind"], "status": t["status"],
                   "secs": round(((t["end"] if t["end"] is not None else ended) - t["start"]), 3)}
                  for t in tools.values()],
        "tool_secs": round(length(tool_iv), 3),
        "otel_tools": otel_tools,
        "model_calls": [{k: v for k, v in c.items() if k not in ("start", "end")} for c in calls],
        "hooks": [{k: v for k, v in h.items() if k != "end"} for h in hooks],
        "hook_secs": None,
        "model_secs": None,
        "model_ttft_secs": None,
        "tool_secs_outside_model": None,
        "other_secs": None,
        "before_first_model_call": None,
    }
    if records or calls:
        model_iv = union(clip([[c["start"], c["end"]] for c in calls], sent, ended))
        hook_iv = union(clip([[h["end"] - h["secs"], h["end"]] for h in hooks], sent, ended))
        busy = union(model_iv + tool_iv + hook_iv)
        out["hook_secs"] = round(length(subtract(hook_iv, union(model_iv + tool_iv))), 3)
        out["model_secs"] = round(length(model_iv), 3)
        out["model_ttft_secs"] = round(sum(c["ttft"] or 0 for c in calls), 3)
        out["tool_secs_outside_model"] = round(length(subtract(tool_iv, model_iv)), 3)
        out["other_secs"] = round(wall - length(busy), 3)
        if calls:
            out["before_first_model_call"] = round(max(0.0, min(c["start"] for c in calls) - sent), 3)
    return out
