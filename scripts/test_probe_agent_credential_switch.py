# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Unit tests for the pure parts of `probe_agent_credential_switch.py`: the
classification of a measured run, retry-versus-side-request detection, the
pinned-version parsing and coverage gate, and the rendering of version ranges.

The measurement itself runs real agents and is exercised by
`just probe-agent-credential-switch`; these tests need no agent, network or
namespace.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import probe_agent_credential_switch as probe  # noqa: E402


def attempt(index: int, account: str | None, status: int, *, kind: str = "inference", key: str = "k", note: str = "") -> probe.Attempt:
    return probe.Attempt(
        index=index,
        elapsed=float(index),
        host="api.example.invalid",
        method="POST",
        path="/v1/messages",
        kind=kind,
        account=account,
        status=status,
        note=note,
        header_digest={"user-agent": "same", "x-session": f"s-{account}"},
        body_key=key,
    )


class ClassifyTests(unittest.TestCase):
    def test_no_model_request(self) -> None:
        self.assertEqual(probe.classify([], None)["outcome"], "no-model-request")

    def test_switch_on_first_retry_reports_changed_headers(self) -> None:
        attempts = [attempt(1, "A", 529, note="held; switch; fault"), attempt(2, "B", 200)]
        result = probe.classify(attempts, 1)
        self.assertEqual(result["outcome"], "switched-on-first-retry")
        self.assertEqual(result["switched_after_retries"], 1)
        self.assertEqual(result["headers_changed_on_switch"], ["x-session"])

    def test_switch_on_later_retry(self) -> None:
        attempts = [attempt(1, "A", 529), attempt(2, "A", 529), attempt(3, "B", 200)]
        result = probe.classify(attempts, 1)
        self.assertEqual(result["outcome"], "switched-on-later-retry")
        self.assertEqual(result["switched_after_retries"], 2)

    def test_kept_old_credential(self) -> None:
        attempts = [attempt(1, "A", 503), attempt(2, "A", 503), attempt(3, "A", 200)]
        self.assertEqual(probe.classify(attempts, 1)["outcome"], "kept-old-credential")

    def test_no_retry(self) -> None:
        self.assertEqual(probe.classify([attempt(1, "A", 401)], 1)["outcome"], "no-retry")

    def test_side_requests_are_not_retries(self) -> None:
        # A parallel title request with account B must not count as the
        # retry having switched.
        attempts = [
            attempt(1, "A", 503, key="turn"),
            attempt(2, "B", 200, key="title"),
            attempt(3, "A", 200, key="turn"),
        ]
        result = probe.classify(attempts, 1)
        self.assertEqual(result["outcome"], "kept-old-credential")
        self.assertEqual(result["retry_accounts"], ["A"])
        self.assertEqual(result["side_request_accounts"], ["B"])

    def test_next_turn_has_a_new_key(self) -> None:
        # With no fault, the next turn (more messages, new key) is what counts.
        attempts = [attempt(1, "A", 200, key="turn-1"), attempt(2, "B", 200, key="turn-2")]
        self.assertEqual(probe.classify(attempts, 1)["outcome"], "switched-on-first-retry")


class RequestShapeTests(unittest.TestCase):
    def test_body_key_ignores_the_system_prompt(self) -> None:
        # Claude Code signs each body in its system prompt (`cch=`).
        first = {"model": "m", "system": "cch=1", "messages": [{"role": "user", "content": "Say hi."}]}
        retry = dict(first, system="cch=2")
        other = dict(first, messages=[{"role": "user", "content": "Say hi."}, {"role": "user", "content": "x"}])
        key = probe.body_key(json.dumps(first).encode())[1]
        self.assertEqual(key, probe.body_key(json.dumps(retry).encode())[1])
        self.assertNotEqual(key, probe.body_key(json.dumps(other).encode())[1])

    def test_side_requests_are_recognised(self) -> None:
        def request(text: str) -> probe.Request:
            body = json.dumps({"messages": [{"role": "system", "content": text}]}).encode()
            return probe.Request("h", "POST", "/", "/", {}, {}, body)

        self.assertTrue(probe.is_side_request(request("You are a title generator. You output ONLY a thread title.")))
        self.assertTrue(probe.is_side_request(request("You are tasked with generating the session title.")))
        self.assertTrue(probe.is_side_request(request("Generate a concise, single-line task title of at most 36 characters")))
        self.assertFalse(probe.is_side_request(request("You are an interactive CLI agent.")))

    def test_token_registry_labels(self) -> None:
        registry = probe.TokenRegistry()
        a, b = probe.make_account("A"), probe.make_account("B")
        registry.register(a)
        registry.register(b)
        self.assertEqual(registry.label_of_text(f"Bearer {a.access_token}"), "A")
        self.assertEqual(registry.label_of_text(f"{a.refresh_token} {b.refresh_token}"), "mixed")
        self.assertIsNone(registry.label_of_text("Bearer something-else"))
        minted = registry.mint("B", "access")
        self.assertEqual(registry.label_of_text(minted), "B")

    def test_redact_removes_every_fake_secret(self) -> None:
        registry = probe.TokenRegistry()
        account = probe.make_account("A")
        registry.register(account)
        text = probe.redact(f"token={account.access_token} refresh={account.refresh_token}", registry)
        self.assertNotIn(account.access_token, text)
        self.assertNotIn(account.refresh_token, text)

    def test_records_carry_no_address_shaped_identity(self) -> None:
        # A switch report quotes the agent's screen ("Signed in as <e-mail>");
        # the durable record names the account instead of the address.
        registry = probe.TokenRegistry()
        account = probe.make_account("B")
        registry.register(account)
        screen = f"Signed in as {account.email}"
        self.assertEqual(probe.redact(screen, registry), "Signed in as <account B e-mail>")
        record = probe.compact_record(
            {
                "agent": "grok",
                "version": "1.0.46",
                "method": "ui-login",
                "date": "2026-10-26",
                "switch": {"report": screen, "error": f"login failed for {account.email}"},
            },
            "401",
        )
        self.assertNotIn("@", record["switch_report"] + record["switch_error"])

    def test_fault_bodies_are_provider_shaped(self) -> None:
        overloaded = json.loads(probe.fault_exchange("claude", 529).body)
        self.assertEqual(overloaded["error"]["type"], "overloaded_error")
        expired = json.loads(probe.fault_exchange("claude", 401).body)
        self.assertEqual(expired["error"]["type"], "authentication_error")
        google = json.loads(probe.fault_exchange("agy", 503).body)
        self.assertEqual(google["error"]["status"], "UNAVAILABLE")
        self.assertNotIn("retry-after", probe.fault_exchange("codex", 503).headers)


class VersionTests(unittest.TestCase):
    NIX = '''{
  claude-code-default = "2.1.2";
  claude-code = [
    "2.1.1"
    "2.1.2"
    "2.1.3"
  ];
  codex = [ "0.1.0" ];
}'''

    def test_pinned_and_default_versions(self) -> None:
        self.assertEqual(probe.pinned_versions("claude-code", self.NIX), ["2.1.1", "2.1.2", "2.1.3"])
        self.assertEqual(probe.default_version("claude-code", self.NIX), "2.1.2")
        self.assertEqual(probe.pinned_versions("gemini", self.NIX), [])

    def test_version_ranges_group_identical_rows(self) -> None:
        rows = {"1": ("x",), "2": ("x",), "3": ("y",), "5": ("y",)}
        # "4" was not measured, so no range spans it.
        self.assertEqual(
            probe.version_ranges(["1", "2", "3", "4", "5"], rows),
            [("1", "2", ("x",)), ("3", "3", ("y",)), ("5", "5", ("y",))],
        )

    def test_natural_order_of_agent_tags(self) -> None:
        tags = ["1.0.10", "0.2.82", "1.0.9", "0.0.1790820109-g3273db", "0.0.1785701947-g840756"]
        self.assertEqual(
            sorted(tags, key=probe.natural_key),
            ["0.0.1785701947-g840756", "0.0.1790820109-g3273db", "0.2.82", "1.0.9", "1.0.10"],
        )

    def test_coverage_gate_names_the_missing_measurements(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory)
            record = {"agent": "codex", "version": "0.1.0", "method": "native-file", "fault": "retryable"}
            probe.store_records(results / "codex.jsonl", [record])
            missing = probe.missing_records(results, {"codex": ["0.1.0", "0.2.0"]})
            self.assertEqual(missing["codex"]["0.1.0"], ["401", "next-turn"])
            self.assertEqual(missing["codex"]["0.2.0"], ["retryable", "401", "next-turn"])
            for fault in ("401", "next-turn"):
                probe.store_records(results / "codex.jsonl", [dict(record, fault=fault)])
            self.assertNotIn("0.1.0", probe.missing_records(results, {"codex": ["0.1.0"]}).get("codex", {}))

    def test_store_records_replaces_by_key(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "grok.jsonl"
            base = {"agent": "grok", "version": "1", "method": "native-file", "fault": "401"}
            probe.store_records(path, [dict(base, outcome="old")])
            probe.store_records(path, [dict(base, outcome="new")])
            records = probe.load_records(path)
            self.assertEqual([r["outcome"] for r in records], ["new"])

    def test_cells_name_side_effects_and_failed_turns(self) -> None:
        record = {
            "fault": "retryable",
            "outcome": "kept-old-credential",
            "retry_accounts": ["A", "A"],
            "turn_completed": True,
            "side_effects": ["revocation auth.openai.com/oauth/revoke (A)"],
        }
        self.assertEqual(probe.cell(record), "kept A (2 retries) (revoked a login)")
        self.assertEqual(
            probe.cell(dict(record, side_effects=[], turn_completed=False)), "kept A (2 retries), turn failed"
        )
        self.assertEqual(probe.cell({"fault": "next-turn", "outcome": "switched-on-first-retry"}), "B")
        self.assertTrue(probe.cell({"fault": "401", "switch_error": "RuntimeError: x"}).startswith("switch failed"))

    def test_sessions_per_method(self) -> None:
        self.assertEqual(probe.session_for(probe.PROFILES["codex"], "programmatic", "retryable"), "app-server")
        self.assertEqual(probe.session_for(probe.PROFILES["claude"], "programmatic", "401"), "sdk")
        self.assertEqual(probe.session_for(probe.PROFILES["grok"], "native-file", "next-turn"), "interactive")
        self.assertEqual(probe.session_for(probe.PROFILES["grok"], "native-file", "retryable"), "headless")


class IsolationTests(unittest.TestCase):
    def test_netns_command_maps_back_to_the_caller(self) -> None:
        command = probe.netns_command(["python3", "x.py"])
        self.assertEqual(command[:3], ["unshare", "-rnm", "--"])
        script = command[-1]
        self.assertIn("ip link set lo up", script)
        self.assertIn("--map-user=", script)
        self.assertIn("mount -t tmpfs", script)

    def test_scrubbed_env_drops_credentials_and_proxies(self) -> None:
        saved = dict(probe.os.environ)
        try:
            probe.os.environ.update(
                {
                    "ANTHROPIC_API_KEY": "x",
                    "HTTPS_PROXY": "http://x",
                    "CODEX_HOME": "/x",
                    "CLAUDECODE": "1",
                    "DISABLE_AUTOUPDATER": "1",
                    "SSH_CONNECTION": "x",
                    "PATH": "/bin",
                }
            )
            env = probe.scrubbed_env()
            for name in ("ANTHROPIC_API_KEY", "HTTPS_PROXY", "CODEX_HOME", "CLAUDECODE", "DISABLE_AUTOUPDATER", "SSH_CONNECTION"):
                self.assertNotIn(name, env)
            self.assertEqual(env["PATH"], "/bin")
        finally:
            probe.os.environ.clear()
            probe.os.environ.update(saved)


class BackendTests(unittest.TestCase):
    def test_a_probe_error_is_answered_500(self) -> None:
        # The agent's request must get an answer when the probe's own
        # handler fails; a dropped connection would read as an agent-side
        # network error and skew the measured retry behaviour.
        import http.client
        import threading

        class FailingProbe:
            def __init__(self) -> None:
                self.lines: list[str] = []

            def handle(self, _request: object) -> object:
                raise RuntimeError("boom")

            def log(self, line: str) -> None:
                self.lines.append(line)

        failing = FailingProbe()
        backend = probe.Backend(failing, "api.example.invalid")  # type: ignore[arg-type]
        thread = threading.Thread(target=backend.serve_forever, daemon=True)
        thread.start()
        try:
            connection = http.client.HTTPConnection("127.0.0.1", backend.server_address[1], timeout=10)
            connection.request("POST", "/v1/messages", body=b"{}")
            response = connection.getresponse()
            self.assertEqual(response.status, 500)
            response.read()
            connection.close()
            self.assertTrue(any("api.example.invalid/v1/messages" in line for line in failing.lines))
        finally:
            backend.shutdown()
            backend.server_close()

if __name__ == "__main__":
    unittest.main()
