# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Client-side tests of the Python TaskOrchestrationSDK.

Why a fake server: every test here talks real HTTP over a loopback socket to an
``http.server`` running in a thread, so the SDK's URL building, headers, body
encoding, ``urllib`` error mapping and socket timeouts are all exercised as
they are in production. Only the server's ANSWERS are scripted, and that is the
point of these tests: they pin what the client does with a response, including
responses a current server never sends, such as a server that predates the
operation API and reports no ``contracts``, one that advertises another
contract version, or one that answers a long-poll ``wait`` without holding it.
A real ``ah-rest-server`` cannot be made to answer that way without building an
old one. The positive operation paths against the real server are covered by
``crates/ah-rest-server/tests/gw_operations.rs``
(``e2e_gw_operation_contract_and_idempotency``); the operation tests below
mirror ``js-libs/sdk/tests/operations.test.ts`` on the TypeScript side, and the
GW2 tests (script-asset pinning, the ``script``/``workflow``/``integration``/
``wait`` kinds, ``reconcile`` and the wait-event buffer) mirror
``js-libs/sdk/tests/operations-gw2.test.ts``. Script assets are pinned from
real temporary files; only the server is scripted.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs, urlsplit

from agent_harbor import (
    CONTRACT_ERROR_CODES,
    BudgetExhausted,
    FeedbackSessionRequired,
    LoopStateConflict,
    OperationNotSucceeded,
    OperationRejected,
    OperationWaitTimeout,
    ScriptAssetError,
    SdkError,
    SdkScopeViolation,
    TaskOrchestrationSDK,
    UnsupportedContract,
    infer_script_interpreter,
    pin_script_asset,
    read_script_asset,
)


class SdkTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._log = tempfile.NamedTemporaryFile(
            prefix=f"agent-harbor-python-sdk-{self._testMethodName}-",
            suffix=".log",
            delete=False,
            mode="w",
            encoding="utf-8",
        )

    def tearDown(self) -> None:
        failed = any(
            error
            for test, error in self._outcome.result.errors + self._outcome.result.failures
            if test is self
        )
        self._log.close()
        if failed:
            path = Path(self._log.name)
            print(f"PY_SDK_TEST_LOG path={path} size={path.stat().st_size}")

    def log(self, message: str) -> None:
        self._log.write(message + "\n")
        self._log.flush()


class FakeSdkHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    loop_state = {"iteration": 0}
    etag = '"initial"'
    memory: dict[str, str] = {}
    requests: list[dict[str, object]] = []
    # Recorded separately from `requests`, which cannot read the body: `_record`
    # runs before the handler consumes the stream. What a wire-name test asserts
    # on is the body, so the sub-session route keeps its own copies.
    sub_session_bodies: list[dict[str, object]] = []
    feedback_bodies: list[dict[str, object]] = []

    def do_GET(self) -> None:
        self._record()
        if self.path == "/api/v1/sdk":
            self._json(
                {
                    "version": "1",
                    "taskId": "task-1",
                    "capabilities": ["spawnSession", "writeLoopState"],
                }
            )
            return
        if self.path == "/api/v1/tasks/task-1/loop-state":
            self._json({"stateJson": self.loop_state, "etag": self.etag})
            return
        if self.path == "/api/v1/tasks":
            self._json({"detail": "forbidden"}, status=403)
            return
        if self.path == "/api/v1/tasks/task-1/budget":
            self._json(
                {
                    "unit": "tokens",
                    "total": 200000,
                    "spent": 140000,
                    "remaining": 60000,
                    "reserved": 40000,
                    "breakdown": {"asks": 0, "sessions": 140000},
                }
            )
            return
        if self.path == "/api/v1/sessions/session-1/events":
            payload = b'data: {"type":"session.started"}\n\n'
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if self.path.startswith("/api/v1/tasks/task-1/memory/"):
            filename = self.path.rsplit("/", 1)[-1]
            content = self.memory.get(filename, "")
            self._json(
                {
                    "filename": filename,
                    "content": content,
                    "size": len(content.encode("utf-8")),
                    "etag": '"memory"',
                }
            )
            return
        self._json({"detail": "not found"}, status=404)

    def do_PUT(self) -> None:
        self._record()
        if self.path == "/api/v1/tasks/task-1/loop-state":
            if self.headers.get("If-Match") != self.etag:
                self._json({"detail": "loop-state ETag conflict"}, status=412)
                return
            self.loop_state = self._read_json()
            self.etag = '"next"'
            self._json({"etag": self.etag})
            return
        if self.path.startswith("/api/v1/tasks/task-1/memory/"):
            filename = self.path.rsplit("/", 1)[-1]
            self.memory[filename] = self._read_json()["content"]
            self._json(
                {
                    "filename": filename,
                    "content": self.memory[filename],
                    "size": len(self.memory[filename].encode("utf-8")),
                    "etag": '"memory"',
                }
            )
            return
        self._json({"detail": "not found"}, status=404)

    def do_POST(self) -> None:
        self._record()
        if self.path == "/api/v1/tasks/task-1/sub-sessions":
            body = self._read_json()
            self.sub_session_bodies.append(body)
            # A reviewer is the role this fake has no budget for, so the same
            # endpoint answers both the admitted and the refused case.
            if body["role"] == "reviewer":
                self._json(
                    {
                        "error": "budget_exhausted",
                        "unit": "tokens",
                        "remaining": 60000,
                        "reserved": 40000,
                        "available": 20000,
                        "required": 40000,
                        "detail": "a 'reviewer' sub-session needs 40000 tokens",
                    },
                    status=429,
                )
                return
            self._json({"id": "session-1", "role": body["role"], "status": "running"})
            return
        if self.path == "/api/v1/tasks/task-1/feedback":
            self.feedback_bodies.append(self._read_json())
            self._json({"id": "fb-1", "taskId": "task-1", "status": "pending"}, status=201)
            return
        if self.path == "/api/v1/tasks/task-1/milestones/append":
            self._json({"appended": True, "milestoneId": self._read_json()["milestoneId"]})
            return
        if self.path == "/api/v1/tasks/task-1/memory/search":
            query = self._read_json()["query"]
            self._json({"results": [{"filename": "notes.md", "snippet": query, "score": 1.0}]})
            return
        if self.path.endswith("/append"):
            filename = self.path.split("/memory/", 1)[1].removesuffix("/append")
            self.memory[filename] = self.memory.get(filename, "") + self._read_json()["entry"]
            self._json(
                {
                    "filename": filename,
                    "content": self.memory[filename],
                    "size": len(self.memory[filename].encode("utf-8")),
                    "etag": '"memory"',
                }
            )
            return
        if self.path == "/api/v1/manager/notifications":
            self._json({"delivered": True, "messageId": "msg-1"})
            return
        if self.path == "/api/v1/ask":
            # The ask-COUNT ceiling: also a 429, and deliberately NOT a
            # budget refusal. It is the control for the discrimination below.
            self._json({"detail": "task task-1 has reached its ask ceiling of 2000"}, status=429)
            return
        self._json({"detail": "not found"}, status=404)

    def _record(self) -> None:
        self.requests.append(
            {
                "path": self.path,
                "method": self.command,
                "authorization": self.headers.get("Authorization"),
            }
        )

    def _read_json(self):
        size = int(self.headers.get("Content-Length", "0"))
        if size == 0:
            return None
        return json.loads(self.rfile.read(size).decode("utf-8"))

    def _json(self, body, status: int = 200) -> None:
        payload = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_args) -> None:
        return


class TaskOrchestrationSDKTests(SdkTestCase):
    def setUp(self) -> None:
        super().setUp()
        FakeSdkHandler.loop_state = {"iteration": 0}
        FakeSdkHandler.etag = '"initial"'
        FakeSdkHandler.memory = {}
        FakeSdkHandler.requests = []
        FakeSdkHandler.sub_session_bodies = []
        FakeSdkHandler.feedback_bodies = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), FakeSdkHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base_url = f"http://127.0.0.1:{self.server.server_port}/api/v1"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.thread.join(timeout=2)
        self.server.server_close()
        super().tearDown()

    def test_planning_loop_calls_are_authorized_and_typed(self) -> None:
        sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token")

        capabilities = sdk.discover()
        session = sdk.spawn_session(role="implementation", prompt="implement M19")
        state = sdk.read_loop_state()
        write = sdk.write_loop_state({"iteration": 1}, state.etag)
        milestone = sdk.append_milestone_entry(
            entry_type="manager_note", milestone_id="M19", payload={"ok": True}
        )
        sdk.memory.write("notes.md", "alpha")
        sdk.memory.append("notes.md", "\nbeta")
        matches = sdk.memory.search("alpha")
        notification = sdk.channels.notify(
            category="status", urgency="low", title="M19", body="done"
        )
        events = list(sdk.subscribe_events("session-1"))

        self.log(json.dumps(FakeSdkHandler.requests, indent=2))
        self.assertEqual(capabilities["taskId"], "task-1")
        self.assertEqual(session["id"], "session-1")
        self.assertEqual(write["etag"], '"next"')
        self.assertTrue(milestone["appended"])
        self.assertEqual(matches[0]["filename"], "notes.md")
        self.assertTrue(notification["delivered"])
        self.assertEqual(events[0]["type"], "session.started")
        self.assertTrue(
            all(
                request["authorization"] == "AhSdkToken token"
                for request in FakeSdkHandler.requests
            )
        )

    def test_a_feedback_request_names_the_session_the_sdk_runs_in(self) -> None:
        with mock.patch.dict(os.environ, {"AH_SESSION_ID": "ses-from-env"}):
            from_env = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")
        from_env.feedback.queue({"type": "question", "question": "Ship it?"})
        # A session the request names itself wins over the environment's.
        from_env.feedback.ask({"type": "question", "question": "Now?", "sessionId": "ses-own"})
        from_argument = TaskOrchestrationSDK(
            base_url=self.base_url, token="token", task_id="task-1", session_id="ses-arg"
        )
        from_argument.feedback.queue({"type": "question", "question": "Later?"})

        self.log(json.dumps(FakeSdkHandler.feedback_bodies, indent=2))
        self.assertEqual(
            FakeSdkHandler.feedback_bodies,
            [
                {"type": "question", "question": "Ship it?", "sessionId": "ses-from-env"},
                {"type": "question", "question": "Now?", "sessionId": "ses-own"},
                {"type": "question", "question": "Later?", "sessionId": "ses-arg"},
            ],
        )

    def test_a_feedback_request_with_no_session_is_refused_before_the_server_is_called(
        self,
    ) -> None:
        # Blank is no session: a variable a launcher left empty must not be
        # sent as one.
        with mock.patch.dict(os.environ, {"AH_SESSION_ID": "  "}):
            sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")

        with self.assertRaisesRegex(FeedbackSessionRequired, "sessionId"):
            sdk.feedback.queue({"type": "question", "question": "Ship it?"})
        with self.assertRaises(FeedbackSessionRequired):
            sdk.feedback.ask({"type": "question", "question": "Ship it?", "sessionId": ""})

        self.log(json.dumps(FakeSdkHandler.requests, indent=2))
        self.assertEqual(FakeSdkHandler.requests, [])
        self.assertEqual(FakeSdkHandler.feedback_bodies, [])

    def test_typed_errors(self) -> None:
        sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")

        with self.assertRaises(LoopStateConflict):
            sdk.write_loop_state({"iteration": 2}, '"stale"')

        with self.assertRaises(SdkScopeViolation):
            sdk.request("/tasks")

    def test_budget_is_readable_and_refusals_are_typed(self) -> None:
        sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")

        budget = sdk.budget()
        self.assertEqual(budget.unit, "tokens")
        self.assertEqual(budget.total, 200000)
        self.assertEqual(budget.remaining, 60000)
        self.assertEqual(budget.reserved, 40000)
        self.assertEqual(budget.breakdown["sessions"], 140000)

        # There is no setter. Asserted rather than merely absent: the ceiling is
        # set at task creation, and a Manager that wants more asks the user.
        for forbidden in ("set_budget", "write_budget", "put_budget", "raise_budget"):
            self.assertFalse(hasattr(sdk, forbidden), forbidden)

        # A spend refusal carries the numbers a Manager has to act on.
        with self.assertRaises(BudgetExhausted) as refused:
            sdk.spawn_session(role="reviewer", prompt="review it")
        self.assertEqual(refused.exception.required, 40000)
        self.assertEqual(refused.exception.remaining, 60000)
        self.assertEqual(refused.exception.available, 20000)
        self.assertEqual(refused.exception.status, 429)

        # The CONTROL: the ask-count ceiling is also a 429 and must NOT be
        # mistaken for a spend refusal, because the two call for different
        # responses — "ask the user for more budget" versus "this loop is
        # looping".
        with self.assertRaises(SdkError) as counted:
            sdk.request("/ask", method="POST", body={"prompt": "hi"})
        self.assertNotIsInstance(counted.exception, BudgetExhausted)

    def test_a_prompt_prefix_is_sent_under_the_name_the_server_documents(self) -> None:
        """The spawn request's prefix field goes out as ``promptPrefix``.

        The field was renamed because ``compactionPrompt`` claimed a behaviour
        the server does not have — its whole effect is a prefix and a blank
        line. The server still accepts the old spelling through a serde alias,
        which is exactly what makes this untestable by observing a response:
        both names are admitted, so only the bytes on the wire say which one
        this SDK sends. Hence the body assertion.

        The deprecated keyword is pinned in the same test, because "the new name
        is sent" and "the old caller still works" are one change and a revert of
        either half must fail here.
        """
        sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")

        sdk.spawn_session(
            role="implementation",
            prompt="implement M1",
            prompt_prefix="here is what happened so far",
        )

        # The deprecated spelling is still accepted and means the same field,
        # so an existing caller keeps working rather than failing on a kwarg.
        with self.assertWarns(DeprecationWarning):
            sdk.spawn_session(
                role="implementation",
                prompt="implement M1",
                compaction_prompt="here is what happened so far",
            )

        self.log(json.dumps(FakeSdkHandler.sub_session_bodies, indent=2))
        self.assertEqual(len(FakeSdkHandler.sub_session_bodies), 2)
        for body in FakeSdkHandler.sub_session_bodies:
            self.assertEqual(body["promptPrefix"], "here is what happened so far")
            self.assertNotIn("compactionPrompt", body)

        # Naming the same field twice with different text has no sensible
        # reading, so it is refused rather than resolved by a precedence rule
        # nobody would remember.
        with self.assertRaises(TypeError):
            sdk.spawn_session(
                role="implementation",
                prompt="implement M1",
                prompt_prefix="new",
                compaction_prompt="old",
            )


# ---------------------------------------------------------------------------
# Durable operations (`Graph-Workflows.md` §"Shared operation API", GW1)
# ---------------------------------------------------------------------------

OPERATION_ID = "op_0123456789abcdef0123456789abcdef"
OPERATIONS_PATH = "/api/v1/tasks/task-1/operations"
WAIT_EVENTS_PATH = "/api/v1/tasks/task-1/wait-events"

CONTRACTS = {
    "operations": {"versions": [1], "kinds": ["session"], "lifecycle": ["cancel", "resume"]},
    "workflowGraph": {"schemaVersions": [1], "nodeKinds": ["session"], "expressionOperators": ["ref"]},
    "workflowRegistry": {"versions": [1]},
}


def operation_record(status: str, **extra: object) -> dict[str, object]:
    return {
        "contractVersion": 1,
        "id": OPERATION_ID,
        "taskId": "task-1",
        "key": "k",
        "scope": {},
        "kind": "session",
        "status": status,
        "inputDigest": "sha256:00",
        "request": {},
        "revision": 1,
        "attempts": 1,
        "receipts": [],
        "createdBy": {"role": "manager", "subject": "manager:task-1"},
        "createdAt": "t",
        "updatedAt": "t",
        **extra,
    }


class FakeOperationsHandler(BaseHTTPRequestHandler):
    """Scripted answers for the operation routes; reset by each test's setUp."""

    protocol_version = "HTTP/1.1"
    # What `GET /sdk` reports. The default speaks contract 1.
    sdk_body: dict[str, object] = {}
    # `(status, body)` answered to `POST /operations` instead of a record.
    start_refusal: tuple[int, dict[str, object]] | None = None
    # The statuses successive `wait` calls report; the last one repeats.
    wait_statuses: list[str] = ["running"]
    wait_extra: dict[str, object] = {}
    # Whether `wait` holds an unsettled answer for `timeoutMs`, as the real
    # server does (`wait_operation` in crates/ah-rest-server/src/handlers/
    # operations.rs). False models a server that answers immediately.
    hold_waits = True
    # `(status, body)` answers to `POST /wait-events`, consumed in order; when
    # empty the event is accepted as `created`.
    wait_event_answers: list[tuple[int, dict[str, object]]] = []
    # What `GET /wait-events` reports.
    wait_events: list[dict[str, object]] = []
    requests: list[dict[str, object]] = []

    def do_GET(self) -> None:
        url = urlsplit(self.path)
        self._record(url)
        if url.path == "/api/v1/sdk":
            self._json(self.sdk_body)
            return
        if url.path == f"{OPERATIONS_PATH}/{OPERATION_ID}/wait":
            index = sum(1 for r in self.requests if r["path"] == url.path) - 1
            status = self.wait_statuses[min(index, len(self.wait_statuses) - 1)]
            if status == "running" and self.hold_waits:
                wait_ms = int(parse_qs(url.query).get("timeoutMs", ["30000"])[0])
                # Capped so a regression cannot hang the suite.
                time.sleep(min(wait_ms, 5000) / 1000)
            extra = self.wait_extra if status != "running" else {}
            self._json(operation_record(status, **extra))
            return
        if url.path == f"{OPERATIONS_PATH}/{OPERATION_ID}/events":
            self._json({"events": [{"kind": "created", "revision": 1}]})
            return
        if url.path == f"{OPERATIONS_PATH}/{OPERATION_ID}":
            self._json(operation_record("running"))
            return
        if url.path == OPERATIONS_PATH:
            self._json({"operations": [operation_record("running")]})
            return
        if url.path == WAIT_EVENTS_PATH:
            self._json({"events": self.wait_events})
            return
        self._json({"detail": "not found"}, status=404)

    def do_POST(self) -> None:
        url = urlsplit(self.path)
        self._record(url)
        if url.path == OPERATIONS_PATH:
            if self.start_refusal is not None:
                status, body = self.start_refusal
                self._json(body, status=status)
                return
            self._json({"disposition": "created", "operation": operation_record("running")}, 201)
            return
        if url.path in (
            f"{OPERATIONS_PATH}/{OPERATION_ID}/cancel",
            f"{OPERATIONS_PATH}/{OPERATION_ID}/resume",
        ):
            status = "cancelled" if url.path.endswith("/cancel") else "running"
            self._json(operation_record(status))
            return
        if url.path == f"{OPERATIONS_PATH}/{OPERATION_ID}/reconcile":
            body = self.requests[-1]["body"] or {}
            if body.get("outcome") == "performed":
                self._json(operation_record("succeeded", result=body.get("result")))
            else:
                self._json(operation_record("pending"))
            return
        if url.path == WAIT_EVENTS_PATH:
            if self.wait_event_answers:
                status, answer = self.wait_event_answers.pop(0)
                self._json(answer, status=status)
                return
            body = self.requests[-1]["body"] or {}
            held = {
                key: body[key] for key in ("eventId", "event", "correlation", "payload") if key in body
            }
            self._json({"disposition": "created", "event": {**held, "receivedAt": "t"}}, 201)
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


class FakeOperationsCase(SdkTestCase):
    """Runs :class:`FakeOperationsHandler` for each test and logs every
    request it saw to the test's log file. Holds no tests of its own."""

    def setUp(self) -> None:
        super().setUp()
        FakeOperationsHandler.sdk_body = {
            "version": "1.0",
            "taskId": "task-1",
            "capabilities": [],
            "contracts": CONTRACTS,
        }
        FakeOperationsHandler.start_refusal = None
        FakeOperationsHandler.wait_statuses = ["running"]
        FakeOperationsHandler.wait_extra = {}
        FakeOperationsHandler.hold_waits = True
        FakeOperationsHandler.wait_event_answers = []
        FakeOperationsHandler.wait_events = []
        FakeOperationsHandler.requests = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), FakeOperationsHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base_url = f"http://127.0.0.1:{self.server.server_port}/api/v1"

    def tearDown(self) -> None:
        self.log(json.dumps(FakeOperationsHandler.requests, indent=2, default=str))
        self.server.shutdown()
        self.thread.join(timeout=2)
        self.server.server_close()
        super().tearDown()

    def sdk(self, **options: object) -> TaskOrchestrationSDK:
        return TaskOrchestrationSDK(base_url=self.base_url, token="token", **options)

    def requests_to(self, method: str, path: str) -> list[dict[str, object]]:
        return [
            r for r in FakeOperationsHandler.requests if r["method"] == method and r["path"] == path
        ]

    def start(self, sdk: TaskOrchestrationSDK, kind: str = "session") -> dict[str, object]:
        return sdk.start_operation({"kind": kind, "key": "impl/M2", "role": "reviewer", "prompt": "p"})


class OperationsTests(FakeOperationsCase):
    # -- negotiation --------------------------------------------------------

    def test_start_is_refused_against_a_server_that_advertises_no_contracts(self) -> None:
        FakeOperationsHandler.sdk_body = {"version": "1.0", "taskId": "task-1", "capabilities": []}

        with self.assertRaises(UnsupportedContract) as refused:
            self.start(self.sdk())

        self.assertEqual(refused.exception.code, "unsupported_contract_version")
        self.assertEqual(refused.exception.supported, [])
        self.assertEqual(self.requests_to("POST", OPERATIONS_PATH), [])

    def test_negotiation_refuses_a_server_that_reads_only_another_version(self) -> None:
        FakeOperationsHandler.sdk_body["contracts"] = {
            **CONTRACTS,
            "operations": {**CONTRACTS["operations"], "versions": [2]},
        }

        with self.assertRaises(UnsupportedContract) as refused:
            self.sdk().negotiate_contracts()

        self.assertEqual(refused.exception.code, "unsupported_contract_version")
        self.assertEqual(refused.exception.supported, [2])

    def test_unsupported_kind_is_refused_before_anything_is_sent(self) -> None:
        with self.assertRaises(UnsupportedContract) as refused:
            self.start(self.sdk(), kind="workflow")

        self.assertEqual(refused.exception.code, "unsupported_operation_kind")
        self.assertEqual(refused.exception.supported, ["session"])
        self.assertEqual(self.requests_to("POST", OPERATIONS_PATH), [])

    def test_start_sends_the_contract_version_and_caches_negotiation(self) -> None:
        sdk = self.sdk()

        first = self.start(sdk)
        self.start(sdk)

        self.assertEqual(first["disposition"], "created")
        posts = self.requests_to("POST", OPERATIONS_PATH)
        self.assertEqual(len(posts), 2)
        for post in posts:
            self.assertEqual(
                post["body"],
                {"contractVersion": 1, "kind": "session", "key": "impl/M2", "role": "reviewer", "prompt": "p"},
            )
        self.assertEqual(len(self.requests_to("GET", "/api/v1/sdk")), 1)

    # -- typed errors -------------------------------------------------------

    def test_a_role_refusal_is_operation_rejected_not_a_scope_violation(self) -> None:
        FakeOperationsHandler.start_refusal = (
            403,
            {"error": "role_forbidden", "detail": "startOperation is limited to manager"},
        )

        with self.assertRaises(OperationRejected) as refused:
            self.start(self.sdk())

        self.assertNotIsInstance(refused.exception, SdkScopeViolation)
        self.assertEqual(refused.exception.code, "role_forbidden")
        self.assertEqual(refused.exception.status, 403)

    def test_a_plain_403_without_a_contract_code_stays_a_scope_violation(self) -> None:
        FakeOperationsHandler.start_refusal = (403, {"detail": "SDK token is scoped to a different task"})

        with self.assertRaises(SdkScopeViolation) as refused:
            self.start(self.sdk())

        self.assertNotIsInstance(refused.exception, OperationRejected)

    def test_a_key_conflict_is_operation_rejected_with_its_code(self) -> None:
        FakeOperationsHandler.start_refusal = (
            409,
            {"error": "operation_key_conflict", "detail": "key impl/M2 names different input"},
        )

        with self.assertRaises(OperationRejected) as refused:
            self.start(self.sdk())

        self.assertEqual(refused.exception.code, "operation_key_conflict")

    def test_429_refusals_are_discriminated_on_their_code(self) -> None:
        # The typed spend refusal keeps its richer type and its numbers ...
        FakeOperationsHandler.start_refusal = (
            429,
            {
                "error": "budget_exhausted",
                "detail": "a 'reviewer' session needs 40000 tokens",
                "unit": "tokens",
                "remaining": 60000,
                "reserved": 40000,
                "available": 20000,
                "required": 40000,
            },
        )
        sdk = self.sdk()
        with self.assertRaises(BudgetExhausted) as budget:
            self.start(sdk)
        self.assertNotIsInstance(budget.exception, OperationRejected)
        self.assertEqual(budget.exception.required, 40000)
        self.assertEqual(budget.exception.available, 20000)

        # ... while the per-task operation ceiling, also a 429, is an
        # OperationRejected and NOT a spend refusal: raising the budget would
        # not help it.
        FakeOperationsHandler.start_refusal = (
            429,
            {"error": "operation_limit_exceeded", "detail": "task-1 has 10000 operations"},
        )
        with self.assertRaises(OperationRejected) as limited:
            self.start(sdk)
        self.assertNotIsInstance(limited.exception, BudgetExhausted)
        self.assertEqual(limited.exception.code, "operation_limit_exceeded")

    # -- wait ---------------------------------------------------------------

    def test_wait_waits_across_server_timeouts_and_returns_the_result(self) -> None:
        FakeOperationsHandler.wait_statuses = ["running", "running", "succeeded"]
        FakeOperationsHandler.wait_extra = {"result": {"verdict": "clean"}}
        FakeOperationsHandler.hold_waits = False

        result = self.sdk(task_id="task-1").wait_operation(OPERATION_ID)

        self.assertEqual(result, {"verdict": "clean"})
        self.assertEqual(len(self.requests_to("GET", f"{OPERATIONS_PATH}/{OPERATION_ID}/wait")), 3)

    def test_wait_raises_for_a_settled_operation_that_supplies_no_result(self) -> None:
        FakeOperationsHandler.wait_extra = {
            "error": {"error": "placement_unsatisfied", "detail": "os.windows"}
        }
        for status in ("blocked", "deferred", "failed", "cancelled"):
            with self.subTest(status=status):
                FakeOperationsHandler.wait_statuses = [status]
                FakeOperationsHandler.requests = []
                with self.assertRaises(OperationNotSucceeded) as settled:
                    self.sdk(task_id="task-1").wait_operation(OPERATION_ID)
                self.assertEqual(settled.exception.operation["status"], status)
                self.assertEqual(
                    settled.exception.operation["error"]["error"], "placement_unsatisfied"
                )
                self.assertIn(status, str(settled.exception))

    def test_wait_times_out_with_the_unsettled_record(self) -> None:
        sdk = self.sdk(task_id="task-1", timeout=5.0)

        started = time.monotonic()
        with self.assertRaises(OperationWaitTimeout) as timed_out:
            sdk.wait_operation(OPERATION_ID, timeout=0.6)
        elapsed = time.monotonic() - started

        self.assertEqual(timed_out.exception.operation["status"], "running")
        # The deadline is honoured in both directions: not given up early, and
        # not overrun by more than a round trip.
        self.assertGreaterEqual(elapsed, 0.6)
        self.assertLess(elapsed, 1.5)
        waits = self.requests_to("GET", f"{OPERATIONS_PATH}/{OPERATION_ID}/wait")
        # The first wait asks the server to hold for the whole remaining time.
        self.assertGreaterEqual(int(waits[0]["query"]["timeoutMs"][0]), 500)

    def test_wait_does_not_busy_poll_under_a_short_socket_timeout(self) -> None:
        """Regression: a socket timeout <= 1 s left a ZERO server-side wait.

        The socket budget was ``timeout - 1 s``, floored at 0, so every wait
        asked for ``timeoutMs=0`` and the loop issued requests as fast as the
        server could answer them — hundreds within this test's one second.
        """
        sdk = self.sdk(task_id="task-1", timeout=1.0)

        with self.assertRaises(OperationWaitTimeout):
            sdk.wait_operation(OPERATION_ID, timeout=1.0)

        waits = self.requests_to("GET", f"{OPERATIONS_PATH}/{OPERATION_ID}/wait")
        requested = [int(w["query"]["timeoutMs"][0]) for w in waits]
        self.log(f"requested waits: {requested}")
        self.assertLessEqual(len(waits), 6, f"first requested timeoutMs: {requested[:5]}")
        # Half the socket timeout is left to the server, never zero.
        self.assertGreaterEqual(requested[0], 500)

    def test_wait_paces_a_server_that_answers_without_holding(self) -> None:
        FakeOperationsHandler.hold_waits = False
        sdk = self.sdk(task_id="task-1")

        with self.assertRaises(OperationWaitTimeout):
            sdk.wait_operation(OPERATION_ID, timeout=1.0)

        waits = self.requests_to("GET", f"{OPERATIONS_PATH}/{OPERATION_ID}/wait")
        self.assertLessEqual(len(waits), 7, len(waits))
        gaps = [later["at"] - earlier["at"] for earlier, later in zip(waits, waits[1:])]
        self.assertTrue(all(gap >= 0.15 for gap in gaps), gaps)

    # -- the rest of the surface ---------------------------------------------

    def test_lifecycle_and_read_calls_use_the_documented_routes(self) -> None:
        sdk = self.sdk(task_id="task-1")

        self.assertEqual(sdk.read_operation(OPERATION_ID)["id"], OPERATION_ID)
        self.assertEqual(len(sdk.list_operations(run_id="run 1", status="running")), 1)
        self.assertEqual(sdk.operation_events(OPERATION_ID)[0]["kind"], "created")
        self.assertEqual(sdk.cancel_operation(OPERATION_ID, '"rev-3"')["status"], "cancelled")
        self.assertEqual(sdk.resume_operation(OPERATION_ID)["status"], "running")

        listed = self.requests_to("GET", OPERATIONS_PATH)[0]
        self.assertEqual(listed["query"], {"runId": ["run 1"], "status": ["running"]})
        cancel = self.requests_to("POST", f"{OPERATIONS_PATH}/{OPERATION_ID}/cancel")[0]
        self.assertEqual(cancel["if_match"], '"rev-3"')
        resume = self.requests_to("POST", f"{OPERATIONS_PATH}/{OPERATION_ID}/resume")[0]
        self.assertEqual(resume["if_match"], "*")


def with_kinds(*kinds: str) -> dict[str, object]:
    """A `GET /sdk` body whose contracts advertise exactly ``kinds``."""
    return {
        "version": "1.0",
        "taskId": "task-1",
        "capabilities": [],
        "contracts": {
            **CONTRACTS,
            "operations": {
                "versions": [1],
                "kinds": list(kinds),
                "lifecycle": ["cancel", "resume", "reconcile"],
            },
        },
    }


def sha256_of(text: str) -> str:
    return "sha256:" + hashlib.sha256(text.encode("utf-8")).hexdigest()


class Gw2OperationsTests(FakeOperationsCase):
    """GW2: script-asset pinning, the new kinds, reconcile and wait events."""

    def setUp(self) -> None:
        super().setUp()
        self._assets = tempfile.TemporaryDirectory(prefix="agent-harbor-python-sdk-assets-")
        self.asset_root = Path(self._assets.name)

    def tearDown(self) -> None:
        self._assets.cleanup()
        super().tearDown()

    def posts_to_operations(self) -> list[dict[str, object]]:
        return self.requests_to("POST", OPERATIONS_PATH)

    # -- script-asset pinning ------------------------------------------------

    def test_a_path_asset_is_read_digested_and_sent_as_given(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("script")
        content = 'import json\nprint("héllo ✓")\n'
        (self.asset_root / "steps").mkdir()
        (self.asset_root / "steps" / "check.py").write_text(content, encoding="utf-8")

        self.sdk().start_operation(
            {"kind": "script", "key": "lint", "asset": "steps/check.py", "idempotent": True},
            asset_root=self.asset_root,
        )

        [post] = self.posts_to_operations()
        self.assertEqual(
            post["body"],
            {
                "contractVersion": 1,
                "kind": "script",
                "key": "lint",
                "idempotent": True,
                "asset": {
                    "path": "steps/check.py",
                    "digest": sha256_of(content),
                    "interpreter": "python",
                    "content": content,
                },
            },
        )

    def test_an_explicit_interpreter_is_honoured_and_not_sent_at_the_top_level(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("script")
        (self.asset_root / "run.sh").write_text("echo ok\n", encoding="utf-8")

        self.sdk().start_operation(
            {"kind": "script", "key": "k", "asset": "run.sh", "interpreter": "sh"},
            asset_root=str(self.asset_root),
        )

        body = self.posts_to_operations()[0]["body"]
        self.assertNotIn("interpreter", body)
        self.assertEqual(body["asset"]["interpreter"], "sh")
        self.assertEqual(body["asset"]["path"], "run.sh")

    def test_an_unknown_extension_is_refused_before_any_request(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("script")
        (self.asset_root / "notes.txt").write_text("x", encoding="utf-8")

        with self.assertRaises(ValueError) as refused:
            self.sdk().start_operation(
                {"kind": "script", "key": "k", "asset": "notes.txt"}, asset_root=self.asset_root
            )

        self.assertIn("notes.txt", str(refused.exception))
        self.assertEqual(FakeOperationsHandler.requests, [])

    def test_an_unreadable_or_non_utf8_asset_is_refused(self) -> None:
        with self.assertRaises(ValueError) as missing:
            pin_script_asset("missing/run.py", asset_root=self.asset_root)
        self.assertIn("missing/run.py", str(missing.exception))

        (self.asset_root / "bad.py").write_bytes(b"p\xff\xfe\n")
        with self.assertRaises(ValueError) as invalid:
            pin_script_asset("bad.py", asset_root=self.asset_root)
        self.assertIn("UTF-8", str(invalid.exception))

        with self.assertRaises(ValueError):
            pin_script_asset("run.py", asset_root=self.asset_root, interpreter="perl")

    def test_pin_script_asset_never_reads_outside_the_asset_root(self) -> None:
        outside = Path(tempfile.mkdtemp(prefix="agent-harbor-python-sdk-outside-"))
        self.addCleanup(shutil.rmtree, outside, True)
        (outside / "secret.py").write_text('print("secret")\n', encoding="utf-8")
        (self.asset_root / "links").mkdir()
        # A symlink inside the root whose target is outside, a symlinked
        # directory leading out, a `..` path and an absolute path: all
        # refused, none read.
        (self.asset_root / "links" / "escape.py").symlink_to(outside / "secret.py")
        (self.asset_root / "links" / "out").symlink_to(outside, target_is_directory=True)
        for path in ("links/escape.py", "links/out/secret.py", f"../{outside.name}/secret.py", str(outside / "secret.py")):
            with self.subTest(path=path):
                with self.assertRaises(ScriptAssetError) as refused:
                    pin_script_asset(path, asset_root=self.asset_root)
                self.assertEqual(refused.exception.reason, "outside_root")
        with self.assertRaises(ScriptAssetError) as missing:
            read_script_asset("links/missing.py", asset_root=self.asset_root)
        self.assertEqual(missing.exception.reason, "unreadable")
        # A symlink that stays inside the root is followed.
        (self.asset_root / "inside.py").write_text('print("in")\n', encoding="utf-8")
        (self.asset_root / "links" / "alias.py").symlink_to(self.asset_root / "inside.py")
        self.assertEqual(pin_script_asset("links/alias.py", asset_root=self.asset_root)["content"], 'print("in")\n')

    def test_an_inline_asset_passes_through_untouched(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("script")
        asset = {"path": "a.js", "digest": sha256_of("1"), "interpreter": "node", "content": "1"}

        self.sdk().start_operation({"kind": "script", "key": "k", "asset": asset})

        self.assertEqual(self.posts_to_operations()[0]["body"]["asset"], asset)

    def test_interpreter_inference_matches_the_contract(self) -> None:
        paths = ["a.mjs", "a.js", "a.cjs", "a.py", "a.sh", "a.bash", "a.txt", "Makefile"]
        self.assertEqual(
            [infer_script_interpreter(path) for path in paths],
            ["node", "node", "node", "python", "bash", "bash", None, None],
        )

    # -- negotiation of the new kinds ---------------------------------------

    def test_each_gw2_kind_is_sent_only_when_advertised(self) -> None:
        requests = {
            "workflow": {"kind": "workflow", "key": "k", "command": "release-notes", "args": ["--since", "v1"]},
            "integration": {"kind": "integration", "key": "k", "action": "notify-n8n", "input": {"ok": True}},
            "wait": {
                "kind": "wait",
                "key": "k",
                "until": {"on": "event", "event": "deploy", "correlation": "c-1"},
                "timeoutSeconds": 60,
            },
        }
        for kind, request in requests.items():
            with self.subTest(kind=kind):
                FakeOperationsHandler.requests = []
                FakeOperationsHandler.sdk_body = with_kinds("session")
                with self.assertRaises(UnsupportedContract) as refused:
                    self.sdk().start_operation(request)
                self.assertEqual(refused.exception.code, "unsupported_operation_kind")
                self.assertEqual(self.posts_to_operations(), [])

                FakeOperationsHandler.sdk_body = with_kinds("session", kind)
                self.sdk().start_operation(request)
                self.assertEqual(
                    self.posts_to_operations()[0]["body"], {"contractVersion": 1, **request}
                )

    # -- reconcile -------------------------------------------------------------

    def test_reconcile_sends_if_match_and_the_decision(self) -> None:
        sdk = self.sdk(task_id="task-1")

        performed = sdk.reconcile_operation(
            OPERATION_ID, "performed", result={"sent": True}, etag='"rev-4"'
        )
        pending = sdk.reconcile_operation(OPERATION_ID, "notPerformed")

        self.assertEqual(performed["status"], "succeeded")
        self.assertEqual(performed["result"], {"sent": True})
        self.assertEqual(pending["status"], "pending")
        first, second = self.requests_to("POST", f"{OPERATIONS_PATH}/{OPERATION_ID}/reconcile")
        self.assertEqual(first["if_match"], '"rev-4"')
        self.assertEqual(first["body"], {"outcome": "performed", "result": {"sent": True}})
        self.assertEqual(second["if_match"], "*")
        self.assertEqual(second["body"], {"outcome": "notPerformed"})

    def test_reconcile_refuses_a_bad_outcome_before_any_request(self) -> None:
        sdk = self.sdk(task_id="task-1")
        for outcome in ("performd", "not_performed", ""):
            with self.subTest(outcome=outcome), self.assertRaises(ValueError):
                sdk.reconcile_operation(OPERATION_ID, outcome)
        with self.assertRaises(ValueError):
            sdk.reconcile_operation(OPERATION_ID, "notPerformed", result={"x": 1})
        self.assertEqual(FakeOperationsHandler.requests, [])

    # -- wait events -----------------------------------------------------------

    def test_deliver_wait_event_sends_the_contract_version_after_negotiating(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("wait")

        delivered = self.sdk().deliver_wait_event(
            "deploy", "evt-1", {"sha": "abc"}, correlation="c-1"
        )

        self.assertEqual(delivered["disposition"], "created")
        self.assertEqual(delivered["event"]["eventId"], "evt-1")
        self.assertEqual(FakeOperationsHandler.requests[0]["path"], "/api/v1/sdk")
        [post] = self.requests_to("POST", WAIT_EVENTS_PATH)
        self.assertEqual(
            post["body"],
            {
                "contractVersion": 1,
                "event": "deploy",
                "eventId": "evt-1",
                "correlation": "c-1",
                "payload": {"sha": "abc"},
            },
        )

    def test_deliver_wait_event_without_payload_or_correlation(self) -> None:
        self.sdk().deliver_wait_event("deploy", "evt-1")

        [post] = self.requests_to("POST", WAIT_EVENTS_PATH)
        self.assertEqual(
            post["body"], {"contractVersion": 1, "event": "deploy", "eventId": "evt-1", "payload": None}
        )

    def test_deliver_wait_event_is_refused_without_the_contract(self) -> None:
        FakeOperationsHandler.sdk_body = {"version": "1.0", "taskId": "task-1", "capabilities": []}

        with self.assertRaises(UnsupportedContract):
            self.sdk().deliver_wait_event("deploy", "evt-1")

        self.assertEqual(self.requests_to("POST", WAIT_EVENTS_PATH), [])

    def test_a_full_buffer_and_an_event_id_conflict_are_typed(self) -> None:
        FakeOperationsHandler.wait_event_answers = [
            (429, {"error": "event_buffer_full", "detail": "task-1 buffers at most 256 events"}),
            (
                409,
                {
                    "error": "operation_key_conflict",
                    "detail": "evt-1 was delivered with other content",
                    "field": "eventId",
                },
            ),
        ]
        sdk = self.sdk()

        with self.assertRaises(OperationRejected) as full:
            sdk.deliver_wait_event("deploy", "evt-1")
        self.assertNotIsInstance(full.exception, BudgetExhausted)
        self.assertEqual(full.exception.code, "event_buffer_full")
        self.assertEqual(full.exception.status, 429)

        with self.assertRaises(OperationRejected) as conflict:
            sdk.deliver_wait_event("deploy", "evt-1")
        self.assertEqual(conflict.exception.code, "operation_key_conflict")
        self.assertEqual(conflict.exception.detail["field"], "eventId")

    def test_list_wait_events_parses_buffered_and_consumed_events(self) -> None:
        held = {"eventId": "evt-1", "event": "deploy", "payload": {"sha": "abc"}, "receivedAt": "t"}
        consumed = {**held, "eventId": "evt-2", "consumedBy": OPERATION_ID, "consumedAt": "t2"}
        FakeOperationsHandler.wait_events = [held, consumed]

        events = self.sdk(task_id="task-1").list_wait_events()

        self.assertEqual(events, [held, consumed])

    # -- error codes -----------------------------------------------------------

    def test_contract_error_codes_follow_the_contract_order(self) -> None:
        self.assertEqual(len(CONTRACT_ERROR_CODES), 28)
        self.assertEqual(len(set(CONTRACT_ERROR_CODES)), 28)
        self.assertEqual(
            CONTRACT_ERROR_CODES[-7:],
            (
                "effect_ambiguous",
                "wait_timed_out",
                "event_buffer_full",
                "not_registered",
                "run_not_found",
                "condition_unknown",
                "completion_gate_unmet",
            ),
        )

    def test_the_gw2_codes_are_recognised_as_contract_errors(self) -> None:
        FakeOperationsHandler.sdk_body = with_kinds("workflow")
        sdk = self.sdk()
        for code, status in (
            ("effect_ambiguous", 409),
            ("wait_timed_out", 408),
            ("not_registered", 400),
        ):
            with self.subTest(code=code):
                FakeOperationsHandler.start_refusal = (status, {"error": code, "detail": "d"})
                with self.assertRaises(OperationRejected) as refused:
                    sdk.start_operation({"kind": "workflow", "key": "k", "command": "x"})
                self.assertEqual(refused.exception.code, code)
                self.assertEqual(refused.exception.status, status)

    def test_wait_raises_for_an_effect_ambiguous_block(self) -> None:
        FakeOperationsHandler.wait_statuses = ["blocked"]
        FakeOperationsHandler.wait_extra = {
            "error": {"error": "effect_ambiguous", "detail": "response never came"},
            "pinned": {"name": "notify-n8n", "digest": "sha256:01", "idempotent": False},
        }

        with self.assertRaises(OperationNotSucceeded) as settled:
            self.sdk(task_id="task-1").wait_operation(OPERATION_ID)

        self.assertEqual(settled.exception.operation["error"]["error"], "effect_ambiguous")
        self.assertEqual(settled.exception.operation["pinned"]["name"], "notify-n8n")


if __name__ == "__main__":
    unittest.main()
