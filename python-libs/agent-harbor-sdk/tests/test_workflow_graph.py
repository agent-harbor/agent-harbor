# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Python port of workflow-graph validation against the shared golden
fixtures (``crates/ah-rest-api-contract/tests/fixtures/workflow-graphs/``) —
``specs/Graph-Workflows.md`` §"Graph validation", milestone GW3.

The Rust suite (``workflow_graph_fixtures.rs``) and the TypeScript suite
(``js-libs/sdk/tests/workflow-graph.test.ts``) run the same files, so a
fixture passing in all three means they give the document the same
diagnostics, canonical bytes and digest. No double stands in for the
validator: the fixtures are real documents.

``negotiate_workflow_graph`` is checked against a loopback ``http.server``
whose answers are scripted, because the case under test — a server that does
not read this SDK's schema version — cannot be provoked from a real server;
the positive negotiation runs against the real server in
``e2e_gw_builder_validation_and_roundtrip`` (``crates/ah-rest-server/tests/gw_builder.rs``).
"""

from __future__ import annotations

import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from agent_harbor import TaskOrchestrationSDK, UnsupportedContract
from agent_harbor.workflow_graph import (
    GRAPH_DIAGNOSTIC_CODES,
    canonical_json,
    canonical_workflow_definition,
    canonical_workflow_layout,
    default_workflow_graph_contract,
    format_number,
    validate_workflow_definition,
    validate_workflow_layout,
)

FIXTURES = Path(__file__).resolve().parents[3] / "crates/ah-rest-api-contract/tests/fixtures/workflow-graphs"


class LoggedTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._log = tempfile.NamedTemporaryFile(
            prefix=f"agent-harbor-python-workflow-graph-{self._testMethodName}-",
            suffix=".log",
            delete=False,
            mode="w",
            encoding="utf-8",
        )

    def tearDown(self) -> None:
        failed = any(
            error for test, error in self._outcome.result.errors + self._outcome.result.failures if test is self
        )
        self._log.close()
        if failed:
            path = Path(self._log.name)
            print(f"PY_SDK_TEST_LOG path={path} size={path.stat().st_size}")

    def log(self, message: str) -> None:
        self._log.write(message + "\n")
        self._log.flush()


def _triples(diagnostics: list[dict]) -> list[tuple]:
    return sorted((d["code"], d["field"], d.get("node")) for d in diagnostics)


def _context(fixture: dict) -> dict:
    base = default_workflow_graph_contract()
    c = fixture.get("context") or {}
    context: dict = {
        "contract": {
            "schemaVersions": c.get("schemaVersions", base["schemaVersions"]),
            "nodeKinds": c.get("nodeKinds", base["nodeKinds"]),
            "expressionOperators": c.get("expressionOperators", base["expressionOperators"]),
        }
    }
    if "limits" in c:
        context["limits"] = c["limits"]
    if "assets" in c:
        context["assets"] = dict(c["assets"])
    return context


def _document(fixture: dict, key: str) -> object:
    """The fixture's ``key`` document: the value, or ``<key>Text`` parsed by
    ``json.loads`` — Python's own reader, which keeps ``12.0`` a float and
    ``12`` an int."""
    text = fixture.get(f"{key}Text")
    return json.loads(text) if text is not None else fixture.get(key)


class WorkflowGraphFixtureTests(LoggedTestCase):
    def test_every_fixture_agrees_with_the_servers_validator(self) -> None:
        paths = sorted(FIXTURES.glob("*.json"))
        self.assertGreaterEqual(len(paths), 20)
        for path in paths:
            with self.subTest(fixture=path.name):
                fixture = json.loads(path.read_text(encoding="utf-8"))
                definition = _document(fixture, "definition")
                diagnostics = validate_workflow_definition(definition, _context(fixture))
                self.log(f"{path.name}: {json.dumps(diagnostics, indent=2)}")
                self.assertEqual(_triples(diagnostics), _triples(fixture["expect"]["diagnostics"]))
                for d in diagnostics:
                    self.assertIn(d["code"], GRAPH_DIAGNOSTIC_CODES)
                self.assertEqual(diagnostics, sorted(diagnostics, key=lambda d: (d["field"], d["code"])))
                layout_document = _document(fixture, "layout")
                if layout_document is not None:
                    layout = validate_workflow_layout(definition, layout_document)
                    self.log(f"{path.name} layout: {json.dumps(layout, indent=2)}")
                    self.assertEqual(_triples(layout), _triples(fixture["expect"].get("layoutDiagnostics", [])))
                    if not layout and not diagnostics:
                        self.assertEqual(canonical_workflow_layout(layout_document), fixture["expect"]["layoutCanonical"])
                if not diagnostics:
                    canonical = canonical_workflow_definition(definition)
                    self.log(canonical["canonical"])
                    self.assertEqual(canonical["canonical"], fixture["expect"]["canonical"])
                    self.assertEqual(canonical["digest"], fixture["expect"]["digest"])
                    again = canonical_workflow_definition(json.loads(canonical["canonical"]))
                    self.assertEqual(again["canonical"], canonical["canonical"])
                else:
                    self.assertNotIn("canonical", fixture["expect"])


class CanonicalJsonTests(LoggedTestCase):
    def test_numbers_are_formatted_as_ecmascript_formats_them(self) -> None:
        # Expected strings are `String(x)` in Node.js (V8).
        cases = [
            (1.5, "1.5"),
            (12.0, "12"),
            (12, "12"),
            (0.0, "0"),
            (-0.0, "0"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (10**20, "100000000000000000000"),
            (0.000001, "0.000001"),
            (1e-7, "1e-7"),
            (5e-324, "5e-324"),
            (8.1499e-21, "8.1499e-21"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (123456.789, "123456.789"),
            (-2.5e-300, "-2.5e-300"),
            (0.1, "0.1"),
            (0.30000000000000004, "0.30000000000000004"),
            (123456789012345680000.0, "123456789012345680000"),
            (9007199254740991, "9007199254740991"),
            (-1.23456e-28, "-1.23456e-28"),
            # Exact ties between two shortest candidates go to the even digit.
            (799540469811010.25, "799540469811010.2"),
            (890806725418555.75, "890806725418555.8"),
        ]
        for value, expected in cases:
            self.assertEqual(format_number(value), expected, value)
        for bad in (float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                format_number(bad)
        with self.assertRaises(TypeError):
            format_number(True)

    def test_numbers_keys_and_escapes(self) -> None:
        self.assertEqual(
            canonical_json({"b": 1, "a": [2**52, -3, 1e-7, 0.5, 12.0, -0.0]}),
            '{"a":[4503599627370496,-3,1e-7,0.5,12,0],"b":1}',
        )
        self.assertEqual(canonical_json({"\U0001d11e": 1, "￿": 2}), '{"￿":2,"\U0001d11e":1}')
        self.assertEqual(canonical_json('q"\\\n\u0001 é'), '"q\\"\\\\\\n\\u0001 é"')

    def test_layout_is_separate_and_its_coordinates_are_numbers(self) -> None:
        self.assertEqual(canonical_workflow_layout({"nodes": {"a": {"x": 0, "y": 1.5}}}), '{"nodes":{"a":{"x":0,"y":1.5}}}')
        self.assertEqual(canonical_workflow_layout({"nodes": {}, "collapsed": ["s"]}), '{"collapsed":["s"],"nodes":{}}')

    def test_numbers_beyond_a_double_and_non_finite_numbers_are_refused(self) -> None:
        # `json.loads` reads 1e400 as inf and accepts NaN; serde_json refuses
        # both at parse time, so the server never validates one either.
        definition = json.loads(
            '{"id": "w", "schemaVersion": 1, "unknown": true, "body": {"kind": "extension", "id": "x", '
            '"extension": "acme.x", "version": "1", "payload": {"big": 9007199254740992, "inf": 1e400, '
            '"nan": NaN, "ok": 9007199254740991, "count": 5.0}}}'
        )
        self.assertEqual(
            _triples(validate_workflow_definition(definition)),
            [("malformed", "body.payload.big", "x"), ("malformed", "body.payload.inf", "x"), ("malformed", "body.payload.nan", "x")],
        )
        # A layout coordinate is any finite double.
        self.assertEqual(
            _triples(validate_workflow_layout(definition, json.loads('{"nodes": {"x": {"x": 1e400, "y": 1152921504606846976}}}'))),
            [("malformed", "nodes.x.x", None)],
        )
        # An integral float is the integer it denotes: a count, not malformed.
        session = {"id": "w", "schemaVersion": 1.0, "body": {"kind": "repeatUntil", "id": "r", "maxIterations": 3.0,
                   "body": {"kind": "observe", "id": "o", "observation": "ci.status", "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}},
                   "until": {"op": "ref", "path": "o.ok"}}}
        self.assertEqual(validate_workflow_definition(session), [])
        self.assertIn('"maxIterations":3', canonical_workflow_definition(session)["canonical"])

    def test_entry_points_refuse_non_objects_and_sort(self) -> None:
        self.assertEqual(
            validate_workflow_definition(42),
            [{"code": "malformed", "field": "", "message": "a workflow definition must be a JSON object"}],
        )
        fields = [d["field"] for d in validate_workflow_definition({"schemaVersion": 1, "zz": 1, "aa": 2})]
        self.assertEqual(fields, ["aa", "body", "id", "zz"])


class _DiscoveryHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    answer: dict = {}

    def do_GET(self) -> None:  # noqa: N802 - http.server's naming
        body = json.dumps(type(self).answer).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args) -> None:
        return


class NegotiateWorkflowGraphTests(LoggedTestCase):
    LIMITS = {"memoryPerFileBytes": 1, "memoryTotalBytes": 1, "graphNodes": 100, "graphDepth": 8}

    def _sdk(self, answer: dict) -> tuple[TaskOrchestrationSDK, ThreadingHTTPServer]:
        handler = type("Handler", (_DiscoveryHandler,), {"answer": answer})
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        sdk = TaskOrchestrationSDK(base_url=f"http://127.0.0.1:{server.server_port}/api/v1", token="t", timeout=5)
        return sdk, server

    def test_returns_the_servers_context(self) -> None:
        contract = default_workflow_graph_contract()
        sdk, _ = self._sdk(
            {
                "version": "1",
                "taskId": "t",
                "capabilities": [],
                "contracts": {
                    "operations": {"versions": [1], "kinds": [], "lifecycle": []},
                    "workflowGraph": contract,
                    "workflowRegistry": {"versions": [1]},
                },
                "limits": self.LIMITS,
            }
        )
        self.assertEqual(sdk.negotiate_workflow_graph(), {"contract": contract, "limits": {"nodes": 100, "depth": 8}})

    def test_refuses_a_server_that_does_not_read_this_version_or_predates_graphs(self) -> None:
        for contracts in (
            {
                "operations": {"versions": [1], "kinds": [], "lifecycle": []},
                "workflowGraph": {"schemaVersions": [2], "nodeKinds": [], "expressionOperators": []},
                "workflowRegistry": {"versions": [1]},
            },
            None,
        ):
            sdk, _ = self._sdk({"version": "1", "taskId": "t", "capabilities": [], "contracts": contracts, "limits": self.LIMITS})
            with self.assertRaises(UnsupportedContract) as caught:
                sdk.negotiate_workflow_graph()
            self.log(str(caught.exception))
            self.assertEqual(caught.exception.code, "unsupported_contract_version")


if __name__ == "__main__":
    unittest.main()
