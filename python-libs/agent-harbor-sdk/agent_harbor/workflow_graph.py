# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Validation, normalization and canonical serialization of workflow-graph
definitions (``WorkflowDefinition``, schema version 1) —
``specs/Graph-Workflows.md`` §"Graph validation", milestone GW3.

The server's validator (``crates/ah-rest-api-contract/src/workflow_graph.rs``)
is the authority: it decides what runs. This module is a port of its rules
(the TypeScript SDK carries another, ``js-libs/sdk/src/workflow-graph.ts``),
so a builder program (:mod:`agent_harbor.graph`) sees the same diagnostics —
code, field, node — before it sends anything. All three are held to one
answer per document by the shared golden fixtures
(``crates/ah-rest-api-contract/tests/fixtures/workflow-graphs/``). Keep the
functions here in the same order and shape as the Rust ones.

One asymmetry is deliberate: a declared JSON Schema is checked here only for
being schema-shaped (an object or a boolean). Compiling it is the server's,
because the server owns the dialect.

:func:`canonical_workflow_definition` produces exactly the bytes the server's
``WorkflowDefinition::canonical_json`` produces for the same definition —
every number in ECMAScript's ``Number.prototype.toString`` form
(:func:`format_number`, RFC 8785 §3.2.2.3) — so the digest an author computes
is the definition's execution identity. Layout is serialized separately
(:func:`canonical_workflow_layout`).
"""

from __future__ import annotations

import decimal
import hashlib
import math
import re
from collections.abc import Mapping
from typing import Any

WORKFLOW_NODE_KINDS = (
    "session",
    "script",
    "workflow",
    "action",
    "observe",
    "sequence",
    "condition",
    "parallel",
    "forEach",
    "wait",
    "repeatUntil",
    "extension",
)
EXPRESSION_OPERATORS = (
    "ref",
    "literal",
    "eq",
    "ne",
    "lt",
    "le",
    "gt",
    "ge",
    "and",
    "or",
    "not",
    "exists",
    "length",
)
SUB_SESSION_ROLES = (
    "implementation",
    "coordinator",
    "reviewer",
    "supervisor",
    "research",
    "planning",
    "synthesizer",
)
SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS = (1,)
WORKFLOW_GRAPH_SCHEMA_VERSION = 1

WORKFLOW_GRAPH_MAX_NODES = 512
WORKFLOW_GRAPH_MAX_DEPTH = 32
MAX_EXPRESSION_DEPTH = 32
MAX_NODE_ID_LEN = 64
#: The largest 64-bit count a definition may carry: exact in every SDK language.
MAX_SAFE_COUNT = 9_007_199_254_740_991
_MAX_IDENTIFIER_LEN = 200
_MAX_REGISTERED_NAME_LEN = 100
_MAX_DESCRIPTION_CHARS = 2000
_MAX_QUESTION_CHARS = 4000
_MAX_WAIT_TIMEOUT_SECONDS = 366 * 24 * 60 * 60
_MAX_ASSET_PATH_LEN = 512
_MAX_SCRIPT_ASSET_BYTES = 128 * 1024
_U32_MAX = 4_294_967_295
_U16_MAX = 65_535
_SCRIPT_INTERPRETERS = ("node", "python", "bash", "sh")

_OPERATION_KINDS = ("session", "script", "workflow", "action", "observe")
_CONTROL_KINDS = ("sequence", "condition", "parallel", "forEach", "repeatUntil")
_RESERVED_ROOTS = ("input", "state")

#: Every diagnostic code, in Rust ``GraphDiagnosticCode::ALL`` order.
GRAPH_DIAGNOSTIC_CODES = (
    "unsupported_schema_version",
    "unsupported_node_kind",
    "unsupported_operator",
    "malformed",
    "invalid_identifier",
    "duplicate_id",
    "schema_invalid",
    "asset_invalid",
    "asset_unavailable",
    "limit_exceeded",
    "unknown_reference",
    "reference_out_of_scope",
    "dependency_cycle",
    "unknown_port",
    "type_mismatch",
    "constant_test",
    "unknown_coerced",
    "unserializable",
    "layout_invalid",
)


def default_workflow_graph_contract() -> dict[str, list[Any]]:
    """This SDK's own ``contracts.workflowGraph``."""
    return {
        "schemaVersions": list(SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS),
        "nodeKinds": list(WORKFLOW_NODE_KINDS),
        "expressionOperators": list(EXPRESSION_OPERATORS),
    }


def sort_diagnostics(diagnostics: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Sort by field, then code — the order every implementation returns."""
    diagnostics.sort(key=lambda d: (d["field"], d["code"]))
    return diagnostics


# ---------------------------------------------------------------------------
# JSON helpers and alphabets
# ---------------------------------------------------------------------------


def _is_object(value: Any) -> bool:
    return isinstance(value, Mapping)


def _as_u64(value: Any) -> int | None:
    """Rust ``Value::as_u64``: a non-negative JSON integer (never a bool)."""
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        return None
    return value


def _integer_in(value: Any, low: int, high: int) -> bool:
    n = _as_u64(value)
    return n is not None and low <= n <= high


def _join(base: str, key: str) -> str:
    return key if base == "" else f"{base}.{key}"


def _index(base: str, i: int) -> str:
    return f"{base}[{i}]"


_NODE_ID = re.compile(r"[A-Za-z][A-Za-z0-9_-]*")
_BINDING_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_-]*")
_DOTTED_SEGMENT = re.compile(r"[A-Za-z0-9_-]+")
_IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/@-]*")
_REGISTERED_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
_SHA256 = re.compile(r"sha256:[0-9a-f]{64}")
_FEATURE_SEGMENT = re.compile(r"[A-Za-z0-9_]+")
_DIGITS = re.compile(r"[0-9]+")

#: Rust's ``char::is_whitespace`` (Unicode White_Space).
_WHITE_SPACE = frozenset(
    [0x9, 0xA, 0xB, 0xC, 0xD, 0x20, 0x85, 0xA0, 0x1680, *range(0x2000, 0x200B), 0x2028, 0x2029, 0x202F, 0x205F, 0x3000]
)


def _full(pattern: re.Pattern[str], value: str) -> bool:
    return pattern.fullmatch(value) is not None


def _is_blank(text: str) -> bool:
    return all(ord(ch) in _WHITE_SPACE for ch in text)


def _is_node_id(value: str) -> bool:
    return _full(_NODE_ID, value) and len(value) <= MAX_NODE_ID_LEN and value not in _RESERVED_ROOTS


def _is_binding_name(value: str) -> bool:
    return _full(_BINDING_NAME, value) and len(value) <= MAX_NODE_ID_LEN


def _is_dotted_path(value: str) -> bool:
    return value != "" and all(_full(_DOTTED_SEGMENT, s) for s in value.split("."))


def _is_identifier(value: str) -> bool:
    return _full(_IDENTIFIER, value) and len(value) <= _MAX_IDENTIFIER_LEN and ".." not in value


def _is_registered_name(value: str) -> bool:
    return _full(_REGISTERED_NAME, value) and len(value) <= _MAX_REGISTERED_NAME_LEN


def _is_feature_name(value: str) -> bool:
    parts = value.split(".")
    return len(parts) == 2 and all(_full(_FEATURE_SEGMENT, p) for p in parts)


def _is_control(ch: str) -> bool:
    c = ord(ch)
    return c <= 0x1F or 0x7F <= c <= 0x9F


def _is_asset_path(path: str) -> bool:
    segments_ok = all(s not in ("", ".", "..") for s in path.split("/"))
    characters_ok = all(not _is_control(ch) and ch != "\\" for ch in path)
    try:
        length = len(path.encode("utf-8"))
    except UnicodeEncodeError:
        return False
    return path != "" and length <= _MAX_ASSET_PATH_LEN and segments_ok and characters_ok


def _infer_interpreter(path: str) -> str | None:
    if "." not in path:
        return None
    return {"mjs": "node", "js": "node", "cjs": "node", "py": "python", "sh": "bash", "bash": "bash"}.get(
        path.rsplit(".", 1)[1]
    )


def _is_canonical_version_req(value: str) -> bool:
    if value == "*":
        return True
    for comparator in value.split(", "):
        op = next((o for o in ("^", "~", ">=", "<=", ">", "<", "=") if comparator.startswith(o)), None)
        if op is None:
            return False
        parts = comparator[len(op) :].split(".")
        if not 1 <= len(parts) <= 3:
            return False
        for part in parts:
            if part == "" or not _full(_DIGITS, part) or (len(part) > 1 and part.startswith("0")) or len(part) > 15:
                return False
    return True


# ---------------------------------------------------------------------------
# Entry points
# ---------------------------------------------------------------------------


def validate_workflow_definition(raw: Any, context: Mapping[str, Any] | None = None) -> list[dict[str, Any]]:
    """Validate a raw definition document. An empty result means it is valid.

    ``context`` may carry ``contract`` (the negotiated ``contracts.workflowGraph``),
    ``limits`` (``{"nodes", "depth"}``) and ``assets`` (asset path → ``bytes``
    or UTF-8 ``str``); each defaults to this SDK's own.
    """
    raw, numbers = _normalize_numbers(raw)
    if numbers:
        return sort_diagnostics(numbers)
    checker = _Checker(context or {})
    checker.check_definition(raw)
    if not checker.diagnostics:
        _semantics(raw, checker.nodes, checker.diagnostics)
    return sort_diagnostics(checker.diagnostics)


def _is_interoperable_number(value: int | float) -> bool:
    """Rust ``is_interoperable_number``: a finite double, and — when its value
    is an integer — within ±(2^53 − 1), where every integer is a distinct
    double (I-JSON, RFC 7493 §2.2,
    https://www.rfc-editor.org/rfc/rfc7493#section-2.2)."""
    if isinstance(value, int):
        return abs(value) <= MAX_SAFE_COUNT
    return math.isfinite(value) and (not value.is_integer() or abs(value) <= MAX_SAFE_COUNT)


def _normalize_numbers(raw: Any) -> tuple[Any, list[dict[str, Any]]]:
    """Phase 0 (Rust ``normalize_numbers``): refuse every number a double
    cannot hold exactly — an integer beyond ±(2^53 − 1), which JavaScript
    would read as a different number, or a non-finite float (``json.loads``
    accepts ``1e400`` and ``NaN``) — as ``malformed`` at its field, attributed
    to the innermost node as the structural pass attributes it; those are then
    the only diagnostics. Otherwise return a copy in which every integral float
    (``12.0``, ``-0.0``) is the ``int`` it denotes, as JavaScript reads it, so
    ``5.0`` is a count. Iterative, so a deep document cannot exhaust the
    recursion limit."""
    diagnostics: list[dict[str, Any]] = []
    if not _is_object(raw):
        return raw, diagnostics
    out: dict[str, Any] = {}
    # (value, field, owning node id, whether it sits in a node slot, setter)
    stack: list[tuple[Any, str, str | None, bool, Any]] = []

    def setter(container: Any, key: Any) -> Any:
        def assign(value: Any) -> None:
            container[key] = value

        return assign

    for key, value in raw.items():
        stack.append((value, key, None, key == "body", setter(out, key)))
    while stack:
        value, field, owner, node_slot, assign = stack.pop()
        if isinstance(value, bool) or value is None or isinstance(value, str):
            assign(value)
        elif isinstance(value, (int, float)):
            if not _is_interoperable_number(value):
                diagnostic = {
                    "code": "malformed",
                    "field": field,
                    "message": f"{value!r} is not exactly representable in every SDK: a definition's "
                    "integers are at most 2^53 - 1 in magnitude (I-JSON, RFC 7493)",
                }
                if owner is not None:
                    diagnostic["node"] = owner
                diagnostics.append(diagnostic)
                assign(value)
            elif isinstance(value, float) and value.is_integer():
                assign(int(value))
            else:
                assign(value)
        elif isinstance(value, (list, tuple)):
            copy: list[Any] = [None] * len(value)
            assign(copy)
            for i, item in enumerate(value):
                stack.append((item, _index(field, i), owner, False, setter(copy, i)))
        elif _is_object(value):
            obj: dict[str, Any] = {}
            assign(obj)
            if node_slot:
                node_id = value.get("id") if isinstance(value.get("id"), str) else None
                kind = value.get("kind") if isinstance(value.get("kind"), str) else ""
                children = _raw_children_of(kind, value)
                child_keys = {suffix.split("[")[0] for suffix, _ in children}
                for key, item in value.items():
                    if key in child_keys:
                        # Copied here; its node children are walked below.
                        if isinstance(item, list):
                            copy = [None] * len(item)
                            obj[key] = copy
                            for i, child in enumerate(item):
                                stack.append((child, _join(field, _index(key, i)), node_id, True, setter(copy, i)))
                        else:
                            stack.append((item, _join(field, key), node_id, True, setter(obj, key)))
                    else:
                        stack.append((item, _join(field, key), node_id, False, setter(obj, key)))
            else:
                for key, item in value.items():
                    stack.append((item, _join(field, key), owner, False, setter(obj, key)))
        else:
            # Not a JSON value (a builder reports these as `unserializable`);
            # the structural pass reports whatever it finds.
            assign(value)
    return out, diagnostics


def validate_workflow_layout(definition: Any, layout: Any) -> list[dict[str, Any]]:
    """Validate a layout against the (valid) definition it lays out."""
    kinds: dict[str, str] = {}
    if _is_object(definition) and "body" in definition:
        _collect_kinds(definition["body"], kinds, 0)
    diagnostics: list[dict[str, Any]] = []

    def push(code: str, field: str, message: str) -> None:
        diagnostics.append({"code": code, "field": field, "message": message})

    if not _is_object(layout):
        push("malformed", "", "a layout must be an object")
        return diagnostics
    for key, value in layout.items():
        if key == "nodes":
            if not _is_object(value):
                push("malformed", "nodes", "must be an object of node id to position")
                continue
            for node_id, position in value.items():
                field = _join("nodes", node_id)
                if node_id not in kinds:
                    push("layout_invalid", field, f"the definition has no node '{node_id}'")
                _check_position(position, field, push)
        elif key == "collapsed":
            if not isinstance(value, list):
                push("malformed", "collapsed", "must be an array of node ids")
                continue
            seen: set[str] = set()
            for i, node_id in enumerate(value):
                field = _index("collapsed", i)
                if not isinstance(node_id, str):
                    push("malformed", field, "must be a node id")
                    continue
                if node_id in seen:
                    push("malformed", field, f"'{node_id}' is collapsed twice")
                    continue
                seen.add(node_id)
                kind = kinds.get(node_id)
                if kind is None:
                    push("layout_invalid", field, f"the definition has no node '{node_id}'")
                elif kind not in _CONTROL_KINDS:
                    push("layout_invalid", field, f"'{node_id}' is a {kind} node, which has no body to collapse")
        else:
            push("malformed", key, f"unknown field '{key}'")
    return sort_diagnostics(diagnostics)


def _is_finite_double(value: int | float) -> bool:
    try:
        return math.isfinite(float(value))
    except OverflowError:
        return False


def _check_position(position: Any, field: str, push: Any) -> None:
    if not _is_object(position):
        push("malformed", field, "a position must be an object {x, y}")
        return
    for axis in ("x", "y"):
        if axis not in position:
            push("malformed", _join(field, axis), "is required")
        elif isinstance(position[axis], bool) or not isinstance(position[axis], (int, float)):
            push("malformed", _join(field, axis), "must be a number")
        elif not _is_finite_double(position[axis]):
            # A coordinate is an `f64`: `json.loads` reads `1e400` as inf (and
            # a long integer literal may not fit a double); serde_json refuses
            # both at parse time.
            push("malformed", _join(field, axis), "must be a finite number")
    for key in position:
        if key not in ("x", "y"):
            push("malformed", _join(field, key), f"unknown field '{key}'")


def _collect_kinds(node: Any, kinds: dict[str, str], depth: int) -> None:
    if depth > WORKFLOW_GRAPH_MAX_DEPTH or not _is_object(node):
        return
    node_id, kind = node.get("id"), node.get("kind")
    if not isinstance(node_id, str) or not isinstance(kind, str):
        return
    kinds.setdefault(node_id, kind)
    for _, child in _raw_children_of(kind, node):
        _collect_kinds(child, kinds, depth + 1)


# ---------------------------------------------------------------------------
# Phase 1: structure
# ---------------------------------------------------------------------------

_NODE_FIELDS: dict[str, tuple[tuple[str, ...], tuple[str, ...]]] = {
    "session": (("kind", "id", "role", "prompt", "input", "outputSchema", "requires", "tier"), ("id", "role", "prompt")),
    "script": (("kind", "id", "asset", "description", "input", "outputSchema"), ("id", "asset")),
    "workflow": (("kind", "id", "workflow", "input", "outputSchema"), ("id", "workflow")),
    "action": (("kind", "id", "action", "input", "outputSchema"), ("id", "action")),
    "observe": (("kind", "id", "observation", "input", "outputSchema"), ("id", "observation")),
    "sequence": (("kind", "id", "steps"), ("id", "steps")),
    "condition": (("kind", "id", "test", "whenTrue", "whenFalse"), ("id", "test")),
    "parallel": (("kind", "id", "branches", "join"), ("id", "branches", "join")),
    "forEach": (
        ("kind", "id", "items", "as", "itemKey", "body", "maxConcurrency"),
        ("id", "items", "as", "itemKey", "body"),
    ),
    "wait": (("kind", "id", "until", "timeoutSeconds"), ("id", "until")),
    "repeatUntil": (
        ("kind", "id", "body", "until", "maxIterations", "carried"),
        ("id", "body", "until", "maxIterations"),
    ),
    "extension": (("kind", "id", "extension", "version", "payload"), ("id", "extension", "version")),
}


def _raw_children_of(kind: str, node: Mapping[str, Any]) -> list[tuple[str, Any]]:
    out: list[tuple[str, Any]] = []

    def listed(key: str) -> None:
        items = node.get(key)
        if isinstance(items, list):
            out.extend((_index(key, i), item) for i, item in enumerate(items))

    if kind == "sequence":
        listed("steps")
    elif kind == "parallel":
        listed("branches")
    elif kind == "condition":
        for key in ("whenTrue", "whenFalse"):
            if _is_object(node.get(key)):
                out.append((key, node[key]))
    elif kind in ("forEach", "repeatUntil"):
        if _is_object(node.get("body")):
            out.append(("body", node["body"]))
    return out


class _NodeEntry:
    __slots__ = ("id", "kind", "field", "raw", "parent", "slot", "children")

    def __init__(self, node_id: str, kind: str, field: str, raw: Mapping[str, Any], parent: int | None, slot: int):
        self.id = node_id
        self.kind = kind
        self.field = field
        self.raw = raw
        self.parent = parent
        self.slot = slot
        self.children: list[int] = []


class _Checker:
    def __init__(self, context: Mapping[str, Any]):
        self.contract = context.get("contract") or default_workflow_graph_contract()
        self.limits = context.get("limits") or {"nodes": WORKFLOW_GRAPH_MAX_NODES, "depth": WORKFLOW_GRAPH_MAX_DEPTH}
        self.bundle = context.get("assets")
        self.diagnostics: list[dict[str, Any]] = []
        self.nodes: list[_NodeEntry] = []
        self.first_by_id: dict[str, int] = {}
        self.node_count = 0
        self.max_depth = self.limits["depth"]
        self.max_iterations: int | None = None
        self.max_concurrency: int | None = None
        self.assets: dict[str, bool] = {}
        self.current: str | None = None

    def report(self, code: str, field: str, message: str) -> None:
        diagnostic = {"code": code, "field": field, "message": message}
        if self.current is not None:
            diagnostic["node"] = self.current
        self.diagnostics.append(diagnostic)

    def malformed(self, field: str, message: str) -> None:
        self.report("malformed", field, message)

    def check_keys(self, obj: Mapping[str, Any], base: str, allowed: tuple[str, ...], required: tuple[str, ...]) -> None:
        for key in obj:
            if key not in allowed:
                self.malformed(_join(base, key), f"unknown field '{key}'")
        for key in required:
            if key not in obj:
                self.malformed(_join(base, key), "is required")

    def check_definition(self, raw: Any) -> None:
        if not _is_object(raw):
            self.malformed("", "a workflow definition must be a JSON object")
            return
        if "schemaVersion" not in raw:
            self.malformed("schemaVersion", "is required")
            return
        version = _as_u64(raw["schemaVersion"])
        if version is None:
            self.malformed("schemaVersion", "must be an integer")
            return
        readable = version in SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS and version in self.contract["schemaVersions"]
        if not readable:
            supported = [v for v in SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS if v in self.contract["schemaVersions"]]
            self.report(
                "unsupported_schema_version",
                "schemaVersion",
                f"schemaVersion {version} is not supported; supported: [{', '.join(map(str, supported))}]",
            )
            return
        self.check_keys(
            raw,
            "",
            ("id", "schemaVersion", "description", "inputSchema", "outputSchema", "body", "output", "assets", "policies"),
            ("id", "body"),
        )
        if "id" in raw:
            if not isinstance(raw["id"], str):
                self.malformed("id", "must be a string")
            elif not _is_identifier(raw["id"]):
                self.report(
                    "invalid_identifier",
                    "id",
                    "a definition id is 1..=200 characters of [A-Za-z0-9._:/@-], starting with a letter or digit, "
                    "with no '..'",
                )
        if "description" in raw:
            self.check_text("description", raw["description"], _MAX_DESCRIPTION_CHARS, False)
        for key in ("inputSchema", "outputSchema"):
            if key in raw:
                self.check_schema(key, raw[key])
        if "policies" in raw:
            self.check_policies(raw["policies"])
        if "assets" in raw:
            self.check_assets(raw["assets"])
        if "output" in raw:
            self.check_expression("output", raw["output"], 1)
        if "body" in raw:
            self.check_node(raw["body"], "body", 1, None, 0)
        if self.node_count > self.limits["nodes"]:
            self.current = None
            self.report(
                "limit_exceeded",
                "body",
                f"the definition has {self.node_count} nodes; the limit is {self.limits['nodes']}",
            )

    def check_text(self, field: str, value: Any, max_chars: float, non_blank: bool) -> None:
        if not isinstance(value, str):
            self.malformed(field, "must be a string")
        elif len(value) > max_chars:
            self.malformed(field, f"must be at most {max_chars} characters")
        elif non_blank and _is_blank(value):
            self.malformed(field, "must not be blank")

    def check_registered_name(self, field: str, value: Any) -> None:
        if not isinstance(value, str):
            self.malformed(field, "must be a string")
        elif not _is_registered_name(value):
            self.malformed(
                field,
                f"must be a registered name: 1..={_MAX_REGISTERED_NAME_LEN} characters of [A-Za-z0-9._-], "
                "starting with a letter or digit",
            )

    def check_schema(self, field: str, schema: Any) -> None:
        if not _is_object(schema) and not isinstance(schema, bool):
            self.report("schema_invalid", field, "a JSON Schema must be an object (or a boolean)")

    def check_positive(self, field: str, value: Any, maximum: int) -> int | None:
        if _integer_in(value, 1, maximum):
            return value
        self.malformed(field, f"must be an integer in 1..={maximum}")
        return None

    def check_policies(self, policies: Any) -> None:
        if not _is_object(policies):
            self.malformed("policies", "must be an object")
            return
        self.check_keys(policies, "policies", ("completion", "resources"), ())
        if "resources" in policies:
            resources = policies["resources"]
            if not _is_object(resources):
                self.malformed("policies.resources", "must be an object")
            else:
                self.check_keys(
                    resources,
                    "policies.resources",
                    ("maxIterations", "maxConcurrency", "maxDurationSeconds", "maxDepth", "maxCostTokens"),
                    (),
                )
                if "maxIterations" in resources:
                    self.max_iterations = self.check_positive(
                        "policies.resources.maxIterations", resources["maxIterations"], _U32_MAX
                    )
                if "maxConcurrency" in resources:
                    self.max_concurrency = self.check_positive(
                        "policies.resources.maxConcurrency", resources["maxConcurrency"], _U32_MAX
                    )
                if "maxDepth" in resources:
                    depth = self.check_positive("policies.resources.maxDepth", resources["maxDepth"], _U32_MAX)
                    if depth is not None:
                        self.max_depth = min(self.max_depth, depth)
                for key in ("maxDurationSeconds", "maxCostTokens"):
                    if key in resources:
                        self.check_positive(_join("policies.resources", key), resources[key], MAX_SAFE_COUNT)
        if "completion" in policies:
            field = "policies.completion"
            completion = policies["completion"]
            if not _is_object(completion):
                self.malformed(field, "must be an object")
                return
            kind = completion.get("kind")
            if kind == "outputPredicate":
                self.check_keys(completion, field, ("kind", "predicate"), ("predicate",))
                if "predicate" in completion:
                    self.check_expression(_join(field, "predicate"), completion["predicate"], 1)
            elif kind == "commandGate":
                self.check_keys(completion, field, ("kind", "gate"), ("gate",))
                if "gate" in completion:
                    self.check_registered_name(_join(field, "gate"), completion["gate"])
            else:
                self.malformed(_join(field, "kind"), "must be 'outputPredicate' or 'commandGate'")

    def check_assets(self, assets: Any) -> None:
        if not isinstance(assets, list):
            self.malformed("assets", "must be an array")
            return
        for i, asset in enumerate(assets):
            base = _index("assets", i)
            if not _is_object(asset):
                self.malformed(base, "an asset reference must be an object")
                continue
            self.check_keys(
                asset,
                base,
                ("path", "digest", "interpreter", "adapterVersion", "requiredCapabilities"),
                ("path", "digest"),
            )
            interpreter_ok = True
            explicit = "interpreter" in asset
            if explicit and asset["interpreter"] not in _SCRIPT_INTERPRETERS:
                interpreter_ok = False
                self.report("asset_invalid", _join(base, "interpreter"), "must be one of node, python, bash, sh")
            if "adapterVersion" in asset:
                self.check_text(_join(base, "adapterVersion"), asset["adapterVersion"], _MAX_REGISTERED_NAME_LEN, True)
            if "requiredCapabilities" in asset:
                field = _join(base, "requiredCapabilities")
                capabilities = asset["requiredCapabilities"]
                if not isinstance(capabilities, list):
                    self.malformed(field, "must be an array of feature names")
                else:
                    seen: set[str] = set()
                    for j, capability in enumerate(capabilities):
                        f = _index(field, j)
                        if isinstance(capability, str) and _is_feature_name(capability):
                            if capability in seen:
                                self.malformed(f, f"'{capability}' is listed twice")
                            else:
                                seen.add(capability)
                        else:
                            self.malformed(f, "must be a feature name '<group>.<name>'")
            digest = asset.get("digest")
            if "digest" in asset and not (isinstance(digest, str) and _full(_SHA256, digest)):
                self.report("asset_invalid", _join(base, "digest"), "must be 'sha256:' and 64 lowercase hex digits")
            if "path" not in asset:
                continue
            path_field = _join(base, "path")
            path = asset["path"]
            if not isinstance(path, str):
                self.report("asset_invalid", path_field, "must be a string")
                continue
            if not _is_asset_path(path):
                self.report(
                    "asset_invalid",
                    path_field,
                    "must be a relative '/'-separated path of at most 512 bytes with no empty, '.' or '..' segment",
                )
                continue
            if path in self.assets:
                self.report("asset_invalid", path_field, f"asset '{path}' is listed twice")
                continue
            self.assets[path] = interpreter_ok and (explicit or _infer_interpreter(path) is not None)
            if self.bundle is not None:
                content = self.bundle.get(path)
                if content is None:
                    self.report("asset_unavailable", path_field, f"the asset bundle has no '{path}'")
                    continue
                data = content.encode("utf-8") if isinstance(content, str) else bytes(content)
                if len(data) > _MAX_SCRIPT_ASSET_BYTES:
                    self.report(
                        "limit_exceeded",
                        path_field,
                        f"asset '{path}' is {len(data)} bytes; the limit is {_MAX_SCRIPT_ASSET_BYTES}",
                    )
                    continue
                try:
                    data.decode("utf-8")
                except UnicodeDecodeError:
                    self.report("asset_invalid", path_field, f"asset '{path}' is not UTF-8 text")
                    continue
                actual = "sha256:" + hashlib.sha256(data).hexdigest()
                if isinstance(digest, str) and _full(_SHA256, digest) and digest != actual:
                    self.report(
                        "asset_unavailable",
                        _join(base, "digest"),
                        f"asset '{path}' hashes to {actual}, not the pinned digest",
                    )

    def check_node(self, raw: Any, field: str, depth: int, parent: int | None, slot: int) -> None:
        self.node_count += 1
        outer = self.current
        if not _is_object(raw):
            self.malformed(field, "a node must be a JSON object")
            return
        raw_id = raw.get("id") if isinstance(raw.get("id"), str) else None
        self.current = raw_id
        self.check_node_body(raw, field, depth, parent, slot, raw_id)
        self.current = outer

    def check_node_body(
        self, obj: Mapping[str, Any], field: str, depth: int, parent: int | None, slot: int, raw_id: str | None
    ) -> None:
        if depth > self.max_depth:
            self.report("limit_exceeded", field, f"nodes nest {depth} deep here; the limit is {self.max_depth}")
            return
        if "kind" not in obj:
            self.malformed(_join(field, "kind"), "is required")
            return
        kind = obj["kind"]
        if not isinstance(kind, str):
            self.malformed(_join(field, "kind"), "must be a string")
            return
        if kind not in WORKFLOW_NODE_KINDS or kind not in self.contract["nodeKinds"]:
            self.report(
                "unsupported_node_kind",
                _join(field, "kind"),
                f"node kind '{kind}' is not supported; supported: [{', '.join(self.contract['nodeKinds'])}]",
            )
            return
        allowed, required = _NODE_FIELDS[kind]
        self.check_keys(obj, field, allowed, required)
        entry_index: int | None = None
        if "id" in obj:
            if raw_id is None:
                self.malformed(_join(field, "id"), "must be a string")
            elif not _is_node_id(raw_id):
                self.report(
                    "invalid_identifier",
                    _join(field, "id"),
                    f"a node id is 1..={MAX_NODE_ID_LEN} characters of [A-Za-z0-9_-] starting with a letter, "
                    "and not 'input' or 'state'",
                )
            elif raw_id in self.first_by_id:
                self.report("duplicate_id", _join(field, "id"), f"node id '{raw_id}' is already used")
            else:
                entry_index = len(self.nodes)
                self.first_by_id[raw_id] = entry_index
                self.nodes.append(_NodeEntry(raw_id, kind, field, obj, parent, slot))
                if parent is not None:
                    self.nodes[parent].children.append(entry_index)
        self.check_kind_fields(kind, obj, field)
        for child_slot, (suffix, child) in enumerate(_raw_children_of(kind, obj)):
            self.check_node(child, _join(field, suffix), depth + 1, entry_index, child_slot)

    def check_kind_fields(self, kind: str, obj: Mapping[str, Any], field: str) -> None:
        def at(key: str) -> str:
            return _join(field, key)

        if "input" in obj:
            self.check_bindings(at("input"), obj["input"])
        if "outputSchema" in obj:
            self.check_schema(at("outputSchema"), obj["outputSchema"])
        if kind == "session":
            if "role" in obj and obj["role"] not in SUB_SESSION_ROLES:
                self.malformed(at("role"), f"must be one of {', '.join(SUB_SESSION_ROLES)}")
            # A fixed prompt, or an expression computing one (`SessionPrompt`
            # in the contract crate); its type is checked with the references.
            if "prompt" in obj:
                if _is_object(obj["prompt"]):
                    self.check_expression(at("prompt"), obj["prompt"], 1)
                else:
                    self.check_text(at("prompt"), obj["prompt"], math.inf, True)
            if "tier" in obj:
                self.check_text(at("tier"), obj["tier"], _MAX_REGISTERED_NAME_LEN, True)
            if "requires" in obj:
                self.check_requires(at("requires"), obj["requires"])
        elif kind == "script":
            if "description" in obj:
                self.check_text(at("description"), obj["description"], _MAX_DESCRIPTION_CHARS, False)
            if "asset" in obj:
                path = obj["asset"]
                if not isinstance(path, str):
                    self.malformed(at("asset"), "must be an asset path")
                elif path not in self.assets:
                    self.report("asset_unavailable", at("asset"), f"the definition lists no asset '{path}'")
                elif not self.assets[path]:
                    self.report(
                        "asset_invalid", at("asset"), f"asset '{path}' names no interpreter and its extension implies none"
                    )
        elif kind == "workflow":
            if "workflow" in obj:
                base = at("workflow")
                reference = obj["workflow"]
                if not _is_object(reference):
                    self.malformed(base, "must be an object {name, revision}")
                else:
                    self.check_keys(reference, base, ("name", "revision"), ("name", "revision"))
                    if "name" in reference:
                        self.check_registered_name(_join(base, "name"), reference["name"])
                    if "revision" in reference:
                        revision = reference["revision"]
                        if not isinstance(revision, str) or not _is_identifier(revision):
                            self.malformed(_join(base, "revision"), "must be a revision identifier of [A-Za-z0-9._:/@-]")
        elif kind == "action":
            if "action" in obj:
                self.check_registered_name(at("action"), obj["action"])
        elif kind == "observe":
            if "observation" in obj:
                self.check_registered_name(at("observation"), obj["observation"])
        elif kind == "sequence":
            if "steps" in obj:
                steps = obj["steps"]
                if not isinstance(steps, list):
                    self.malformed(at("steps"), "must be an array of nodes")
                elif not steps:
                    self.malformed(at("steps"), "must hold at least one step")
        elif kind == "condition":
            if "test" in obj:
                self.check_expression(at("test"), obj["test"], 1)
            for key in ("whenTrue", "whenFalse"):
                if key in obj and not _is_object(obj[key]):
                    self.malformed(at(key), "must be a node")
            if "whenTrue" not in obj and "whenFalse" not in obj:
                self.malformed(at("whenTrue"), "a condition needs a whenTrue or whenFalse branch")
        elif kind == "parallel":
            count: int | None = None
            if "branches" in obj:
                branches = obj["branches"]
                if not isinstance(branches, list):
                    self.malformed(at("branches"), "must be an array of nodes")
                elif not branches:
                    self.malformed(at("branches"), "must hold at least one branch")
                else:
                    count = len(branches)
            if count is not None and self.max_concurrency is not None and count > self.max_concurrency:
                self.report(
                    "limit_exceeded",
                    at("branches"),
                    f"{count} branches exceed the definition's maxConcurrency of {self.max_concurrency}",
                )
            if "join" in obj:
                self.check_join(at("join"), obj["join"], count)
        elif kind == "forEach":
            if "items" in obj:
                self.check_expression(at("items"), obj["items"], 1)
            if "as" in obj:
                name = obj["as"]
                if not isinstance(name, str):
                    self.malformed(at("as"), "must be a string")
                elif not _is_node_id(name):
                    self.report("invalid_identifier", at("as"), "a loop variable is a node-id-shaped name, not 'input' or 'state'")
            if "itemKey" in obj:
                key = obj["itemKey"]
                if not isinstance(key, str) or not _is_dotted_path(key):
                    self.malformed(at("itemKey"), "must be a dotted path inside each item")
            if "maxConcurrency" in obj:
                limit = self.check_positive(at("maxConcurrency"), obj["maxConcurrency"], _U32_MAX)
                if limit is not None and self.max_concurrency is not None and limit > self.max_concurrency:
                    self.report(
                        "limit_exceeded",
                        at("maxConcurrency"),
                        f"exceeds the definition's maxConcurrency of {self.max_concurrency}",
                    )
            if "body" in obj and not _is_object(obj["body"]):
                self.malformed(at("body"), "must be a node")
        elif kind == "wait":
            if "until" in obj:
                self.check_wait_condition(at("until"), obj["until"])
            if "timeoutSeconds" in obj:
                self.check_positive(at("timeoutSeconds"), obj["timeoutSeconds"], _MAX_WAIT_TIMEOUT_SECONDS)
        elif kind == "repeatUntil":
            if "until" in obj:
                self.check_expression(at("until"), obj["until"], 1)
            if "maxIterations" in obj:
                limit = self.check_positive(at("maxIterations"), obj["maxIterations"], _U32_MAX)
                if limit is not None and self.max_iterations is not None and limit > self.max_iterations:
                    self.report(
                        "limit_exceeded",
                        at("maxIterations"),
                        f"exceeds the definition's maxIterations of {self.max_iterations}",
                    )
            if "carried" in obj:
                self.check_carried(at("carried"), obj["carried"])
            if "body" in obj and not _is_object(obj["body"]):
                self.malformed(at("body"), "must be a node")
        elif kind == "extension":
            if "extension" in obj:
                self.check_registered_name(at("extension"), obj["extension"])
            if "version" in obj:
                self.check_text(at("version"), obj["version"], _MAX_REGISTERED_NAME_LEN, True)

    def check_bindings(self, field: str, bindings: Any) -> None:
        if not _is_object(bindings):
            self.malformed(field, "must be an object of binding name to expression")
            return
        for name, expression in bindings.items():
            binding_field = _join(field, name)
            if not _is_binding_name(name):
                self.report(
                    "invalid_identifier",
                    binding_field,
                    "a binding name is 1..=64 characters of [A-Za-z0-9_-] starting with a letter or '_'",
                )
            self.check_expression(binding_field, expression, 1)

    def check_join(self, field: str, policy: Any, branches: int | None) -> None:
        if not _is_object(policy):
            self.malformed(field, "must be an object with a mode")
            return

        def check_on_failed() -> None:
            if "onFailed" in policy and policy["onFailed"] not in ("fail", "exclude"):
                self.malformed(_join(field, "onFailed"), "must be 'fail' or 'exclude'")

        mode = policy.get("mode")
        if mode == "all":
            self.check_keys(policy, field, ("mode", "onFailed"), ())
            check_on_failed()
        elif mode == "any":
            self.check_keys(policy, field, ("mode",), ())
        elif mode == "quorum":
            self.check_keys(policy, field, ("mode", "count", "onFailed"), ("count",))
            check_on_failed()
            if "count" in policy:
                maximum = branches if branches is not None else _U32_MAX
                if not _integer_in(policy["count"], 1, maximum):
                    self.malformed(_join(field, "count"), f"must be an integer in 1..={maximum} (the number of branches)")
        else:
            self.malformed(_join(field, "mode"), "must be 'all', 'any' or 'quorum'")

    def check_wait_condition(self, field: str, until: Any) -> None:
        if not _is_object(until):
            self.malformed(field, "must be an object with an 'on' discriminator")
            return
        on = until.get("on")
        if on == "deadline":
            self.check_keys(until, field, ("on", "at"), ("at",))
            if "at" in until:
                self.check_expression(_join(field, "at"), until["at"], 1)
        elif on == "event":
            self.check_keys(until, field, ("on", "event", "correlation"), ("event",))
            if "event" in until:
                event = until["event"]
                if not isinstance(event, str) or not _is_identifier(event):
                    self.malformed(
                        _join(field, "event"),
                        "must be an event name of [A-Za-z0-9._:/@-], starting with a letter or digit",
                    )
            if "correlation" in until:
                self.check_expression(_join(field, "correlation"), until["correlation"], 1)
        elif on == "operation":
            self.check_keys(until, field, ("on", "node"), ("node",))
            if "node" in until and not isinstance(until["node"], str):
                self.malformed(_join(field, "node"), "must be a node id")
        elif on == "humanResponse":
            self.check_keys(until, field, ("on", "question"), ("question",))
            if "question" in until:
                self.check_text(_join(field, "question"), until["question"], _MAX_QUESTION_CHARS, True)
        else:
            self.malformed(_join(field, "on"), "must be 'deadline', 'event', 'operation' or 'humanResponse'")

    def check_carried(self, field: str, carried: Any) -> None:
        if not isinstance(carried, list):
            self.malformed(field, "must be an array of carried values")
            return
        names: set[str] = set()
        for i, value in enumerate(carried):
            base = _index(field, i)
            if not _is_object(value):
                self.malformed(base, "a carried value must be an object {name, initial, next}")
                continue
            self.check_keys(value, base, ("name", "initial", "next"), ("name", "initial", "next"))
            if "name" in value:
                name = value["name"]
                if not isinstance(name, str):
                    self.malformed(_join(base, "name"), "must be a string")
                elif not _is_node_id(name):
                    self.report(
                        "invalid_identifier", _join(base, "name"), "a carried value's name is node-id-shaped, not 'input' or 'state'"
                    )
                elif name in names:
                    self.report("invalid_identifier", _join(base, "name"), f"carried value '{name}' is declared twice")
                else:
                    names.add(name)
            for key in ("initial", "next"):
                if key in value:
                    self.check_expression(_join(base, key), value[key], 1)

    def check_requires(self, field: str, requires: Any) -> None:
        if not isinstance(requires, list):
            self.malformed(field, "must be an array of feature requirements")
            return
        for i, requirement in enumerate(requires):
            base = _index(field, i)
            if not _is_object(requirement):
                self.malformed(base, "a requirement must be an object")
                continue
            self.check_keys(
                requirement,
                base,
                (
                    "name",
                    "feature",
                    "versionReq",
                    "version_req",
                    "attributes",
                    "attributeConstraints",
                    "attribute_constraints",
                    "scopeRequired",
                    "scope_required",
                ),
                (),
            )
            for left, right in (
                ("name", "feature"),
                ("versionReq", "version_req"),
                ("attributeConstraints", "attribute_constraints"),
                ("scopeRequired", "scope_required"),
            ):
                if left in requirement and right in requirement:
                    self.malformed(_join(base, right), f"'{right}' repeats '{left}'")
            name = requirement["name"] if "name" in requirement else requirement.get("feature")
            if "name" not in requirement and "feature" not in requirement:
                self.malformed(_join(base, "name"), "is required")
            elif not isinstance(name, str) or not _is_feature_name(name):
                key = "name" if "name" in requirement else "feature"
                self.malformed(_join(base, key), "must be a feature name '<group>.<name>'")
            for key in ("versionReq", "version_req"):
                if key in requirement:
                    req = requirement[key]
                    if not isinstance(req, str) or not _is_canonical_version_req(req):
                        self.malformed(_join(base, key), "must be '*' or canonical comparators like '^1.2' or '>=1.0, <2.0'")
            if "attributes" in requirement and not _is_object(requirement["attributes"]):
                self.malformed(_join(base, "attributes"), "must be an object")
            for key in ("attributeConstraints", "attribute_constraints"):
                if key in requirement:
                    self.check_attribute_constraints(_join(base, key), requirement[key])
            for key in ("scopeRequired", "scope_required"):
                if key not in requirement:
                    continue
                scope = requirement[key]
                if scope is None:
                    valid = True
                elif isinstance(scope, str):
                    valid = scope in ("system_wide", "singleton")
                elif _is_object(scope):
                    inner = scope.get("per_session_account")
                    valid = (
                        len(scope) == 1
                        and _is_object(inner)
                        and len(inner) == 1
                        and "max_concurrent" in inner
                        and _integer_in(inner["max_concurrent"], 0, _U16_MAX)
                    )
                else:
                    valid = False
                if not valid:
                    self.malformed(
                        _join(base, key), "must be 'system_wide', 'singleton' or {per_session_account: {max_concurrent}}"
                    )

    def check_attribute_constraints(self, field: str, constraints: Any) -> None:
        if not isinstance(constraints, list):
            self.malformed(field, "must be an array of attribute constraints")
            return
        for i, constraint in enumerate(constraints):
            valid = False
            if _is_object(constraint) and len(constraint) == 1:
                variant, body = next(iter(constraint.items()))
                if _is_object(body):
                    key_ok = isinstance(body.get("key"), str)
                    if variant in ("equals", "contains"):
                        valid = len(body) == 2 and key_ok and "value" in body
                    elif variant == "one_of":
                        valid = len(body) == 2 and key_ok and isinstance(body.get("values"), list)
            if not valid:
                self.malformed(
                    _index(field, i),
                    "must be {equals: {key, value}}, {one_of: {key, values}} or {contains: {key, value}}",
                )

    def check_expression(self, field: str, raw: Any, depth: int) -> None:
        if depth > MAX_EXPRESSION_DEPTH:
            self.report("limit_exceeded", field, f"expressions nest {depth} deep here; the limit is {MAX_EXPRESSION_DEPTH}")
            return
        if not _is_object(raw):
            self.malformed(field, "an expression must be an object with an 'op'")
            return
        if "op" not in raw:
            self.malformed(_join(field, "op"), "is required")
            return
        op = raw["op"]
        if not isinstance(op, str):
            self.malformed(_join(field, "op"), "must be a string")
            return
        if op not in EXPRESSION_OPERATORS or op not in self.contract["expressionOperators"]:
            self.report(
                "unsupported_operator",
                _join(field, "op"),
                f"expression operator '{op}' is not supported; "
                f"supported: [{', '.join(self.contract['expressionOperators'])}]",
            )
            return
        if op in ("ref", "exists"):
            self.check_keys(raw, field, ("op", "path"), ("path",))
            if "path" in raw and not (isinstance(raw["path"], str) and _is_dotted_path(raw["path"])):
                self.malformed(_join(field, "path"), "must be a dotted reference path")
        elif op == "literal":
            self.check_keys(raw, field, ("op", "value"), ("value",))
        elif op in ("eq", "ne", "lt", "le", "gt", "ge"):
            self.check_keys(raw, field, ("op", "left", "right"), ("left", "right"))
            for key in ("left", "right"):
                if key in raw:
                    self.check_expression(_join(field, key), raw[key], depth + 1)
        elif op in ("and", "or"):
            self.check_keys(raw, field, ("op", "args"), ("args",))
            if "args" in raw:
                args = raw["args"]
                if not isinstance(args, list):
                    self.malformed(_join(field, "args"), "must be an array of expressions")
                elif not args:
                    self.malformed(_join(field, "args"), "must hold at least one expression")
                else:
                    for i, arg in enumerate(args):
                        self.check_expression(_index(_join(field, "args"), i), arg, depth + 1)
        elif op in ("not", "length"):
            self.check_keys(raw, field, ("op", "arg"), ("arg",))
            if "arg" in raw:
                self.check_expression(_join(field, "arg"), raw["arg"], depth + 1)


# ---------------------------------------------------------------------------
# Phase 2: semantics
# ---------------------------------------------------------------------------


def _ty_of_value(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, (int, float)):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    return "object"


def _ty_of_schema(schema: Any) -> str:
    kind = schema.get("type") if _is_object(schema) else None
    return {
        "boolean": "boolean",
        "number": "number",
        "integer": "number",
        "string": "string",
        "array": "array",
        "object": "object",
        "null": "null",
    }.get(kind, "any") if isinstance(kind, str) else "any"


def _fits(ty: str, allowed: tuple[str, ...]) -> bool:
    return ty == "any" or ty in allowed


class _Scope:
    __slots__ = ("visible", "loop_vars", "states")

    def __init__(self, visible: set[int] | None = None, loop_vars: list | None = None, states: list | None = None):
        self.visible = set(visible or ())
        self.loop_vars: list[tuple[str, Any]] = list(loop_vars or ())
        self.states: list[str] = list(states or ())

    def clone(self) -> _Scope:
        return _Scope(self.visible, self.loop_vars, self.states)


_MISSING = object()


def _joins_all_or_fails(raw: Mapping[str, Any]) -> bool:
    policy = raw.get("join")
    return _is_object(policy) and policy.get("mode") == "all" and policy.get("onFailed", "fail") == "fail"


def _semantics(raw: Mapping[str, Any], nodes: list[_NodeEntry], diagnostics: list[dict[str, Any]]) -> None:
    if not nodes:
        return
    sem = _Semantics(raw, nodes)
    exports = sem.walk(0, _Scope())
    final_scope = _Scope(set(exports))
    if "output" in raw:
        sem.expression(raw["output"], "output", ("after", None), final_scope, None)
    policies = raw.get("policies")
    completion = policies.get("completion") if _is_object(policies) else None
    if _is_object(completion) and "predicate" in completion:
        ty = sem.expression(completion["predicate"], "policies.completion.predicate", ("after", None), final_scope, None)
        sem.require(ty, ("boolean",), "policies.completion.predicate", None, "a completion predicate")
    sem.check_wait_cycles()
    diagnostics.extend(sem.diagnostics)


class _Semantics:
    def __init__(self, raw: Mapping[str, Any], nodes: list[_NodeEntry]):
        self.nodes = nodes
        self.by_id = {node.id: i for i, node in enumerate(nodes)}
        self.input_schema = raw.get("inputSchema", _MISSING)
        self.all_loop_vars: set[str] = set()
        self.all_states: set[str] = set()
        self.concurrent_waits: list[tuple[int, int]] = []
        self.diagnostics: list[dict[str, Any]] = []
        for node in nodes:
            if node.kind == "forEach" and isinstance(node.raw.get("as"), str):
                self.all_loop_vars.add(node.raw["as"])
            if node.kind == "repeatUntil" and isinstance(node.raw.get("carried"), list):
                for value in node.raw["carried"]:
                    if _is_object(value) and isinstance(value.get("name"), str):
                        self.all_states.add(value["name"])

    def report(self, code: str, field: str, node: int | None, message: str) -> None:
        diagnostic = {"code": code, "field": field, "message": message}
        if node is not None:
            diagnostic["node"] = self.nodes[node].id
        self.diagnostics.append(diagnostic)

    def require(self, ty: str, allowed: tuple[str, ...], field: str, node: int | None, what: str) -> None:
        if not _fits(ty, allowed):
            self.report("type_mismatch", field, node, f"{what} must be {' or '.join(allowed)}, not {ty}")

    def field(self, node: int, key: str) -> str:
        return _join(self.nodes[node].field, key)

    def walk(self, i: int, scope: _Scope) -> list[int]:
        node = self.nodes[i]
        raw = node.raw
        kind = node.kind
        if kind in _OPERATION_KINDS:
            self.bindings(i, scope)
            return [i]
        if kind == "extension":
            return [i]
        if kind == "wait":
            self.wait(i, scope)
            return [i]
        if kind == "sequence":
            inner = scope.clone()
            exported: list[int] = []
            for child in node.children:
                out = self.walk(child, inner)
                inner.visible.update(out)
                exported.extend(out)
            return exported
        if kind == "condition":
            field = self.field(i, "test")
            if "test" in raw:
                test = raw["test"]
                ty = self.expression(test, field, ("before", i), scope, i)
                self.require(ty, ("boolean",), field, i, "a condition's test")
                if _is_object(test) and test.get("op") == "literal":
                    self.report("constant_test", field, i, "a constant test makes one branch unreachable")
            for child in node.children:
                self.walk(child, scope)
            return []
        if kind == "parallel":
            exported = []
            for child in node.children:
                exported.extend(self.walk(child, scope))
            return exported if _joins_all_or_fails(raw) else []
        if kind == "forEach":
            items_field = self.field(i, "items")
            item_schema: Any = _MISSING
            if "items" in raw:
                ty = self.expression(raw["items"], items_field, ("before", i), scope, i)
                self.require(ty, ("array",), items_field, i, "a for-each's items")
                item_schema = self.item_schema(raw["items"], scope)
                # The definition is a tree, so every node is reachable from
                # `body` unless a constant closes the way: a literal test, or
                # a for-each over a literal empty list.
                items = raw["items"]
                if _is_object(items) and items.get("op") == "literal" and isinstance(items.get("value"), list) and not items["value"]:
                    self.report("constant_test", items_field, i, "a for-each over an empty literal list never runs its body")
            inner = scope.clone()
            name = raw.get("as")
            if isinstance(name, str):
                if name in self.by_id or any(n == name for n, _ in scope.loop_vars):
                    self.report(
                        "invalid_identifier",
                        self.field(i, "as"),
                        i,
                        f"loop variable '{name}' shadows a node id or an enclosing loop variable",
                    )
                inner.loop_vars.append((name, item_schema))
            for child in node.children:
                self.walk(child, inner)
            return []
        if kind == "repeatUntil":
            carried = raw.get("carried") if isinstance(raw.get("carried"), list) else []
            for k, value in enumerate(carried):
                if not _is_object(value):
                    continue
                base = _index(self.field(i, "carried"), k)
                name = value.get("name")
                if isinstance(name, str) and name in scope.states:
                    self.report(
                        "invalid_identifier",
                        _join(base, "name"),
                        i,
                        f"carried value '{name}' shadows an enclosing loop's carried value",
                    )
                if "initial" in value:
                    self.expression(value["initial"], _join(base, "initial"), ("before", i), scope, i)
            inner = scope.clone()
            for value in carried:
                if _is_object(value) and isinstance(value.get("name"), str):
                    inner.states.append(value["name"])
            exported = []
            for child in node.children:
                exported.extend(self.walk(child, inner))
            after = inner.clone()
            after.visible.update(exported)
            for k, value in enumerate(carried):
                if _is_object(value) and "next" in value:
                    field = _join(_index(self.field(i, "carried"), k), "next")
                    self.expression(value["next"], field, ("after", i), after, i)
            until_field = self.field(i, "until")
            if "until" in raw:
                until = raw["until"]
                ty = self.expression(until, until_field, ("after", i), after, i)
                self.require(ty, ("boolean",), until_field, i, "a repeat's until")
                if _is_object(until) and until.get("op") == "literal":
                    self.report(
                        "constant_test", until_field, i, "a constant until either never repeats or can never converge"
                    )
            return exported
        return []

    def bindings(self, i: int, scope: _Scope) -> None:
        # A computed session prompt is read where the node's inputs are, and
        # must be a string.
        if self.nodes[i].kind == "session":
            prompt = self.nodes[i].raw.get("prompt")
            if _is_object(prompt):
                field = self.field(i, "prompt")
                ty = self.expression(prompt, field, ("before", i), scope, i)
                self.require(ty, ("string",), field, i, "a session's prompt")
        bindings = self.nodes[i].raw.get("input")
        if not _is_object(bindings):
            return
        for name, expression in bindings.items():
            self.expression(expression, _join(self.field(i, "input"), name), ("before", i), scope, i)

    def wait(self, i: int, scope: _Scope) -> None:
        until = self.nodes[i].raw.get("until")
        if not _is_object(until):
            return
        base = self.field(i, "until")
        on = until.get("on")
        if on == "deadline":
            if "at" in until:
                field = _join(base, "at")
                ty = self.expression(until["at"], field, ("before", i), scope, i)
                self.require(ty, ("string",), field, i, "a deadline")
        elif on == "event":
            if "correlation" in until:
                field = _join(base, "correlation")
                ty = self.expression(until["correlation"], field, ("before", i), scope, i)
                self.require(ty, ("string", "number"), field, i, "a correlation key")
        elif on == "operation":
            field = _join(base, "node")
            target_id = until.get("node")
            if not isinstance(target_id, str):
                return
            target = self.by_id.get(target_id)
            if target is None:
                self.report("unknown_reference", field, i, f"there is no node '{target_id}' to wait on")
                return
            if target == i:
                self.report("dependency_cycle", field, i, "a wait cannot wait on itself")
                return
            kind = self.nodes[target].kind
            if kind not in _OPERATION_KINDS and kind != "wait":
                self.report("unknown_port", field, i, f"'{target_id}' is a {kind} node, which has no result to wait on")
                return
            if target in scope.visible:
                return
            placement = self.classify(("before", i), target)
            if placement == "concurrent" and self.guaranteed_in_branch(target, i):
                self.concurrent_waits.append((i, target))
            elif placement == "after":
                self.report("dependency_cycle", field, i, f"'{target_id}' can only run after this wait completes")
            else:
                self.report(
                    "reference_out_of_scope",
                    field,
                    i,
                    f"'{target_id}' is not guaranteed to run exactly once where this wait can see it",
                )

    def item_schema(self, items: Any, scope: _Scope) -> Any:
        if not _is_object(items) or items.get("op") != "ref" or not isinstance(items.get("path"), str):
            return _MISSING
        path = items["path"]
        schema = self.root_schema(path, scope)
        if schema is _MISSING:
            return _MISSING
        ok, resolved = _resolve_port(schema, path.split(".")[1:])
        if not ok or resolved is _MISSING or not _is_object(resolved):
            return _MISSING
        item = resolved.get("items", _MISSING)
        return item if _is_object(item) or isinstance(item, bool) else _MISSING

    def root_schema(self, path: str, scope: _Scope) -> Any:
        root = path.split(".")[0]
        if root == "input":
            return self.input_schema
        for name, schema in reversed(scope.loop_vars):
            if name == root:
                return schema
        target = self.by_id.get(root)
        if target is None or target not in scope.visible:
            return _MISSING
        return self.port_schema(target)

    def port_schema(self, i: int) -> Any:
        node = self.nodes[i]
        if node.kind in _OPERATION_KINDS:
            return node.raw.get("outputSchema", _MISSING)
        if node.kind == "wait":
            until = node.raw.get("until")
            if _is_object(until) and until.get("on") == "operation":
                target = self.by_id.get(until.get("node")) if isinstance(until.get("node"), str) else None
                if target is not None and self.nodes[target].kind in _OPERATION_KINDS:
                    return self.nodes[target].raw.get("outputSchema", _MISSING)
        return _MISSING

    def expression(self, raw: Any, field: str, point: tuple[str, int | None], scope: _Scope, node: int | None) -> str:
        if not _is_object(raw):
            return "any"
        op = raw.get("op")

        def sub(key: str) -> str:
            return _join(field, key)

        if op == "literal":
            return _ty_of_value(raw["value"]) if "value" in raw else "any"
        if op in ("ref", "exists"):
            path = raw.get("path") if isinstance(raw.get("path"), str) else ""
            ty = self.reference(path, sub("path"), point, scope, node, op == "exists")
            return "boolean" if op == "exists" else ty
        if op in ("eq", "ne"):
            for key in ("left", "right"):
                if key in raw:
                    self.expression(raw[key], sub(key), point, scope, node)
            return "boolean"
        if op in ("lt", "le", "gt", "ge"):
            types = []
            for key in ("left", "right"):
                if key in raw:
                    ty = self.expression(raw[key], sub(key), point, scope, node)
                    self.require(ty, ("number", "string"), sub(key), node, "an ordered comparison's operand")
                    types.append(ty)
            if len(types) == 2:
                left, right = types
                if (
                    left != "any"
                    and right != "any"
                    and left != right
                    and _fits(left, ("number", "string"))
                    and _fits(right, ("number", "string"))
                ):
                    self.report("type_mismatch", sub("right"), node, f"compares a {left} with a {right}")
            return "boolean"
        if op in ("and", "or"):
            args = raw.get("args")
            if isinstance(args, list):
                for k, arg in enumerate(args):
                    arg_field = _index(sub("args"), k)
                    ty = self.expression(arg, arg_field, point, scope, node)
                    self.require(ty, ("boolean",), arg_field, node, "a logical operand")
            return "boolean"
        if op == "not":
            if "arg" in raw:
                ty = self.expression(raw["arg"], sub("arg"), point, scope, node)
                self.require(ty, ("boolean",), sub("arg"), node, "a logical operand")
            return "boolean"
        if op == "length":
            if "arg" in raw:
                ty = self.expression(raw["arg"], sub("arg"), point, scope, node)
                self.require(ty, ("array", "string", "object"), sub("arg"), node, "length's operand")
            return "number"
        return "any"

    def reference(
        self, path: str, field: str, point: tuple[str, int | None], scope: _Scope, node: int | None, exists: bool
    ) -> str:
        segments = path.split(".")
        root, rest = segments[0], segments[1:]

        def port(schema: Any, what: str) -> str:
            if schema is _MISSING:
                return "any"
            ok, resolved = _resolve_port(schema, rest)
            if ok:
                return _ty_of_schema(resolved)
            self.report("unknown_port", field, node, f"{what}: {resolved}")
            return "any"

        if root == "input":
            return port(self.input_schema, "the workflow input")
        if root == "state":
            if not rest:
                self.report("unknown_reference", field, node, "'state' needs a carried value's name")
                return "any"
            name = rest[0]
            if name not in scope.states:
                code = "reference_out_of_scope" if name in self.all_states else "unknown_reference"
                self.report(code, field, node, f"no enclosing repeat carries '{name}'")
            return "any"
        for name, schema in reversed(scope.loop_vars):
            if name == root:
                return port(schema, f"loop variable '{root}'")
        target = self.by_id.get(root)
        if target is None:
            code = "reference_out_of_scope" if root in self.all_loop_vars else "unknown_reference"
            self.report(code, field, node, f"'{root}' names no input, state, loop variable or node in scope")
            return "any"
        kind = self.nodes[target].kind
        if kind not in _OPERATION_KINDS and kind not in ("wait", "extension"):
            self.report(
                "unknown_port", field, node, f"'{root}' is a {kind} node, which has no result; reference a node inside it"
            )
            return "any"
        if exists and kind == "observe":
            self.report(
                "unknown_coerced",
                field,
                node,
                f"exists() over observation '{root}' would read an unknown observation as false; "
                "test the observation's declared result instead",
            )
        if target not in scope.visible:
            placement = self.classify(point, target)
            if placement == "after":
                self.report("dependency_cycle", field, node, f"'{root}' can only run after the point that reads it")
            elif placement == "concurrent":
                self.report(
                    "reference_out_of_scope", field, node, f"'{root}' runs concurrently with the point that reads it; join first"
                )
            else:
                self.report(
                    "reference_out_of_scope", field, node, f"'{root}' is not guaranteed to have a result where it is read"
                )
            return "any"
        return port(self.port_schema(target), f"node '{root}'")

    def ancestors(self, i: int) -> list[int]:
        chain = [i]
        cursor = self.nodes[i].parent
        while cursor is not None:
            chain.append(cursor)
            cursor = self.nodes[cursor].parent
        chain.reverse()
        return chain

    def classify(self, point: tuple[str, int | None], target: int) -> str:
        target_chain = self.ancestors(target)
        mode, owner = point
        if owner is None:
            return "hidden"
        if owner in target_chain:
            return "after" if mode == "before" else "hidden"
        owner_chain = self.ancestors(owner)
        common = 0
        while common < len(owner_chain) and common < len(target_chain) and owner_chain[common] == target_chain[common]:
            common += 1
        if common == 0 or common >= len(owner_chain) or common >= len(target_chain):
            return "hidden"
        lca = owner_chain[common - 1]
        owner_slot = self.nodes[owner_chain[common]].slot
        target_slot = self.nodes[target_chain[common]].slot
        kind = self.nodes[lca].kind
        if kind == "sequence" and target_slot > owner_slot:
            return "after"
        if kind == "parallel":
            return "concurrent"
        return "hidden"

    def guaranteed_in_branch(self, target: int, wait: int) -> bool:
        wait_chain = self.ancestors(wait)
        cursor = self.nodes[target].parent
        while cursor is not None:
            if cursor in wait_chain:
                return True
            node = self.nodes[cursor]
            if not (node.kind == "sequence" or (node.kind == "parallel" and _joins_all_or_fails(node.raw))):
                return False
            cursor = node.parent
        return True

    def check_wait_cycles(self) -> None:
        if not self.concurrent_waits:
            return
        edges: list[list[int]] = [[] for _ in range(len(self.nodes) * 2)]
        for i, node in enumerate(self.nodes):
            if not node.children:
                edges[2 * i].append(2 * i + 1)
            for child in node.children:
                edges[2 * i].append(2 * child)
                edges[2 * child + 1].append(2 * i + 1)
            if node.kind == "sequence":
                for left, right in zip(node.children, node.children[1:]):
                    edges[2 * left + 1].append(2 * right)
        for wait, target in self.concurrent_waits:
            edges[2 * target + 1].append(2 * wait + 1)
        for wait, target in self.concurrent_waits:
            if _reaches(edges, 2 * wait + 1, 2 * target + 1):
                self.report(
                    "dependency_cycle",
                    _join(self.field(wait, "until"), "node"),
                    wait,
                    f"waiting on '{self.nodes[target].id}' closes a cycle of waits across branches",
                )


def _reaches(edges: list[list[int]], start: int, goal: int) -> bool:
    seen = [False] * len(edges)
    stack = [start]
    while stack:
        at = stack.pop()
        if at == goal:
            return True
        if seen[at]:
            continue
        seen[at] = True
        stack.extend(edges[at])
    return False


def _resolve_port(schema: Any, segments: list[str]) -> tuple[bool, Any]:
    """Rust ``resolve_port``: ``(True, schema-or-_MISSING)`` or ``(False, problem)``."""
    current = schema
    for k, segment in enumerate(segments):
        if current is _MISSING:
            return True, _MISSING
        if not _is_object(current):
            if current is False:
                return False, "the schema admits no value"
            return True, _MISSING
        prefix = "the result" if k == 0 else ".".join(segments[:k])
        kind = current.get("type")
        if kind in ("string", "number", "integer", "boolean", "null"):
            return False, f"'{prefix}' is a {kind}; it has no field '{segment}'"
        if kind == "array":
            if _full(_DIGITS, segment):
                current = current.get("items", _MISSING)
                continue
            return False, f"'{prefix}' is an array; index it with a number, not '{segment}'"
        properties = current.get("properties")
        additional = current.get("additionalProperties", _MISSING)
        if _is_object(properties):
            if segment in properties:
                current = properties[segment]
                continue
            if additional is _MISSING or additional is False:
                return False, f"field '{segment}' is not declared by the schema of '{prefix}'"
            current = _MISSING if additional is True else additional
        else:
            current = additional if _is_object(additional) else _MISSING
    return True, current


# ---------------------------------------------------------------------------
# Normalization and canonical JSON
# ---------------------------------------------------------------------------


def normalize_workflow_definition(definition: Mapping[str, Any]) -> dict[str, Any]:
    """Apply the typed contract's serde defaults to a VALID definition: the
    result is exactly what the server's ``serde_json::to_value(&definition)``
    holds."""
    out: dict[str, Any] = {"id": definition["id"], "schemaVersion": definition["schemaVersion"]}
    for key in ("description", "inputSchema", "outputSchema"):
        if key in definition:
            out[key] = definition[key]
    out["body"] = _normalize_node(definition["body"])
    if "output" in definition:
        out["output"] = definition["output"]
    assets = definition.get("assets")
    if isinstance(assets, list) and assets:
        normalized = []
        for asset in assets:
            ref = {"path": asset["path"], "digest": asset["digest"]}
            for key in ("interpreter", "adapterVersion"):
                if key in asset:
                    ref[key] = asset[key]
            if asset.get("requiredCapabilities"):
                ref["requiredCapabilities"] = asset["requiredCapabilities"]
            normalized.append(ref)
        out["assets"] = normalized
    policies = definition.get("policies")
    normalized_policies: dict[str, Any] = {}
    if _is_object(policies) and "completion" in policies:
        normalized_policies["completion"] = policies["completion"]
    resources = policies.get("resources") if _is_object(policies) else None
    normalized_policies["resources"] = resources if _is_object(resources) else {}
    out["policies"] = normalized_policies
    return out


def _copy(source: Mapping[str, Any], target: dict[str, Any], *keys: str) -> None:
    for key in keys:
        if key in source:
            target[key] = source[key]


def _bindings(source: Mapping[str, Any], target: dict[str, Any]) -> None:
    if _is_object(source.get("input")) and source["input"]:
        target["input"] = source["input"]


def _normalize_node(node: Mapping[str, Any]) -> dict[str, Any]:
    kind = node["kind"]
    out: dict[str, Any] = {"kind": kind, "id": node["id"]}
    if kind == "session":
        out["role"] = node["role"]
        out["prompt"] = node["prompt"]
        _bindings(node, out)
        _copy(node, out, "outputSchema")
        if node.get("requires"):
            out["requires"] = [_normalize_requirement(r) for r in node["requires"]]
        _copy(node, out, "tier")
    elif kind == "script":
        out["asset"] = node["asset"]
        _copy(node, out, "description")
        _bindings(node, out)
        _copy(node, out, "outputSchema")
    elif kind in ("workflow", "action", "observe"):
        key = {"workflow": "workflow", "action": "action", "observe": "observation"}[kind]
        out[key] = node[key]
        _bindings(node, out)
        _copy(node, out, "outputSchema")
    elif kind == "sequence":
        out["steps"] = [_normalize_node(step) for step in node["steps"]]
    elif kind == "condition":
        out["test"] = node["test"]
        for key in ("whenTrue", "whenFalse"):
            if key in node:
                out[key] = _normalize_node(node[key])
    elif kind == "parallel":
        out["branches"] = [_normalize_node(branch) for branch in node["branches"]]
        policy = node["join"]
        mode = policy["mode"]
        if mode == "any":
            out["join"] = {"mode": mode}
        elif mode == "all":
            out["join"] = {"mode": mode, "onFailed": policy.get("onFailed", "fail")}
        else:
            out["join"] = {"mode": mode, "count": policy["count"], "onFailed": policy.get("onFailed", "fail")}
    elif kind == "forEach":
        out["items"] = node["items"]
        out["as"] = node["as"]
        out["itemKey"] = node["itemKey"]
        out["body"] = _normalize_node(node["body"])
        _copy(node, out, "maxConcurrency")
    elif kind == "wait":
        until = node["until"]
        on = until["on"]
        normalized: dict[str, Any] = {"on": on}
        if on == "deadline":
            normalized["at"] = until["at"]
        elif on == "event":
            normalized["event"] = until["event"]
            _copy(until, normalized, "correlation")
        elif on == "operation":
            normalized["node"] = until["node"]
        else:
            normalized["question"] = until["question"]
        out["until"] = normalized
        _copy(node, out, "timeoutSeconds")
    elif kind == "repeatUntil":
        out["body"] = _normalize_node(node["body"])
        out["until"] = node["until"]
        out["maxIterations"] = node["maxIterations"]
        if node.get("carried"):
            out["carried"] = node["carried"]
    elif kind == "extension":
        out["extension"] = node["extension"]
        out["version"] = node["version"]
        out["payload"] = node.get("payload")
    else:
        raise ValueError(f"unknown node kind '{kind}'")
    return out


def _normalize_requirement(requirement: Mapping[str, Any]) -> dict[str, Any]:
    explicit = requirement.get("attributeConstraints", requirement.get("attribute_constraints", []))
    attributes = requirement.get("attributes")
    sugar = (
        [{"equals": {"key": key, "value": attributes[key]}} for key in sorted(attributes)] if _is_object(attributes) else []
    )
    return {
        "name": requirement["name"] if "name" in requirement else requirement.get("feature"),
        "version_req": requirement.get("versionReq", requirement.get("version_req", "*")),
        "attribute_constraints": [*explicit, *sugar],
        "scope_required": requirement.get("scopeRequired", requirement.get("scope_required")),
    }


def normalize_workflow_layout(layout: Mapping[str, Any]) -> dict[str, Any]:
    """A layout as ``WorkflowLayout`` serializes: ``nodes`` always,
    ``collapsed`` when non-empty, coordinates as the doubles (``f64``) they
    are."""
    nodes = {
        node_id: {"x": float(position["x"]), "y": float(position["y"])}
        for node_id, position in (layout.get("nodes") or {}).items()
    }
    out: dict[str, Any] = {"nodes": nodes}
    if layout.get("collapsed"):
        out["collapsed"] = list(layout["collapsed"])
    return out


def canonical_json(value: Any) -> str:
    """Serialize a graph document byte for byte as the server's
    ``canonical_graph_json`` does: keys in code-point order, no whitespace,
    serde_json's string escapes, and every number in its ECMAScript form
    (:func:`format_number`)."""
    parts: list[str] = []
    _write_canonical(value, parts)
    return "".join(parts)


def _write_canonical(value: Any, out: list[str]) -> None:
    if value is None:
        out.append("null")
    elif isinstance(value, bool):
        out.append("true" if value else "false")
    elif isinstance(value, (int, float)):
        out.append(format_number(value))
    elif isinstance(value, str):
        out.append(_escape(value))
    elif isinstance(value, (list, tuple)):
        out.append("[")
        for i, item in enumerate(value):
            if i:
                out.append(",")
            _write_canonical(item, out)
        out.append("]")
    elif _is_object(value):
        out.append("{")
        for i, key in enumerate(sorted(value)):
            if not isinstance(key, str):
                raise TypeError("JSON object keys must be strings")
            if i:
                out.append(",")
            out.append(_escape(key))
            out.append(":")
            _write_canonical(value[key], out)
        out.append("}")
    else:
        raise TypeError(f"{type(value).__name__} is not a JSON value")


def format_number(value: int | float) -> str:
    """A number in its canonical form: ECMAScript's ``Number::toString`` of the
    double it denotes (ECMA-262 §6.1.6.1.20,
    https://tc39.es/ecma262/#sec-numeric-types-number-tostring; RFC 8785
    §3.2.2.3) — ``12``, ``0``, ``0.000001``, ``1e-7``, ``5e-324``, ``1e+21``.
    The server (``ecmascript_number``) and the TypeScript SDK (``String(x)``)
    write the same strings."""
    if isinstance(value, bool):
        raise TypeError("a bool is not a number")
    if isinstance(value, int):
        if abs(value) <= MAX_SAFE_COUNT:
            return str(value)
        value = float(value)
    if not math.isfinite(value):
        raise ValueError("non-finite numbers are not JSON")
    if value == 0:
        return "0"
    sign = "-" if value < 0 else ""
    # repr() is the shortest round-trip digit string — the digits
    # ECMAScript's algorithm selects; Decimal splits it into digits and an
    # exponent without trailing zeros.
    digits_tuple, exponent = decimal.Decimal(repr(abs(value))).normalize().as_tuple()[1:]
    digits = "".join(map(str, digits_tuple))
    k = len(digits)
    n = k + int(exponent)  # the value is 0.<digits> × 10^n
    if k <= n <= 21:
        body = digits + "0" * (n - k)
    elif 0 < n <= 21:
        body = f"{digits[:n]}.{digits[n:]}"
    elif -6 < n <= 0:
        body = f"0.{'0' * -n}{digits}"
    else:
        e = n - 1
        fraction = f".{digits[1:]}" if k > 1 else ""
        body = f"{digits[0]}{fraction}e{'+' if e >= 0 else '-'}{abs(e)}"
    return sign + body


def _escape(text: str) -> str:
    out = ['"']
    for ch in text:
        c = ord(ch)
        if ch == '"':
            out.append('\\"')
        elif ch == "\\":
            out.append("\\\\")
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif c == 0x08:
            out.append("\\b")
        elif c == 0x0C:
            out.append("\\f")
        elif c < 0x20:
            out.append(f"\\u{c:04x}")
        elif 0xD800 <= c <= 0xDFFF:
            raise ValueError("a lone surrogate is not representable in a definition")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def canonical_workflow_definition(definition: Mapping[str, Any]) -> dict[str, str]:
    """``{"canonical", "digest"}`` of a valid definition: the bytes the
    server's ``WorkflowDefinition::canonical_json`` produces, and their
    ``sha256:`` digest — the definition's execution identity."""
    canonical = canonical_json(normalize_workflow_definition(definition))
    return {"canonical": canonical, "digest": "sha256:" + hashlib.sha256(canonical.encode("utf-8")).hexdigest()}


def canonical_workflow_layout(layout: Mapping[str, Any]) -> str:
    """The canonical serialization of a layout, kept beside — never inside —
    its definition."""
    return canonical_json(normalize_workflow_layout(layout))
