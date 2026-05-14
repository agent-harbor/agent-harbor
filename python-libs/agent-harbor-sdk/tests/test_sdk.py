# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from agent_harbor import LoopStateConflict, SdkScopeViolation, TaskOrchestrationSDK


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
            self._json({"id": "session-1", "role": body["role"], "status": "running"})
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

    def test_typed_errors(self) -> None:
        sdk = TaskOrchestrationSDK(base_url=self.base_url, token="token", task_id="task-1")

        with self.assertRaises(LoopStateConflict):
            sdk.write_loop_state({"iteration": 2}, '"stale"')

        with self.assertRaises(SdkScopeViolation):
            sdk.request("/tasks")


if __name__ == "__main__":
    unittest.main()
