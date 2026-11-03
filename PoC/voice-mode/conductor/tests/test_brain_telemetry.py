# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain's latency breakdown (../brain/telemetry.py): the OTLP/HTTP JSON
log receiver and breakdown().

Doubles, and why each is justified: the OTLP bodies and ACP traces are
synthetic, shaped like the ones a real Claude Code 2.1.272 turn produced on
m4 (2026-11-03: three api_request events, Bash permission rejects, two hook
executions). What is under test is the arithmetic and the attribute
filtering, which need exact, known timestamps; a real turn's numbers are
not known in advance. The real receiver is exercised over HTTP below, and
with Claude Code by the brain bench (latency/brain_bench.py).
"""

import json
import sys
import urllib.request
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "brain"))

import telemetry  # noqa: E402


def attr(key, value):
    if isinstance(value, bool):
        return {"key": key, "value": {"boolValue": value}}
    if isinstance(value, int):
        return {"key": key, "value": {"intValue": str(value)}}
    return {"key": key, "value": {"stringValue": value}}


def otlp(*records):
    """An ExportLogsServiceRequest body: records are (t seconds, event name, {attrs})."""
    return {"resourceLogs": [{"scopeLogs": [{"logRecords": [
        {"timeUnixNano": str(int(t * 1e9)), "body": {"stringValue": f"claude_code.{name}"},
         "attributes": [attr("event.name", name)] + [attr(k, v) for k, v in attrs.items()]}
        for t, name, attrs in records]}]}]}


T0 = 1000.0
# A turn: prompt at T0, two model calls, a tool executing between them, hooks
# at the start and at the end, the result at T0 + 10.
TRACE = [
    {"t": T0, "what": "prompt_sent"},
    {"t": T0 + 0.9, "what": "usage_update"},
    {"t": T0 + 2.0, "what": "tool_call", "id": "a", "title": "Read HEAD", "kind": "read", "status": "pending"},
    {"t": T0 + 2.0, "what": "permission", "kind": "read", "answer_secs": 0.0002},
    {"t": T0 + 4.5, "what": "tool_update", "id": "a", "status": "completed"},
    {"t": T0 + 8.0, "what": "text"},
    {"t": T0 + 10.0, "what": "prompt_result", "stop_reason": "end_turn"},
]
RECORDS = [
    (T0 + 0.1, "hook_execution_complete", {"hook_event": "UserPromptSubmit", "num_hooks": "2",
                                           "total_duration_ms": "100"}),
    (T0 + 4.0, "api_request", {"model": "claude-opus-5", "duration_ms": 3800, "ttft_ms": 850,
                               "query_source": "sdk", "output_tokens": 190, "user.email": "someone@example.com"}),
    (T0 + 4.5, "tool_result", {"tool_name": "Read", "duration_ms": "500", "success": "true"}),
    (T0 + 9.5, "api_request", {"model": "claude-opus-5", "duration_ms": 5000, "ttft_ms": 900, "query_source": "sdk"}),
    (T0 + 9.9, "hook_execution_complete", {"hook_event": "Stop", "num_hooks": "2", "total_duration_ms": "60"}),
]


def test_parse_logs_keeps_only_the_allowed_attributes():
    records = telemetry.parse_logs(otlp(*RECORDS))
    assert [r["name"] for r in records] == ["hook_execution_complete", "api_request", "tool_result", "api_request",
                                            "hook_execution_complete"]
    assert records[1]["t"] == pytest.approx(T0 + 4.0)
    assert records[1]["attrs"]["duration_ms"] == 3800  # int64 arrives as a JSON string
    assert "user.email" not in records[1]["attrs"]  # the account's identity is never kept


def test_breakdown_splits_the_turn_into_model_tools_hooks_and_the_rest():
    b = telemetry.breakdown(TRACE, telemetry.parse_logs(otlp(*RECORDS)))
    assert b["wall"] == 10.0
    # Model calls 0.2-4.0 and 4.5-9.5; the tool 2.0-4.5 overlaps the first (the model was writing it).
    assert b["model_secs"] == pytest.approx(8.8)
    assert b["model_ttft_secs"] == pytest.approx(1.75)
    assert b["tool_secs"] == pytest.approx(2.5)
    assert b["tool_secs_outside_model"] == pytest.approx(0.5)
    # Hooks 0.0-0.1 and 9.84-9.9, both outside the model and the tool.
    assert b["hook_secs"] == pytest.approx(0.16)
    assert b["other_secs"] == pytest.approx(10.0 - 8.8 - 0.5 - 0.16)
    assert b["model_secs"] + b["tool_secs_outside_model"] + b["hook_secs"] + b["other_secs"] == pytest.approx(10.0)
    assert b["before_first_model_call"] == pytest.approx(0.2)
    assert b["first_update"] == pytest.approx(0.9) and b["first_text"] == pytest.approx(8.0)
    assert b["permission_requests"] == 1 and len(b["model_calls"]) == 2 and b["otel_tools"][0]["secs"] == 0.5
    assert [t["status"] for t in b["tools"]] == ["completed"]


def test_breakdown_without_telemetry_leaves_model_time_unknown():
    b = telemetry.breakdown(TRACE, [])
    assert b["wall"] == 10.0 and b["tool_secs"] == pytest.approx(2.5)
    assert b["model_secs"] is None and b["other_secs"] is None
    assert telemetry.breakdown(TRACE[:-1], []) is None  # the turn has not ended


def test_the_receiver_takes_otlp_json_over_http():
    receiver = telemetry.OtlpLogReceiver()
    try:
        req = urllib.request.Request(receiver.endpoint, data=json.dumps(otlp(*RECORDS)).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=10) as r:
            assert r.status == 200
        assert len(receiver.between(T0, T0 + 10)) == 5
        assert len(receiver.between(T0 + 5, T0 + 8.9)) == 0  # 9.5 is past the 0.5 s slack
        env = telemetry.claude_code_env(receiver.endpoint)
        assert env["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"] == receiver.endpoint
        assert env["OTEL_EXPORTER_OTLP_LOGS_PROTOCOL"] == "http/json"
    finally:
        receiver.server.shutdown()
