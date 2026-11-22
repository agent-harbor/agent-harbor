# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Typed graph constructors — ``specs/Graph-Workflows.md`` §"Graph definition
and builder", milestone GW3. The Python counterpart of
``@agent-harbor/workflow-sdk``'s ``graph.ts``, with the same constructors and
the same results.

A builder program composes nodes with these functions and calls
:func:`define_graph`; the result is ``WorkflowDefinition`` DATA plus a
separate layout. Constructing a graph executes nothing. JSON is the
definition: :meth:`WorkflowGraph.compile` validates it with
:mod:`agent_harbor.workflow_graph` (the port of the server's validator) and
serializes the canonical semantic graph, whose digest is its execution
identity, apart from its layout; :meth:`WorkflowGraph.write` writes
``workflow.graph.json`` and ``workflow.layout.json``.

**Closures are not expressions.** Every expression slot takes an
:class:`Expr` built by :func:`ref`, :func:`eq`, … or a JSON value (taken as a
literal). A callable — or anything else JSON cannot carry: a set, bytes, an
arbitrary object, a non-finite float, a non-string key, a cycle — is reported
as an ``unserializable`` diagnostic naming its node and field, and
:func:`define_graph` raises :class:`GraphBuildError`. The one callback a
constructor accepts, a :func:`for_each` body builder, runs once, during
construction, and only its returned node is kept.
"""

from __future__ import annotations

import hashlib
import math
import os
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .sdk import ScriptAssetError, infer_script_interpreter, read_script_asset
from .workflow_graph import (
    WORKFLOW_GRAPH_SCHEMA_VERSION,
    canonical_workflow_definition,
    canonical_workflow_layout,
    sort_diagnostics,
    validate_workflow_definition,
    validate_workflow_layout,
)

GRAPH_FILE = "workflow.graph.json"
LAYOUT_FILE = "workflow.layout.json"

# ---------------------------------------------------------------------------
# Expressions
# ---------------------------------------------------------------------------


class Expr:
    """A pure expression of the versioned operator vocabulary. Operands are
    kept as the author passed them and materialized by :func:`define_graph`."""

    __slots__ = ("op", "operands")

    def __init__(self, op: str, operands: dict[str, Any]):
        self.op = op
        self.operands = operands

    def __repr__(self) -> str:
        return f"Expr({self.op!r}, {self.operands!r})"


def ref(path: str) -> Expr:
    """A reference: ``input.<path>``, ``state.<name>``, a loop variable, or ``<nodeId>.<path>``."""
    return Expr("ref", {"path": path})


def input_ref(path: str) -> Expr:
    """``input.<path>`` — a field of the workflow's input."""
    return ref(f"input.{path}")


def state_ref(name: str) -> Expr:
    """``state.<name>`` — a carried value of an enclosing :func:`repeat_until`."""
    return ref(f"state.{name}")


def literal(value: Any) -> Expr:
    """A literal value. Needed only for a dict with an ``op`` key, which would
    otherwise read as an expression."""
    return Expr("literal", {"value": value})


def eq(left: Any, right: Any) -> Expr:
    return Expr("eq", {"left": left, "right": right})


def ne(left: Any, right: Any) -> Expr:
    return Expr("ne", {"left": left, "right": right})


def lt(left: Any, right: Any) -> Expr:
    return Expr("lt", {"left": left, "right": right})


def le(left: Any, right: Any) -> Expr:
    return Expr("le", {"left": left, "right": right})


def gt(left: Any, right: Any) -> Expr:
    return Expr("gt", {"left": left, "right": right})


def ge(left: Any, right: Any) -> Expr:
    return Expr("ge", {"left": left, "right": right})


def and_(*args: Any) -> Expr:
    return Expr("and", {"args": list(args)})


def or_(*args: Any) -> Expr:
    return Expr("or", {"args": list(args)})


def not_(arg: Any) -> Expr:
    return Expr("not", {"arg": arg})


def exists(path: str) -> Expr:
    return Expr("exists", {"path": path})


def length(arg: Any) -> Expr:
    return Expr("length", {"arg": arg})


# ---------------------------------------------------------------------------
# Nodes
# ---------------------------------------------------------------------------


class GraphNode:
    """A node of a graph under construction."""

    __slots__ = ("kind", "id", "fields", "position", "collapsed")

    def __init__(
        self,
        kind: str,
        node_id: str,
        fields: dict[str, Any],
        position: tuple[float, float] | None = None,
        collapsed: bool = False,
    ):
        self.kind = kind
        self.id = node_id
        self.fields = fields
        self.position = position
        self.collapsed = collapsed

    def out(self, path: str | None = None) -> Expr:
        """A reference to this node's result, or to a declared path inside it."""
        return ref(self.id if path is None else f"{self.id}.{path}")

    def __repr__(self) -> str:
        return f"GraphNode({self.kind!r}, {self.id!r})"


def _present(**fields: Any) -> dict[str, Any]:
    return {key: value for key, value in fields.items() if value is not None}


def session(
    node_id: str,
    *,
    role: str,
    prompt: str | Expr,
    input: Mapping[str, Any] | None = None,  # noqa: A002 - the wire field's name
    output_schema: Any = None,
    requires: Sequence[Mapping[str, Any]] | None = None,
    tier: str | None = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """An agent session of ``role`` with typed inputs and a typed result.

    ``prompt`` is a fixed prompt, or an expression computing one when the node
    is admitted (typically ``some_script.out("prompt")``); a computed prompt
    must be a string, and an unknown one holds the node until it is known.
    """
    return GraphNode(
        "session",
        node_id,
        _present(role=role, prompt=prompt, input=input, outputSchema=output_schema, requires=requires, tier=tier),
        position,
    )


def script(
    node_id: str,
    asset: str,
    *,
    description: str | None = None,
    input: Mapping[str, Any] | None = None,  # noqa: A002
    output_schema: Any = None,
    interpreter: str | None = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """A packaged script, run as an opaque node. ``asset`` is a path under the
    graph's asset root, pinned by digest when the graph is defined."""
    return GraphNode(
        "script",
        node_id,
        _present(asset=asset, description=description, input=input, outputSchema=output_schema, interpreter=interpreter),
        position,
    )


def workflow(
    node_id: str,
    target: str | Mapping[str, str],
    *,
    input: Mapping[str, Any] | None = None,  # noqa: A002
    output_schema: Any = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """Invoke a pinned registry revision: ``{"name", "revision"}`` or ``"name@revision"``."""
    reference: Any = target
    if isinstance(target, str):
        name, at, revision = target.rpartition("@")
        reference = {"name": name, "revision": revision} if at else {"name": target}
    return GraphNode(
        "workflow", node_id, _present(workflow=reference, input=input, outputSchema=output_schema), position
    )


def action(
    node_id: str,
    name: str,
    *,
    input: Mapping[str, Any] | None = None,  # noqa: A002
    output_schema: Any = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """Perform a registered integration action."""
    return GraphNode("action", node_id, _present(action=name, input=input, outputSchema=output_schema), position)


def observe(
    node_id: str,
    observation: str,
    *,
    input: Mapping[str, Any] | None = None,  # noqa: A002
    output_schema: Any = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """Run a registered observation. Its result may be unknown; a condition on
    it waits or blocks rather than taking the false branch, so test the
    declared result, not whether it :func:`exists`."""
    return GraphNode(
        "observe", node_id, _present(observation=observation, input=input, outputSchema=output_schema), position
    )


def sequence(
    node_id: str, steps: Sequence[GraphNode], *, position: tuple[float, float] | None = None, collapsed: bool = False
) -> GraphNode:
    """Steps run in order; each sees the results of the steps before it."""
    return GraphNode("sequence", node_id, {"steps": list(steps)}, position, collapsed)


def condition(
    node_id: str,
    test: Any,
    *,
    when_true: GraphNode | None = None,
    when_false: GraphNode | None = None,
    position: tuple[float, float] | None = None,
    collapsed: bool = False,
) -> GraphNode:
    """Select a branch on a boolean test. An unknown test waits or blocks; it
    never selects ``when_false``."""
    return GraphNode(
        "condition", node_id, _present(test=test, whenTrue=when_true, whenFalse=when_false), position, collapsed
    )


def parallel(
    node_id: str,
    branches: Sequence[GraphNode],
    *,
    join: Mapping[str, Any] | None = None,
    position: tuple[float, float] | None = None,
    collapsed: bool = False,
) -> GraphNode:
    """Fan out; join all (the default), any, or a quorum."""
    return GraphNode(
        "parallel", node_id, {"branches": list(branches), "join": join or {"mode": "all"}}, position, collapsed
    )


class LoopVar:
    """The loop variable of a :func:`for_each` body."""

    __slots__ = ("name",)

    def __init__(self, name: str):
        self.name = name

    def ref(self, path: str | None = None) -> Expr:
        return ref(self.name if path is None else f"{self.name}.{path}")


def for_each(
    node_id: str,
    *,
    items: Any,
    binding: str,
    item_key: str,
    body: GraphNode | Callable[[LoopVar], GraphNode],
    max_concurrency: int | None = None,
    position: tuple[float, float] | None = None,
    collapsed: bool = False,
) -> GraphNode:
    """Instantiate ``body`` per item, keyed by each item's ``item_key``.
    ``binding`` is the loop variable's name (``as`` on the wire); ``body`` may
    be a builder run ONCE, at construction, with the loop variable."""
    node = body(LoopVar(binding)) if callable(body) and not isinstance(body, GraphNode) else body
    return GraphNode(
        "forEach",
        node_id,
        _present(items=items, **{"as": binding}, itemKey=item_key, body=node, maxConcurrency=max_concurrency),
        position,
        collapsed,
    )


def _wait(node_id: str, until: dict[str, Any], timeout_seconds: int | None, position: Any) -> GraphNode:
    return GraphNode("wait", node_id, _present(until=until, timeoutSeconds=timeout_seconds), position)


def wait_for_deadline(
    node_id: str, at: Any, *, timeout_seconds: int | None = None, position: tuple[float, float] | None = None
) -> GraphNode:
    """Suspend until a durable deadline (an RFC 3339 instant)."""
    return _wait(node_id, {"on": "deadline", "at": at}, timeout_seconds, position)


def wait_for_event(
    node_id: str,
    event: str,
    *,
    correlation: Any = None,
    timeout_seconds: int | None = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """Suspend until an event of ``event`` (optionally with this correlation key) is delivered."""
    return _wait(node_id, _present(on="event", event=event, correlation=correlation), timeout_seconds, position)


def wait_for_node(
    node_id: str,
    node: GraphNode | str,
    *,
    timeout_seconds: int | None = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """Suspend until another node — typically in a concurrent branch —
    completes; its result is this node's."""
    target = node.id if isinstance(node, GraphNode) else node
    return _wait(node_id, {"on": "operation", "node": target}, timeout_seconds, position)


def wait_for_human(
    node_id: str, question: str, *, timeout_seconds: int | None = None, position: tuple[float, float] | None = None
) -> GraphNode:
    """Suspend until a person answers ``question``."""
    return _wait(node_id, {"on": "humanResponse", "question": question}, timeout_seconds, position)


def carried(name: str, initial: Any, next: Any) -> dict[str, Any]:  # noqa: A002 - the wire field's name
    """A value carried from one iteration of a :func:`repeat_until` to the next."""
    return {"name": name, "initial": initial, "next": next}


def repeat_until(
    node_id: str,
    *,
    body: GraphNode,
    until: Any,
    max_iterations: int,
    carried: Sequence[Mapping[str, Any]] | None = None,
    position: tuple[float, float] | None = None,
    collapsed: bool = False,
) -> GraphNode:
    """Run ``body`` in rounds until ``until`` holds. Exhausting
    ``max_iterations`` blocks the loop; it never counts as convergence."""
    return GraphNode(
        "repeatUntil",
        node_id,
        _present(body=body, until=until, maxIterations=max_iterations, carried=list(carried) if carried else None),
        position,
        collapsed,
    )


def extension(
    node_id: str,
    name: str,
    version: str,
    *,
    payload: Any = None,
    position: tuple[float, float] | None = None,
) -> GraphNode:
    """A node of a kind this schema version does not define, preserved untouched."""
    return GraphNode("extension", node_id, _present(extension=name, version=version, payload=payload), position)


# ---------------------------------------------------------------------------
# Definition
# ---------------------------------------------------------------------------


class GraphBuildError(ValueError):
    """Values a definition cannot carry, or (from :meth:`WorkflowGraph.compile`)
    validation diagnostics. ``diagnostics`` lists them all."""

    def __init__(self, diagnostics: list[dict[str, Any]]):
        first = diagnostics[0] if diagnostics else None
        summary = f"{first['code']} at '{first['field']}': {first['message']}" if first else "none"
        super().__init__(f"{len(diagnostics)} problem(s) building the workflow graph; first: {summary}")
        self.diagnostics = diagnostics


@dataclass(frozen=True)
class CompiledGraph:
    """A validated graph, serialized."""

    #: Canonical JSON of the definition — what the server computes for it.
    definition: str
    #: ``sha256:`` of ``definition``: the execution identity. Layout is not an input.
    digest: str
    #: Canonical JSON of the layout.
    layout: str


@dataclass
class WorkflowGraph:
    """A defined graph: the semantic definition, its separate layout, and the
    bytes of its pinned assets."""

    definition: dict[str, Any]
    layout: dict[str, Any]
    assets: dict[str, bytes] = field(default_factory=dict)

    def validate(self, context: Mapping[str, Any] | None = None) -> list[dict[str, Any]]:
        """The definition's diagnostics, then the layout's (fields prefixed ``layout.``)."""
        ctx = dict(context or {})
        ctx.setdefault("assets", self.assets)
        diagnostics = validate_workflow_definition(self.definition, ctx)
        if diagnostics:
            return diagnostics
        layout = [
            {**d, "field": "layout" if d["field"] == "" else f"layout.{d['field']}"}
            for d in validate_workflow_layout(self.definition, self.layout)
        ]
        return sort_diagnostics(layout)

    def compile(self, context: Mapping[str, Any] | None = None) -> CompiledGraph:
        """Validate and serialize; raises :class:`GraphBuildError` with every diagnostic when invalid."""
        diagnostics = self.validate(context)
        if diagnostics:
            raise GraphBuildError(diagnostics)
        canonical = canonical_workflow_definition(self.definition)
        return CompiledGraph(canonical["canonical"], canonical["digest"], canonical_workflow_layout(self.layout))

    def write(self, directory: str | os.PathLike[str], context: Mapping[str, Any] | None = None) -> CompiledGraph:
        """Compile and write ``workflow.graph.json`` and ``workflow.layout.json`` into ``directory``."""
        compiled = self.compile(context)
        target = Path(directory)
        target.mkdir(parents=True, exist_ok=True)
        (target / GRAPH_FILE).write_text(compiled.definition + "\n", encoding="utf-8")
        (target / LAYOUT_FILE).write_text(compiled.layout + "\n", encoding="utf-8")
        return compiled


def define_graph(
    graph_id: str,
    body: GraphNode,
    *,
    schema_version: int = WORKFLOW_GRAPH_SCHEMA_VERSION,
    description: str | None = None,
    input_schema: Any = None,
    output_schema: Any = None,
    output: Any = None,
    assets: Sequence[Mapping[str, Any]] | None = None,
    asset_root: str | os.PathLike[str] | None = None,
    policies: Mapping[str, Any] | None = None,
    layout: Mapping[str, Any] | None = None,
) -> WorkflowGraph:
    """Materialize a builder program's nodes into a definition and a layout,
    and pin its script assets. Raises :class:`GraphBuildError` when a value
    cannot be serialized (a closure, …) or an asset cannot be pinned; does NOT
    validate — :meth:`WorkflowGraph.validate` and :meth:`WorkflowGraph.compile` do."""
    m = _Materializer()
    definition: dict[str, Any] = {"id": graph_id, "schemaVersion": schema_version}
    if description is not None:
        definition["description"] = m.json(description, "description", None)
    if input_schema is not None:
        definition["inputSchema"] = m.json(input_schema, "inputSchema", None)
    if output_schema is not None:
        definition["outputSchema"] = m.json(output_schema, "outputSchema", None)
    definition["body"] = m.node(body, "body")
    if output is not None:
        definition["output"] = m.expression(output, "output", None)
    if policies is not None:
        normalized: dict[str, Any] = {}
        completion = policies.get("completion")
        if completion is not None:
            if _is_mapping(completion) and completion.get("kind") == "outputPredicate":
                normalized["completion"] = {
                    "kind": "outputPredicate",
                    "predicate": m.expression(completion.get("predicate"), "policies.completion.predicate", None),
                }
            else:
                normalized["completion"] = m.json(completion, "policies.completion", None)
        if policies.get("resources") is not None:
            normalized["resources"] = m.json(policies["resources"], "policies.resources", None)
        definition["policies"] = normalized
    refs, pinned = m.pin_assets(assets, asset_root)
    if refs:
        definition["assets"] = refs
    if m.diagnostics:
        raise GraphBuildError(sort_diagnostics(m.diagnostics))
    nodes = dict(m.positions)
    nodes.update((layout or {}).get("nodes") or {})
    graph_layout: dict[str, Any] = {"nodes": nodes}
    collapsed = list(dict.fromkeys([*m.collapsed, *((layout or {}).get("collapsed") or [])]))
    if collapsed:
        graph_layout["collapsed"] = collapsed
    return WorkflowGraph(definition, graph_layout, pinned)


def _is_mapping(value: Any) -> bool:
    return isinstance(value, Mapping)


class _Materializer:
    def __init__(self) -> None:
        self.diagnostics: list[dict[str, Any]] = []
        self.positions: dict[str, dict[str, float]] = {}
        self.collapsed: list[str] = []
        self.scripts: list[dict[str, Any]] = []

    def unserializable(self, field: str, node: str | None, message: str) -> None:
        diagnostic = {"code": "unserializable", "field": field, "message": message}
        if node is not None:
            diagnostic["node"] = node
        self.diagnostics.append(diagnostic)

    def json(self, value: Any, field: str, node: str | None, seen: set[int] | None = None) -> Any:
        """A deep copy of a JSON value, reporting whatever JSON cannot carry."""
        seen = set() if seen is None else seen
        if value is None or isinstance(value, bool):
            return value
        if isinstance(value, int):
            return value
        if isinstance(value, float):
            if math.isnan(value) or math.isinf(value):
                self.unserializable(field, node, f"{value} is not a JSON number")
                return None
            return value
        if isinstance(value, str):
            if any(0xD800 <= ord(ch) <= 0xDFFF for ch in value):
                self.unserializable(field, node, "a string with a lone surrogate is not representable")
            return value
        if isinstance(value, (Expr, GraphNode)):
            self.unserializable(field, node, "an expression or node is not a JSON value here")
            return None
        if callable(value):
            self.unserializable(
                field, node, "a closure is not serializable; build expressions with ref/eq/and_/… and pass JSON values as literals"
            )
            return None
        if id(value) in seen:
            self.unserializable(field, node, "a cyclic value is not serializable")
            return None
        if isinstance(value, (list, tuple)):
            seen.add(id(value))
            try:
                return [self.json(item, f"{field}[{i}]", node, seen) for i, item in enumerate(value)]
            finally:
                seen.discard(id(value))
        if isinstance(value, Mapping):
            seen.add(id(value))
            try:
                out: dict[str, Any] = {}
                for key, item in value.items():
                    if not isinstance(key, str):
                        self.unserializable(field, node, f"a {type(key).__name__} key is not a JSON object key")
                        continue
                    out[key] = self.json(item, key if field == "" else f"{field}.{key}", node, seen)
                return out
            finally:
                seen.discard(id(value))
        self.unserializable(field, node, f"a {type(value).__name__} is not a JSON value")
        return None

    def expression(self, value: Any, field: str, node: str | None) -> Any:
        """An expression from an :class:`Expr`, a raw expression dict, or a JSON value (a literal)."""
        if isinstance(value, Expr):
            out: dict[str, Any] = {"op": value.op}
            for key, operand in value.operands.items():
                sub = f"{field}.{key}"
                if key in ("path", "value"):
                    out[key] = self.json(operand, sub, node)
                elif key == "args" and isinstance(operand, list):
                    out[key] = [self.expression(arg, f"{sub}[{i}]", node) for i, arg in enumerate(operand)]
                else:
                    out[key] = self.expression(operand, sub, node)
            return out
        if isinstance(value, Mapping) and "op" in value:
            return self.json(value, field, node)
        if callable(value) and not isinstance(value, (GraphNode,)):
            self.unserializable(
                field, node, "a closure is not a graph expression; build it from ref/eq/and_/… so it can be serialized and checked"
            )
            return None
        return {"op": "literal", "value": self.json(value, f"{field}.value", node)}

    def bindings(self, value: Any, field: str, node: str) -> Any:
        if not isinstance(value, Mapping):
            return self.json(value, field, node)
        return {name: self.expression(binding, f"{field}.{name}", node) for name, binding in value.items()}

    def node(self, value: Any, field: str) -> Any:
        if not isinstance(value, GraphNode):
            if callable(value):
                self.unserializable(field, None, "a closure is not a node; build nodes with the graph constructors")
                return None
            return self.json(value, field, None)
        node_id = value.id
        if value.position is not None:
            x, y = value.position
            self.positions[node_id] = {"x": x, "y": y}
        if value.collapsed:
            self.collapsed.append(node_id)
        out: dict[str, Any] = {"kind": value.kind, "id": node_id}
        for key, raw in value.fields.items():
            sub = f"{field}.{key}"
            if key in ("steps", "branches"):
                out[key] = [self.node(child, f"{sub}[{i}]") for i, child in enumerate(raw)] if isinstance(raw, list) else self.json(raw, sub, node_id)
            elif key in ("body", "whenTrue", "whenFalse"):
                out[key] = self.node(raw, sub)
            elif key == "input":
                out[key] = self.bindings(raw, sub, node_id)
            elif key == "prompt":
                # A string is a fixed prompt; an expression computes one.
                out[key] = self.expression(raw, sub, node_id) if isinstance(raw, Expr) else self.json(raw, sub, node_id)
            elif key == "until" and value.kind == "wait":
                out[key] = self.wait_condition(raw, sub, node_id)
            elif key in ("test", "items", "until"):
                out[key] = self.expression(raw, sub, node_id)
            elif key == "carried":
                out[key] = [
                    {
                        "name": self.json(item.get("name"), f"{sub}[{i}].name", node_id),
                        "initial": self.expression(item.get("initial"), f"{sub}[{i}].initial", node_id),
                        "next": self.expression(item.get("next"), f"{sub}[{i}].next", node_id),
                    }
                    for i, item in enumerate(raw)
                ]
            elif key == "interpreter":
                continue  # Not a node field: it becomes the pinned asset's interpreter.
            else:
                out[key] = self.json(raw, sub, node_id)
        if value.kind == "script" and isinstance(value.fields.get("asset"), str):
            self.scripts.append(
                {
                    "path": value.fields["asset"],
                    "interpreter": value.fields.get("interpreter"),
                    "field": f"{field}.asset",
                    "node": node_id,
                }
            )
        return out

    def wait_condition(self, raw: Any, field: str, node: str) -> Any:
        if not isinstance(raw, Mapping):
            return self.json(raw, field, node)
        return {
            key: self.expression(value, f"{field}.{key}", node)
            if key in ("at", "correlation")
            else self.json(value, f"{field}.{key}", node)
            for key, value in raw.items()
        }

    def pin_assets(
        self, explicit: Sequence[Mapping[str, Any]] | None, asset_root: str | os.PathLike[str] | None
    ) -> tuple[list[Any], dict[str, bytes]]:
        """The definition's asset references: the explicit ones, then one per
        script asset they do not list, pinned by the digest of its bytes.
        Every asset is read with the SDK's :func:`read_script_asset` — the
        reader :func:`pin_script_asset` uses — so a path, or a symlink on it,
        that leads out of ``asset_root`` is never read: a script asset that
        cannot be read is ``asset_unavailable`` at its node, and a listed asset
        that cannot be read is absent from the bundle, which the validator
        reports. (``pin_script_asset`` itself is not called: it builds an
        operation's inline asset and raises on an interpreter it cannot infer or
        non-UTF-8 bytes, which the validator reports here as ``asset_invalid``
        diagnostics at the node and field.)"""
        refs: list[Any] = [] if explicit is None else self.json(list(explicit), "assets", None)
        listed = {ref.get("path") for ref in refs if isinstance(ref, Mapping)}
        pinned: dict[str, bytes] = {}

        def read(path: str) -> bytes | str:
            if asset_root is None:
                return "no asset_root was given"
            try:
                return read_script_asset(path, asset_root=asset_root)
            except ScriptAssetError as error:
                return str(error)

        for path in listed:
            if isinstance(path, str):
                content = read(path)
                if isinstance(content, bytes):
                    pinned[path] = content
        for item in self.scripts:
            path = item["path"]
            if path in listed:
                continue
            content = read(path)
            if isinstance(content, str):
                self.diagnostics.append(
                    {
                        "code": "asset_unavailable",
                        "field": item["field"],
                        "node": item["node"],
                        "message": f"script asset '{path}' cannot be pinned: {content}",
                    }
                )
                continue
            ref: dict[str, Any] = {"path": path, "digest": "sha256:" + hashlib.sha256(content).hexdigest()}
            interpreter = item["interpreter"]
            if interpreter is not None and interpreter != infer_script_interpreter(path):
                ref["interpreter"] = interpreter
            refs.append(ref)
            listed.add(path)
            pinned[path] = content
        return refs, pinned
