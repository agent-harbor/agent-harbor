#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""`scripts/pin_staging_check.py` against a local stub hub.

Mocks: the hub is a stub (`http.server` on loopback). The script exists to
ask a *staging* hub how it answers, and a test cannot depend on one; the stub
plays the two hubs the script must tell apart: one that predates record
numbers (items deny unknown fields, so `seq` is a `400` without `code`, or,
as production hub hff13 answers, a `422` with a plain-text body) and
acknowledges a replayed or gapped observation batch, and one that answers
otherwise (takes `seq`, refuses a replay `409`). It checks the wire shapes
the script sends against the member names of the contract types
(`LlmProxyUsageItem`, `AccountLimitObservationsBatch`,
`AccountLimitObservationUpload`), so a drift in the script's payloads fails
here and not first on staging.

What is checked:
  - against the older hub every row is OK and the exit status is 0, in both
    forms of its refusal of `seq`;
  - against the other hub rows (a) and (c) are NO and the exit status is 1,
    and a `400` for `seq` that carries a `code` is NO for (a);
  - the token travels only as `Authorization: Bearer <token>` and never
    appears in the script's output, its errors, or the URL;
  - every id the script makes up starts `pinchk-` (observation ids are
    ULIDs), and the replay of (c) repeats the observation ids and
    `local_seq` exactly, while (d) has a gap and stays above (c)'s numbers;
  - a token file that is not mode 0600, missing or empty is refused with exit
    status 2 and a message that holds none of the file's content;
  - the hub's version is printed when `/api/v1/version` answers.
"""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "pin_staging_check.py"
sys.path.insert(0, str(SCRIPT.parent))

import pin_staging_check  # noqa: E402

TOKEN = "ahps_pinchk-secret-0123456789abcdef"

# Member names of the contract types (crates/ah-rest-api-contract).
USAGE_ITEM_KEYS = {"capture_session_id", "ah_session_id", "device_id", "token_sha256", "record", "seq"}
USAGE_ITEM_REQUIRED = USAGE_ITEM_KEYS - {"record", "seq"}
RECORD_REQUIRED = {"requestId", "role", "model", "estimated", "source", "startedAtMs", "completedAtMs", "timestamp"}
BATCH_KEYS = {"sent_at_ms", "observations", "refreshed", "facts", "roster", "device_status", "bindings"}
OBSERVATION_REQUIRED = {
    "observation_id",
    "local_seq",
    "account_id",
    "agent",
    "limit_provider",
    "window_kind",
    "status",
    "observed_at_raw_ms",
    "reset_basis",
    "source",
}


class StubHub:
    """A loopback hub; `takes_seq` and `refuses_replay` pick which hub it plays."""

    def __init__(
        self, takes_seq: bool, refuses_replay: bool, seq_code: str | None = None, seq_as_text_422: bool = False
    ):
        self.takes_seq = takes_seq
        self.seq_code = seq_code
        # hff13's form (observed on staging, 2026-12-05): axum's `Json`
        # extractor answers `422` with a plain-text body.
        self.seq_as_text_422 = seq_as_text_422
        self.refuses_replay = refuses_replay
        self.requests: list[tuple[str, str, dict, object]] = []
        self.stored: dict[int, str] = {}
        stub = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):  # keep the test output quiet
                pass

            def answer(self, status: int, body: object) -> None:
                text = isinstance(body, str)
                raw = body.encode() if text else json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "text/plain; charset=utf-8" if text else "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                stub.requests.append(("GET", self.path, dict(self.headers), None))
                if self.path == "/api/v1/version":
                    self.answer(200, {"version": "0.1.0-dev+abc1234", "build_info": {"git_sha": "abc1234"}})
                else:
                    self.answer(404, {"status": 404, "title": "Not Found"})

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length))
                stub.requests.append(("POST", self.path, dict(self.headers), body))
                if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                    return self.answer(401, {"status": 401, "title": "Unauthorized"})
                if self.path == pin_staging_check.USAGE_PATH:
                    return self.answer(*stub.usage(body))
                if self.path == pin_staging_check.OBSERVATIONS_PATH:
                    return self.answer(*stub.observations(body))
                self.answer(404, {"status": 404, "title": "Not Found"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def bad_request(self, detail: str, code: str | None = None):
        body = {"type": "about:blank", "title": "Bad Request", "status": 400, "detail": detail}
        if code:
            body["code"] = code
        return 400, body

    def usage(self, body: dict):
        for item in body["items"]:
            unknown = set(item) - (USAGE_ITEM_KEYS if self.takes_seq else USAGE_ITEM_KEYS - {"seq"})
            if unknown:
                # The older hub's serde `deny_unknown_fields`: no `code`.
                if self.seq_as_text_422:
                    field = sorted(unknown)[0]
                    return 422, f"Failed to deserialize the JSON body into the target type: items[0].{field}: unknown field `{field}`"
                return self.bad_request(f"unknown field `{sorted(unknown)[0]}`", code=self.seq_code)
            if not USAGE_ITEM_REQUIRED <= set(item) or not RECORD_REQUIRED <= set(item["record"]):
                return self.bad_request("missing field", code="llm_usage_item_invalid")
        return 200, {"accepted": len(body["items"])}

    def observations(self, body: dict):
        if set(body) - BATCH_KEYS or any(not OBSERVATION_REQUIRED <= set(o) for o in body["observations"]):
            return self.bad_request("malformed batch")
        for observation in body["observations"]:
            held = self.stored.get(observation["local_seq"])
            replay = held == observation["observation_id"]
            if held is not None and (not replay or self.refuses_replay):
                return 409, {"reason": "local_seq_conflict", "resume_after_seq": max(self.stored)}
        for observation in body["observations"]:
            self.stored[observation["local_seq"]] = observation["observation_id"]
        top = max(o["local_seq"] for o in body["observations"])
        return 200, {"acked_through_seq": top, "clock_skew_ms": 0}


def token_file(directory: str, mode: int = 0o600, content: str = TOKEN + "\n") -> str:
    path = os.path.join(directory, "token")
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(content)
    os.chmod(path, mode)
    return path


class PinStagingCheckTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def hub(
        self, takes_seq: bool, refuses_replay: bool, seq_code: str | None = None, seq_as_text_422: bool = False
    ) -> StubHub:
        hub = StubHub(takes_seq, refuses_replay, seq_code, seq_as_text_422)
        self.addCleanup(hub.close)
        return hub

    def run_script(self, hub_url: str, path: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--hub", hub_url, "--token-file", path],
            capture_output=True,
            text=True,
            timeout=60,
        )

    def rows(self, stdout: str) -> dict[str, str]:
        """Check label prefix ('(a)' …) -> the row's OK cell."""
        rows = {}
        for line in stdout.splitlines():
            cells = [cell.strip() for cell in line.strip("|").split("|")]
            if cells and cells[0][:3] in {"(a)", "(b)", "(c)", "(d)"}:
                rows[cells[0][:3]] = cells[-1]
        return rows

    def test_an_older_hub_passes_every_check(self):
        hub = self.hub(takes_seq=False, refuses_replay=False)
        result = self.run_script(hub.url, token_file(self.tmp.name))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.rows(result.stdout), {"(a)": "yes", "(b)": "yes", "(c)": "yes", "(d)": "yes"})
        # (a) shows the status and the member names, not the body's text.
        self.assertIn("400 keys=detail,status,title,type", result.stdout)
        self.assertNotIn("unknown field", result.stdout)
        self.assertIn("hub version: 0.1.0-dev+abc1234 (git abc1234) [/api/v1/version]", result.stdout)

    def test_an_older_hub_answering_a_plain_text_422_passes_every_check(self):
        hub = self.hub(takes_seq=False, refuses_replay=False, seq_as_text_422=True)
        result = self.run_script(hub.url, token_file(self.tmp.name))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.rows(result.stdout), {"(a)": "yes", "(b)": "yes", "(c)": "yes", "(d)": "yes"})
        self.assertIn("422 keys=-", result.stdout)
        self.assertNotIn("unknown field", result.stdout)

    def test_a_hub_that_takes_seq_and_refuses_a_replay_fails_a_and_c(self):
        hub = self.hub(takes_seq=True, refuses_replay=True)
        result = self.run_script(hub.url, token_file(self.tmp.name))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(self.rows(result.stdout), {"(a)": "NO", "(b)": "yes", "(c)": "NO", "(d)": "yes"})
        self.assertIn("replay 409", result.stdout)

    def test_a_400_for_seq_that_carries_a_code_fails_a(self):
        hub = self.hub(takes_seq=False, refuses_replay=False, seq_code="llm_usage_item_invalid")
        result = self.run_script(hub.url, token_file(self.tmp.name))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(self.rows(result.stdout)["(a)"], "NO")
        self.assertIn("code=llm_usage_item_invalid", result.stdout)

    def test_the_token_is_only_the_authorization_header(self):
        hub = self.hub(takes_seq=False, refuses_replay=False)
        result = self.run_script(hub.url, token_file(self.tmp.name))
        self.assertNotIn(TOKEN, result.stdout + result.stderr)
        posts = [request for request in hub.requests if request[0] == "POST"]
        self.assertEqual(len(posts), 5, "a, b, c twice, d")
        for _, path, headers, body in posts:
            self.assertEqual(headers.get("Authorization"), f"Bearer {TOKEN}")
            others = {name: value for name, value in headers.items() if name.lower() != "authorization"}
            self.assertNotIn(TOKEN, json.dumps(others), "the token is in no other header")
            self.assertNotIn(TOKEN, path)
            self.assertNotIn(TOKEN, json.dumps(body))
        # The unauthenticated version probe carries no token either.
        for method, _, headers, _ in hub.requests:
            if method == "GET":
                self.assertNotIn(TOKEN, json.dumps(headers))
        self.assertNotIn(TOKEN, repr(pin_staging_check.Hub(hub.url, TOKEN)))

    def test_ids_are_synthetic_and_the_replay_is_exact(self):
        hub = self.hub(takes_seq=False, refuses_replay=False)
        self.run_script(hub.url, token_file(self.tmp.name))
        posts = [body for method, _, _, body in hub.requests if method == "POST"]
        usage_with_seq, usage_without_seq, first, replay, gapped = posts
        for item in usage_with_seq["items"] + usage_without_seq["items"]:
            for key in ("capture_session_id", "ah_session_id", "device_id"):
                self.assertTrue(item[key].startswith("pinchk-"), item[key])
            self.assertTrue(item["record"]["requestId"].startswith("pinchk-"))
        self.assertEqual(usage_with_seq["items"][0]["seq"], 1)
        self.assertNotIn("seq", usage_without_seq["items"][0])
        self.assertEqual(replay, first, "the replay repeats observation ids and local_seq")
        for observation in first["observations"] + gapped["observations"]:
            self.assertTrue(observation["account_id"].startswith("claude:pinchk-"))
            self.assertRegex(observation["observation_id"], r"^[0-7][0-9A-HJKMNP-TV-Z]{25}$")
        seqs = [o["local_seq"] for o in first["observations"]]
        gapped_seqs = [o["local_seq"] for o in gapped["observations"]]
        self.assertEqual([s - seqs[0] for s in seqs], [0, 1])
        self.assertGreater(gapped_seqs[0], seqs[-1])
        self.assertEqual([s - gapped_seqs[0] for s in gapped_seqs], [0, 2, 3])

    def test_an_unusable_token_file_is_refused_without_its_content(self):
        cases = {
            "group readable": dict(mode=0o640),
            "world readable": dict(mode=0o644),
            "empty": dict(content="\n"),
            "two tokens": dict(content=TOKEN + " other\n"),
        }
        for name, case in cases.items():
            with self.subTest(name), tempfile.TemporaryDirectory() as directory:
                path = token_file(directory, **case)
                result = self.run_script("http://127.0.0.1:9", path)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(path, result.stderr)
                self.assertNotIn(TOKEN, result.stdout + result.stderr)
        result = self.run_script("http://127.0.0.1:9", os.path.join(self.tmp.name, "absent"))
        self.assertEqual(result.returncode, 2)

    def test_run_reports_into_the_given_stream(self):
        hub = self.hub(takes_seq=False, refuses_replay=False)
        out = io.StringIO()
        self.assertEqual(pin_staging_check.run(hub.url, TOKEN, out=out), 0)
        self.assertIn("| check", out.getvalue())


if __name__ == "__main__":
    unittest.main()
