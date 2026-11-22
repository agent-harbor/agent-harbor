# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Client-side tests of the Python SDK's workflow-run methods (GW4,
``Graph-Workflows.md`` §"Lowering and durable execution").

Why a fake server: as in ``test_sdk.py``, the SDK talks real HTTP over a
loopback socket to an ``http.server`` in a thread, and only the server's
ANSWERS are scripted — a server that predates workflow runs, a run that is
blocked, a wait answered without being held. A real ``ah-rest-server`` cannot
be made to answer each of those on demand. The positive paths against the real
server run in ``crates/ah-rest-server/tests/gw_structured_execution.rs``. These
tests mirror ``js-libs/sdk/tests/workflow-runs.test.ts``.
"""

from __future__ import annotations

import hashlib
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

from agent_harbor import (
    TaskOrchestrationSDK,
    UnsupportedContract,
    WorkflowDefinitionRejected,
    WorkflowRunNotSucceeded,
    WorkflowRunWaitTimeout,
)
from agent_harbor.graph import WorkflowGraph
from agent_harbor.workflow_graph import default_workflow_graph_contract
from test_sdk import SdkTestCase

RUN_ID = "run_0123456789abcdef0123456789abcdef"
RUNS_PATH = "/api/v1/tasks/task-1/workflow-runs"
SCRIPT = "echo é\n"
WAIT_DEFINITION = {
    "id": "w",
    "schemaVersion": 1,
    "body": {"kind": "wait", "id": "hold", "until": {"on": "event", "event": "go"}},
}
SCRIPT_DEFINITION = {
    "id": "s",
    "schemaVersion": 1,
    "assets": [
        {"path": "step.sh", "digest": "sha256:" + hashlib.sha256(SCRIPT.encode()).hexdigest()}
    ],
    "body": {"kind": "script", "id": "step", "asset": "step.sh"},
}


def run_view(status: str, **extra: object) -> dict[str, object]:
    return {
        "graphSchemaVersion": 2,
        "run": {
            "contractVersion": 1,
            "id": RUN_ID,
            "taskId": "task-1",
            "key": "nightly",
            "status": status,
            "revision": 3,
            **extra,
        },
        "nodes": [],
    }


class FakeRunsHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    runs_contract: dict[str, object] | None = None
    wait_answers: list[dict[str, object]] = []
    requests: list[dict[str, object]] = []

    def do_GET(self) -> None:
        url = urlsplit(self.path)
        self._record(url)
        if url.path == "/api/v1/sdk":
            contracts: dict[str, object] = {
                "operations": {"versions": [1], "kinds": ["session", "script", "wait"], "lifecycle": []},
                "workflowGraph": default_workflow_graph_contract(),
                "workflowRegistry": {"versions": [1]},
            }
            if self.runs_contract is not None:
                contracts["workflowRuns"] = self.runs_contract
            self._json(
                {
                    "version": "1.0",
                    "taskId": "task-1",
                    "capabilities": [],
                    "contracts": contracts,
                    "limits": {"graphNodes": 512, "graphDepth": 32},
                }
            )
            return
        if url.path == f"{RUNS_PATH}/{RUN_ID}/wait":
            index = sum(1 for r in self.requests if r["path"] == url.path) - 1
            self._json(self.wait_answers[min(index, len(self.wait_answers) - 1)])
            return
        if url.path == f"{RUNS_PATH}/{RUN_ID}":
            self._json(run_view("running"))
            return
        if url.path == RUNS_PATH:
            self._json({"runs": [run_view("running")["run"]]})
            return
        self._json({"detail": "not found"}, status=404)

    def do_POST(self) -> None:
        url = urlsplit(self.path)
        self._record(url)
        if url.path == RUNS_PATH:
            self._json({"disposition": "created", **run_view("running")}, status=201)
            return
        if url.path == f"{RUNS_PATH}/{RUN_ID}/cancel":
            self._json(run_view("cancelled"))
            return
        self._json({"detail": "not found"}, status=404)

    def _record(self, url) -> None:
        size = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(size).decode("utf-8")) if size else None
        self.requests.append(
            {
                "method": self.command,
                "path": url.path,
                "query": parse_qs(url.query),
                "if_match": self.headers.get("If-Match"),
                "body": body,
                "at": time.monotonic(),
            }
        )

    def _json(self, body, status: int = 200) -> None:
        payload = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_args) -> None:
        return


class WorkflowRunTests(SdkTestCase):
    def setUp(self) -> None:
        super().setUp()
        FakeRunsHandler.runs_contract = {"versions": [1], "lifecycle": ["cancel"], "builtinGates": ["review"]}
        FakeRunsHandler.wait_answers = [run_view("running")]
        FakeRunsHandler.requests = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), FakeRunsHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.sdk = TaskOrchestrationSDK(
            base_url=f"http://127.0.0.1:{self.server.server_port}/api/v1", token="token"
        )

    def tearDown(self) -> None:
        self.log(json.dumps(FakeRunsHandler.requests, indent=2, default=str))
        self.server.shutdown()
        self.thread.join(timeout=2)
        self.server.server_close()
        super().tearDown()

    def posts(self) -> list[dict[str, object]]:
        return [r for r in FakeRunsHandler.requests if r["method"] == "POST"]

    def non_discovery(self) -> list[dict[str, object]]:
        return [r for r in FakeRunsHandler.requests if r["path"] != "/api/v1/sdk"]

    def test_a_server_without_workflow_runs_is_refused_before_anything_is_sent(self) -> None:
        FakeRunsHandler.runs_contract = None
        with self.assertRaises(UnsupportedContract) as refused:
            self.sdk.start_workflow_run(WAIT_DEFINITION, key="k")
        self.assertEqual(refused.exception.code, "unsupported_contract_version")
        self.assertEqual(self.posts(), [])

    def test_an_invalid_definition_or_tampered_asset_is_refused_client_side(self) -> None:
        invalid = {**WAIT_DEFINITION, "body": {"kind": "sequence", "id": "x", "steps": "nope"}}
        with self.assertRaises(WorkflowDefinitionRejected) as refused:
            self.sdk.start_workflow_run(invalid, key="k")
        self.assertEqual(refused.exception.diagnostics[0]["field"], "body.steps")
        with self.assertRaises(WorkflowDefinitionRejected):
            self.sdk.start_workflow_run(
                SCRIPT_DEFINITION, key="k", assets={"step.sh": "echo changed\n"}
            )
        self.assertEqual(self.posts(), [])

    def test_the_definition_input_and_asset_bytes_are_sent_as_utf8_text(self) -> None:
        graph = WorkflowGraph(SCRIPT_DEFINITION, {}, {"step.sh": SCRIPT.encode("utf-8")})
        started = self.sdk.start_workflow_run(graph, key="nightly", input={"n": 1})
        self.assertEqual(started["disposition"], "created")
        self.sdk.start_workflow_run(WAIT_DEFINITION, key="plain")
        first, second = self.posts()
        self.assertEqual(first["path"], RUNS_PATH)
        self.assertEqual(
            first["body"],
            {
                "contractVersion": 1,
                "key": "nightly",
                "definition": SCRIPT_DEFINITION,
                "assets": {"step.sh": SCRIPT},
                "input": {"n": 1},
            },
        )
        self.assertEqual(
            second["body"], {"contractVersion": 1, "key": "plain", "definition": WAIT_DEFINITION}
        )

    def test_the_runs_agent_is_sent_only_when_named_and_a_computed_prompt_is_validated(self) -> None:
        rendered = {
            "id": "r",
            "schemaVersion": 1,
            "assets": SCRIPT_DEFINITION["assets"],
            "body": {
                "kind": "sequence",
                "id": "main",
                "steps": [
                    {
                        "kind": "script",
                        "id": "render",
                        "asset": "step.sh",
                        "outputSchema": {"type": "object", "properties": {"prompt": {"type": "string"}}},
                    },
                    {
                        "kind": "session",
                        "id": "work",
                        "role": "implementation",
                        "prompt": {"op": "ref", "path": "render.prompt"},
                    },
                ],
            },
        }
        self.sdk.start_workflow_run(rendered, key="campaign", assets={"step.sh": SCRIPT}, agent="codex")
        (post,) = self.posts()
        self.assertEqual(post["body"]["agent"], "codex")
        self.assertEqual(post["body"]["definition"], rendered)
        mistyped = json.loads(json.dumps(rendered))
        mistyped["body"]["steps"][1]["prompt"] = {"op": "length", "arg": {"op": "ref", "path": "render.prompt"}}
        with self.assertRaises(WorkflowDefinitionRejected) as refused:
            self.sdk.start_workflow_run(mistyped, key="bad", assets={"step.sh": SCRIPT})
        self.assertEqual(
            [(d["code"], d["field"]) for d in refused.exception.diagnostics],
            [("type_mismatch", "body.steps[1].prompt")],
        )
        self.assertEqual(len(self.posts()), 1)

    def test_asset_bytes_that_are_not_utf8_are_refused(self) -> None:
        with self.assertRaises(ValueError):
            self.sdk.start_workflow_run(SCRIPT_DEFINITION, key="k", assets={"step.sh": b"\xff"})
        self.assertEqual(self.non_discovery(), [])

    def test_runs_are_read_and_listed_at_their_routes(self) -> None:
        self.assertEqual(self.sdk.read_workflow_run(RUN_ID)["run"]["id"], RUN_ID)
        self.assertEqual(len(self.sdk.list_workflow_runs()), 1)
        self.assertEqual(
            [r["path"] for r in self.non_discovery()], [f"{RUNS_PATH}/{RUN_ID}", RUNS_PATH]
        )

    def test_wait_returns_the_output_of_a_succeeded_run_and_paces_early_answers(self) -> None:
        FakeRunsHandler.wait_answers = [
            run_view("running"),
            run_view("running"),
            run_view("succeeded", output={"ok": True}),
        ]
        self.assertEqual(self.sdk.wait_workflow_run(RUN_ID), {"ok": True})
        waits = [r for r in self.non_discovery() if r["path"].endswith("/wait")]
        self.assertEqual(len(waits), 3)
        for earlier, later in zip(waits, waits[1:]):
            self.assertGreaterEqual(later["at"] - earlier["at"], 0.15)

    def test_a_blocked_failed_or_cancelled_run_raises_with_its_view(self) -> None:
        for status, extra, expected in (
            ("blocked", {"blockers": [{"code": "condition_unknown", "detail": "unknown"}]}, "condition_unknown"),
            ("failed", {"error": {"error": "completion_gate_unmet", "detail": "1 clean"}}, "completion_gate_unmet"),
            ("cancelled", {"error": {"error": "cancelled", "detail": "by manager"}}, "cancelled"),
        ):
            FakeRunsHandler.wait_answers = [run_view(status, **extra)]
            FakeRunsHandler.requests = []
            with self.assertRaises(WorkflowRunNotSucceeded) as raised:
                self.sdk.wait_workflow_run_view(RUN_ID)
            self.assertEqual(raised.exception.view["run"]["status"], status)
            self.assertIn(expected, str(raised.exception))

    def test_wait_honours_its_own_deadline(self) -> None:
        with self.assertRaises(WorkflowRunWaitTimeout):
            self.sdk.wait_workflow_run_view(RUN_ID, timeout=0.05)

    def test_cancel_carries_the_etag_precondition(self) -> None:
        self.sdk.cancel_workflow_run(RUN_ID, '"run-r3"')
        self.sdk.cancel_workflow_run(RUN_ID)
        first, second = self.posts()
        self.assertEqual(first["path"], f"{RUNS_PATH}/{RUN_ID}/cancel")
        self.assertEqual(first["if_match"], '"run-r3"')
        self.assertEqual(second["if_match"], "*")
