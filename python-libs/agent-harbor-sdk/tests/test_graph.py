# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Python graph constructors (``agent_harbor.graph``) —
``specs/Graph-Workflows.md`` §"Graph definition and builder", milestone GW3.
They mirror ``packages/workflow-sdk/tests/graph.test.ts`` case for case.

No test doubles: builder programs run as written, assets are real files in a
temporary directory, and validation is :mod:`agent_harbor.workflow_graph`,
the port of the server's validator. Whether the server's own validator agrees
with what these programs emit is ``e2e_gw_builder_validation_and_roundtrip``
(``crates/ah-rest-server/tests/gw_builder.rs``).
"""

from __future__ import annotations

import datetime
import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from agent_harbor.graph import (
    GraphBuildError,
    action,
    and_,
    carried,
    condition,
    define_graph,
    eq,
    exists,
    extension,
    for_each,
    ge,
    input_ref,
    length,
    literal,
    observe,
    parallel,
    ref,
    repeat_until,
    script,
    sequence,
    session,
    state_ref,
    wait_for_deadline,
    wait_for_event,
    wait_for_human,
    wait_for_node,
    workflow,
)
from agent_harbor.workflow_graph import default_workflow_graph_contract

FIXTURES = Path(__file__).resolve().parents[3] / "crates/ah-rest-api-contract/tests/fixtures/workflow-graphs"

DIVERGENCE = {
    "type": "object",
    "required": ["commitsAhead"],
    "properties": {"commitsAhead": {"type": "integer"}, "commitsBehind": {"type": "integer"}},
}


def promotion(positions: bool = True):
    """The spec's promotion program, written with the constructors."""
    divergence = observe(
        "divergence",
        "repository.branch-divergence",
        input={"repository": input_ref("repository")},
        output_schema=DIVERGENCE,
        position=(120.5, 40) if positions else None,
    )
    return define_graph(
        "agents-promotion",
        repeat_until(
            "promote",
            max_iterations=5,
            carried=[carried("rounds", 0, state_ref("rounds"))],
            body=sequence(
                "round",
                [
                    workflow(
                        "campaign",
                        "agents-to-dev@rev-1",
                        input={"repository": input_ref("repository"), "round": state_ref("rounds")},
                    ),
                    divergence,
                ],
                collapsed=positions,
            ),
            until=eq(divergence.out("commitsAhead"), 0),
            position=(0, 0) if positions else None,
        ),
        description="Promote agents to dev until nothing is ahead.",
        input_schema={"type": "object", "required": ["repository"], "properties": {"repository": {"type": "string"}}},
        output=divergence.out("commitsBehind"),
        policies={"resources": {"maxIterations": 10}},
    )


def triples(diagnostics):
    return [(d["code"], d["field"], d.get("node")) for d in diagnostics]


class LoggedTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._log = tempfile.NamedTemporaryFile(
            prefix=f"agent-harbor-python-graph-{self._testMethodName}-", suffix=".log", delete=False, mode="w", encoding="utf-8"
        )
        self._scratch = tempfile.TemporaryDirectory(prefix="agent-harbor-python-graph-")
        self.scratch = Path(self._scratch.name)

    def tearDown(self) -> None:
        failed = any(
            error for test, error in self._outcome.result.errors + self._outcome.result.failures if test is self
        )
        self._log.close()
        self._scratch.cleanup()
        if failed:
            path = Path(self._log.name)
            print(f"PY_SDK_TEST_LOG path={path} size={path.stat().st_size}")

    def log(self, message: str) -> None:
        self._log.write(message + "\n")
        self._log.flush()


class DefineGraphTests(LoggedTestCase):
    def test_compiles_the_spec_program_to_the_servers_canonical_bytes_and_digest(self) -> None:
        compiled = promotion().compile()
        self.log(compiled.definition)
        golden = json.loads((FIXTURES / "valid-promotion-loop.json").read_text(encoding="utf-8"))["expect"]
        self.assertEqual(compiled.definition, golden["canonical"])
        self.assertEqual(compiled.digest, golden["digest"])
        self.assertEqual(compiled.layout, golden["layoutCanonical"])
        self.assertEqual(
            compiled.layout,
            '{"collapsed":["round"],"nodes":{"divergence":{"x":120.5,"y":40},"promote":{"x":0,"y":0}}}',
        )

    def test_layout_is_not_part_of_the_execution_identity(self) -> None:
        placed, unplaced = promotion(True).compile(), promotion(False).compile()
        self.assertEqual(placed.digest, unplaced.digest)
        self.assertEqual(placed.definition, unplaced.definition)
        self.assertEqual(unplaced.layout, '{"nodes":{}}')
        self.assertNotEqual(placed.layout, unplaced.layout)

    def test_constructs_data_and_executes_nothing(self) -> None:
        graph = promotion()
        self.assertEqual(json.loads(json.dumps(graph.definition)), graph.definition)
        self.assertEqual(graph.definition["body"]["kind"], "repeatUntil")

    def test_reports_closures_and_other_unserializable_values_with_node_and_field(self) -> None:
        with self.assertRaises(GraphBuildError) as caught:
            define_graph(
                "closures",
                sequence(
                    "main",
                    [
                        condition("gate", lambda: True, when_true=extension("x", "acme.x", "1")),
                        session(
                            "review",
                            role="reviewer",
                            prompt="p",
                            input={
                                "callback": lambda value: value,
                                "when": literal({"at": datetime.date(1970, 1, 1)}),
                                "ratio": float("nan"),
                                "items": [1, {1, 2}],
                                "big": b"bytes",
                            },
                        ),
                        repeat_until(
                            "loop",
                            max_iterations=2,
                            body=extension("y", "acme.x", "1"),
                            until=and_(eq(ref("y"), 1), lambda: False),
                        ),
                    ],
                ),
            )
        self.log(json.dumps(caught.exception.diagnostics, indent=2))
        self.assertEqual(
            triples(caught.exception.diagnostics),
            [
                ("unserializable", "body.steps[0].test", "gate"),
                ("unserializable", "body.steps[1].input.big.value", "review"),
                ("unserializable", "body.steps[1].input.callback", "review"),
                ("unserializable", "body.steps[1].input.items.value[1]", "review"),
                ("unserializable", "body.steps[1].input.ratio.value", "review"),
                ("unserializable", "body.steps[1].input.when.value.at", "review"),
                ("unserializable", "body.steps[2].until.args[1]", "loop"),
            ],
        )

    def test_reports_a_cyclic_literal_instead_of_looping(self) -> None:
        cyclic: dict = {}
        cyclic["self"] = cyclic
        with self.assertRaisesRegex(GraphBuildError, "cyclic"):
            define_graph("cyclic", session("s", role="reviewer", prompt="p", input={"c": cyclic}))

    def test_pins_script_assets_from_the_asset_root(self) -> None:
        (self.scratch / "scripts").mkdir()
        (self.scratch / "scripts/verify.mjs").write_text("console.log('verify');\n")
        (self.scratch / "scripts/check").write_text("echo check\n")
        graph = define_graph(
            "scripts",
            sequence(
                "main",
                [
                    script("verify", "scripts/verify.mjs", interpreter="node"),
                    script("check", "scripts/check", interpreter="sh"),
                    script("again", "scripts/verify.mjs"),
                ],
            ),
            asset_root=self.scratch,
        )

        def digest(text: str) -> str:
            return "sha256:" + hashlib.sha256(text.encode()).hexdigest()

        self.assertEqual(
            graph.definition["assets"],
            [
                {"path": "scripts/verify.mjs", "digest": digest("console.log('verify');\n")},
                {"path": "scripts/check", "digest": digest("echo check\n"), "interpreter": "sh"},
            ],
        )
        self.assertEqual(graph.validate(), [])
        graph.assets["scripts/check"] = b"echo changed\n"
        self.assertEqual(
            [(d["code"], d["field"]) for d in graph.validate()], [("asset_unavailable", "assets[1].digest")]
        )

    def test_refuses_an_asset_it_cannot_read_or_outside_the_root(self) -> None:
        # Real files outside the root, reachable lexically (`../`) and through
        # symlinks inside it: none may be read.
        root = self.scratch / "root"
        (root / "scripts").mkdir(parents=True)
        (self.scratch / "outside.py").write_text('print("outside")\n')
        (root / "scripts/escape.py").symlink_to(self.scratch / "outside.py")
        (root / "scripts/up").symlink_to(self.scratch, target_is_directory=True)
        (root / "scripts/real.py").write_text('print("in")\n')
        (root / "scripts/alias.py").symlink_to(root / "scripts/real.py")
        with self.assertRaises(GraphBuildError) as caught:
            define_graph(
                "missing",
                sequence(
                    "main",
                    [
                        script("gone", "scripts/gone.py"),
                        script("parent-path", "../outside.py"),
                        script("link", "scripts/escape.py"),
                        script("linked-dir", "scripts/up/outside.py"),
                        script("alias", "scripts/alias.py"),
                    ],
                ),
                asset_root=root,
            )
        self.log(json.dumps(caught.exception.diagnostics, indent=2))
        self.assertEqual(
            triples(caught.exception.diagnostics),
            [
                ("asset_unavailable", "body.steps[0].asset", "gone"),
                ("asset_unavailable", "body.steps[1].asset", "parent-path"),
                ("asset_unavailable", "body.steps[2].asset", "link"),
                ("asset_unavailable", "body.steps[3].asset", "linked-dir"),
            ],
        )
        self.assertIn("outside its asset root", caught.exception.diagnostics[2]["message"])
        # A symlink that stays inside the root is pinned by its target's bytes.
        inside = define_graph("inside", script("alias", "scripts/alias.py"), asset_root=root)
        self.assertEqual(
            inside.definition["assets"],
            [{"path": "scripts/alias.py", "digest": "sha256:" + hashlib.sha256(b'print("in")\n').hexdigest()}],
        )

    def test_builds_every_node_kind_with_typed_ports(self) -> None:
        verdict = {"type": "object", "required": ["verdict"], "properties": {"verdict": {"enum": ["clean", "dirty"]}}}
        a = session("review-a", role="reviewer", prompt="Review A.", output_schema=verdict)
        b = session("review-b", role="reviewer", prompt="Review B.", output_schema=verdict)
        after_a = wait_for_node("after-a", a)
        graph = define_graph(
            "kinds",
            sequence(
                "main",
                [
                    parallel("reviews", [a, sequence("branch-b", [b, after_a])]),
                    condition(
                        "clean",
                        and_(eq(a.out("verdict"), "clean"), eq(after_a.out("verdict"), "clean")),
                        when_true=action("notify", "slack.post", input={"text": "merged"}),
                        when_false=wait_for_human("ask", "Merge anyway?", timeout_seconds=3600),
                    ),
                    for_each(
                        "per-item",
                        items=input_ref("items"),
                        binding="item",
                        item_key="path",
                        max_concurrency=2,
                        body=lambda item: session(
                            "fix", role="implementation", prompt="Fix.", input={"path": item.ref("path")}
                        ),
                    ),
                    wait_for_deadline("until-deadline", input_ref("deadline")),
                    wait_for_event("closed", "ticket.closed", correlation=input_ref("deadline")),
                    condition("enough", ge(length(ref("review-b")), 1), when_true=extension("audit", "acme.audit", "2")),
                ],
            ),
            input_schema={
                "type": "object",
                "properties": {
                    "deadline": {"type": "string"},
                    "items": {"type": "array", "items": {"type": "object", "properties": {"path": {"type": "string"}}}},
                },
            },
            policies={"completion": {"kind": "outputPredicate", "predicate": exists("review-b.verdict")}},
        )
        self.assertEqual(graph.validate(), [])
        self.assertEqual(graph.definition["body"]["kind"], "sequence")

    def test_computes_a_session_prompt_from_an_expression_and_keeps_a_fixed_one_a_string(self) -> None:
        brief = session(
            "brief",
            role="planning",
            prompt="Write the brief.",
            output_schema={"type": "object", "properties": {"text": {"type": "string"}}},
        )
        graph = define_graph(
            "computed-prompt",
            sequence(
                "main",
                [
                    brief,
                    session("work", role="implementation", prompt=brief.out("text")),
                    session("goal", role="implementation", prompt=input_ref("goal")),
                ],
            ),
            input_schema={"type": "object", "properties": {"goal": {"type": "string"}}},
        )
        self.assertEqual(graph.validate(), [])
        self.assertEqual(
            [step["prompt"] for step in graph.definition["body"]["steps"]],
            ["Write the brief.", {"op": "ref", "path": "brief.text"}, {"op": "ref", "path": "input.goal"}],
        )
        mistyped = define_graph(
            "mistyped-prompt",
            sequence("main", [brief, session("work", role="implementation", prompt=length(brief.out("text")))]),
        )
        self.assertEqual(
            [(d["code"], d["field"]) for d in mistyped.validate()],
            [("type_mismatch", "body.steps[1].prompt")],
        )

    def test_surfaces_validator_diagnostics_for_cycles_and_narrowed_contracts(self) -> None:
        later = session("later", role="reviewer", prompt="p")
        graph = define_graph(
            "invalid",
            sequence(
                "main",
                [
                    session("early", role="reviewer", prompt="p", input={"x": later.out()}),
                    for_each("each", items=[1], binding="it", item_key="id", body=extension("x", "acme.x", "1")),
                    later,
                ],
            ),
        )
        self.assertEqual(triples(graph.validate()), [("dependency_cycle", "body.steps[0].input.x.path", "early")])
        contract = default_workflow_graph_contract()
        contract["nodeKinds"] = [k for k in contract["nodeKinds"] if k != "forEach"]
        with self.assertRaises(GraphBuildError) as caught:
            graph.compile({"contract": contract})
        self.assertEqual(
            [(d["code"], d["field"]) for d in caught.exception.diagnostics], [("unsupported_node_kind", "body.steps[1].kind")]
        )
        with self.assertRaisesRegex(GraphBuildError, "unsupported_schema_version"):
            define_graph("v2", later, schema_version=2).compile()

    def test_writes_graph_and_layout_files(self) -> None:
        compiled = promotion().write(self.scratch / "out")
        self.assertEqual((self.scratch / "out/workflow.graph.json").read_text(), compiled.definition + "\n")
        self.assertEqual((self.scratch / "out/workflow.layout.json").read_text(), compiled.layout + "\n")


if __name__ == "__main__":
    unittest.main()
