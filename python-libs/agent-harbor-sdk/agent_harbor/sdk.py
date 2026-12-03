# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import hashlib
import json
import os
import time
import warnings
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen

from .workflow_graph import WORKFLOW_GRAPH_SCHEMA_VERSION, validate_workflow_definition


class SdkError(RuntimeError):
    """Base error raised for non-success TaskOrchestrationSDK responses."""

    def __init__(self, message: str, status: int, detail: Any | None = None):
        super().__init__(message)
        self.status = status
        self.detail = detail


class SdkScopeViolation(SdkError):
    """Raised when an SDK token is rejected by the task-scoped allowlist."""


class FeedbackSessionRequired(ValueError):
    """A feedback request was about to be created with no session to name.

    Every feedback request names the session that asks it, so an async request
    is an inbox item of that session, and the server refuses one without
    ``sessionId`` with ``400`` (``specs/Agent-Feedback.md`` § "Wire
    contract"). The SDK refuses it first, without calling the server, when
    neither the request, the ``session_id`` argument nor ``AH_SESSION_ID``
    names one.
    """

    def __init__(self) -> None:
        super().__init__(
            "a feedback request must name the session that asks it: pass sessionId "
            "(on the request or as the SDK's session_id) or run inside a session "
            "(AH_SESSION_ID)"
        )


def _non_blank_session(value: Any) -> str | None:
    """A non-blank session id, stripped, or ``None``."""
    if isinstance(value, str) and value.strip():
        return value.strip()
    return None


class LoopStateConflict(SdkError):
    """Raised when a loop-state write loses an ETag race."""


class BudgetExhausted(SdkError):
    """Raised when work does not fit under the task's spend ceiling.

    `Task-Orchestration-SDK.md` §"Spend budget" (M17). Raised rather than
    returned because the work did NOT start: admission is checked before work
    starts, so the failure mode is "the next thing did not start" rather than
    "the thing that was running got killed halfway" — a half-finished
    implementation session is worse than none, because someone then has to work
    out which half.

    `remaining` and `required` are the two numbers the refusal carries;
    `available` is `remaining - reserved`, which is what admission actually
    consulted and the reason a refusal can look surprising against `remaining`
    alone.
    """

    def __init__(self, message: str, status: int, detail: Any | None = None):
        super().__init__(message, status, detail)
        fields = detail if isinstance(detail, dict) else {}
        self.unit = fields.get("unit", "tokens")
        self.remaining = fields.get("remaining", 0)
        self.reserved = fields.get("reserved", 0)
        self.available = fields.get("available", 0)
        self.required = fields.get("required", 0)


#: The operations contract version this SDK writes
#: (`Graph-Workflows.md` §"Shared operation API").
OPERATIONS_CONTRACT_VERSION = 1

#: The workflow-run contract version this SDK writes (GW4,
#: `Graph-Workflows.md` §"Lowering and durable execution").
WORKFLOW_RUN_CONTRACT_VERSION = 1

#: Every typed contract error code, in the order of `ContractErrorCode::ALL`
#: in `crates/ah-rest-api-contract/src/workflow.rs`. A tuple rather than a set
#: so the order is part of what the tests compare against the contract.
CONTRACT_ERROR_CODES: tuple[str, ...] = (
    "unsupported_contract_version",
    "unsupported_operation_kind",
    "invalid_operation",
    "schema_invalid",
    "input_schema_violation",
    "output_schema_violation",
    "output_missing",
    "asset_unavailable",
    "policy_violation",
    "role_forbidden",
    "operation_key_conflict",
    "operation_not_found",
    "precondition_failed",
    "invalid_lifecycle_transition",
    "session_not_adoptable",
    "placement_unsatisfied",
    "budget_exhausted",
    "dispatch_failed",
    "execution_failed",
    "cancelled",
    "operation_limit_exceeded",
    "effect_ambiguous",
    "wait_timed_out",
    "event_buffer_full",
    "not_registered",
    "run_not_found",
    "condition_unknown",
    "completion_gate_unmet",
)

#: The interpreters a script asset may name (`ScriptInterpreter` in the
#: contract crate). The vocabulary is closed: a request names WHAT runs its
#: script, never a program path.
SCRIPT_INTERPRETERS: tuple[str, ...] = ("node", "python", "bash", "sh")

#: Extension -> interpreter, the mirror of `ScriptInterpreter::infer`. `sh`
#: has no extension of its own and must be named explicitly.
_INTERPRETER_BY_EXTENSION = {
    "mjs": "node",
    "js": "node",
    "cjs": "node",
    "py": "python",
    "sh": "bash",
    "bash": "bash",
}

#: The outcomes the `reconcile` lifecycle action accepts
#: (`ReconcileOperationRequest`).
RECONCILE_OUTCOMES: tuple[str, ...] = ("performed", "notPerformed")

def infer_script_interpreter(path: str) -> str | None:
    """The interpreter an asset path's extension implies, if any
    (``.mjs``/``.js``/``.cjs`` -> node, ``.py`` -> python, ``.sh``/``.bash``
    -> bash), exactly as the Rust contract's ``ScriptInterpreter::infer``."""
    _, dot, extension = path.rpartition(".")
    if not dot:
        return None
    return _INTERPRETER_BY_EXTENSION.get(extension)


class ScriptAssetError(ValueError):
    """A script asset that could not be read from its asset root.

    ``reason`` is ``"outside_root"`` when the path, or a symlink on it, leads
    out of the root, and ``"unreadable"`` when there is no such file or it
    cannot be read."""

    def __init__(self, message: str, reason: str) -> None:
        super().__init__(message)
        self.reason = reason


def read_script_asset(path: str, *, asset_root: str | os.PathLike[str] | None = None) -> bytes:
    """Read a script asset's bytes from under ``asset_root`` (default: the
    current directory), never from outside it.

    ``path`` is joined to the root and resolved with symlinks followed
    (:meth:`pathlib.Path.resolve`, i.e. ``realpath``); the result must lie
    strictly inside the root's own resolved path. ``../x``, an absolute path,
    or a symlink anywhere on the path whose target leaves the root raises
    :class:`ScriptAssetError` (``outside_root``) instead of being read: the
    bytes read here are sent to a server and run on an executor, and a lexical
    check cannot see where a symlink inside the root points."""
    requested_root = Path(asset_root if asset_root is not None else Path.cwd())
    try:
        root = requested_root.resolve(strict=True)
        location = (root / path).resolve(strict=True)
    except (OSError, RuntimeError) as error:
        raise ScriptAssetError(f"cannot read script asset {path!r} under {requested_root}: {error}", "unreadable") from error
    if location == root or root not in location.parents:
        raise ScriptAssetError(
            f"script asset {path!r} resolves to {location}, outside its asset root {root}", "outside_root"
        )
    try:
        return location.read_bytes()
    except OSError as error:
        raise ScriptAssetError(f"cannot read script asset {path!r} ({location}): {error}", "unreadable") from error


def pin_script_asset(
    path: str,
    *,
    asset_root: str | os.PathLike[str] | None = None,
    interpreter: str | None = None,
) -> dict[str, str]:
    """Pin a script asset from a file: the ``ScriptAsset`` a ``script``
    operation carries (``{path, digest, interpreter, content}``).

    ``path`` is read from under ``asset_root`` (default: the current
    directory) by :func:`read_script_asset`, which refuses anything that
    resolves outside it; the asset records ``path`` exactly as given, because
    the server treats it as descriptive identity and refuses anything that is
    not a plain relative ``/``-separated path. ``interpreter`` overrides
    inference from the extension; a path that implies none raises
    :class:`ValueError` naming it, before anything is read or sent.

    The digest is ``sha256:<hex>`` of the file's bytes. The file must be valid
    UTF-8 (strict decode, BOM kept): the server re-derives the digest from the
    UTF-8 encoding of ``content``, so a lossy decode would produce an asset it
    refuses (``asset_unavailable``).
    """
    chosen = interpreter if interpreter is not None else infer_script_interpreter(path)
    if chosen is None:
        raise ValueError(
            f"cannot infer the interpreter of script asset {path!r} from its extension "
            "(known: .mjs, .js, .cjs, .py, .sh, .bash); pass interpreter explicitly"
        )
    if chosen not in SCRIPT_INTERPRETERS:
        raise ValueError(
            f"script asset {path!r} names unknown interpreter {chosen!r} "
            f"(known: {', '.join(SCRIPT_INTERPRETERS)})"
        )
    data = read_script_asset(path, asset_root=asset_root)
    try:
        content = data.decode("utf-8")
    except UnicodeDecodeError as error:
        raise ValueError(f"script asset {path!r} is not valid UTF-8") from error
    return {
        "path": path,
        "digest": f"sha256:{hashlib.sha256(data).hexdigest()}",
        "interpreter": chosen,
        "content": content,
    }


def _resolve_operation_request(
    request: dict[str, Any], asset_root: str | os.PathLike[str] | None
) -> dict[str, Any]:
    """The wire body for ``request``: a ``script`` request whose ``asset`` is
    a path string gets the asset pinned (and loses the top-level
    ``interpreter``, which only steered the pin); anything else is returned
    unchanged."""
    if request.get("kind") != "script" or not isinstance(request.get("asset"), str):
        return request
    body = {key: value for key, value in request.items() if key != "interpreter"}
    body["asset"] = pin_script_asset(
        request["asset"], asset_root=asset_root, interpreter=request.get("interpreter")
    )
    return body


_SETTLED_OPERATION_STATUSES = frozenset(
    {"succeeded", "failed", "cancelled", "blocked", "deferred"}
)

#: Server-side wait per round trip when the caller set no deadline; the
#: server's own default (`DEFAULT_WAIT_MILLIS` in
#: `crates/ah-rest-server/src/task_operations.rs`).
_DEFAULT_SERVER_WAIT_MS = 30_000
#: The server clamps any longer wait to this (`MAX_WAIT_MILLIS`).
_MAX_SERVER_WAIT_MS = 60_000
#: The shortest interval between two wait requests for one unsettled
#: operation. Matches the interval at which the server re-reads an operation
#: while it holds a wait (`WAIT_POLL_INTERVAL`), so polling faster than this
#: could not observe a settlement any sooner.
_MIN_WAIT_ROUND_TRIP_S = 0.2


class OperationRejected(SdkError):
    """A typed refusal from the operation API.

    Discriminate on ``code``, never on the message: ``role_forbidden`` and a
    token-scope refusal are both 403 and call for different responses.
    """

    def __init__(self, message: str, status: int, detail: dict[str, Any]):
        super().__init__(message, status, detail)
        self.code = str(detail.get("error"))


class UnsupportedContract(SdkError):
    """The server does not speak this SDK's operations contract version, or
    does not execute the operation kind asked for. Raised BEFORE anything is
    sent, so nothing was recorded."""

    def __init__(self, message: str, code: str, supported: list[Any]):
        super().__init__(message, 0, {"error": code, "supported": supported})
        self.code = code
        self.supported = supported


class OperationNotSucceeded(SdkError):
    """``wait_operation`` settled on something other than ``succeeded``.

    Failed, cancelled, blocked and deferred operations supply NO result; the
    record (with its typed ``error``) rides on the exception.
    """

    def __init__(self, operation: dict[str, Any]):
        error = operation.get("error") or {}
        suffix = f": {error.get('error')}: {error.get('detail')}" if error else ""
        super().__init__(
            f"operation {operation.get('id')} ({operation.get('key')}) is "
            f"{operation.get('status')}{suffix}",
            0,
            operation,
        )
        self.operation = operation


_SETTLED_WORKFLOW_RUN_STATUSES = frozenset({"succeeded", "failed", "cancelled", "blocked"})


class WorkflowRunNotSucceeded(SdkError):
    """``wait_workflow_run`` settled on something other than ``succeeded``:
    the run failed, was cancelled, or is BLOCKED (a budget ran out, a
    condition is unknown, an operation it waits on is blocked). The run view
    — with its ``error``, ``blockers`` and ``completion`` evidence — rides on
    the exception."""

    def __init__(self, view: dict[str, Any]):
        run = view.get("run") or {}
        error = run.get("error") or {}
        blockers = run.get("blockers") or []
        if error:
            suffix = f": {error.get('error')}: {error.get('detail')}"
        elif blockers:
            suffix = f": {blockers[0].get('code')}: {blockers[0].get('detail')}"
        else:
            suffix = ""
        super().__init__(
            f"workflow run {run.get('id')} ({run.get('key')}) is {run.get('status')}{suffix}",
            0,
            view,
        )
        self.view = view


class WorkflowRunWaitTimeout(SdkError):
    """``wait_workflow_run``'s own deadline passed before the run settled."""

    def __init__(self, view: dict[str, Any]):
        run = view.get("run") or {}
        super().__init__(f"workflow run {run.get('id')} is still {run.get('status')}", 0, view)
        self.view = view


class WorkflowDefinitionRejected(SdkError):
    """A definition :meth:`TaskOrchestrationSDK.start_workflow_run` refused
    BEFORE sending it: the SDK's port of the server's validator found
    ``diagnostics`` against the negotiated contract and the asset bundle."""

    def __init__(self, diagnostics: list[dict[str, Any]]):
        first = diagnostics[0] if diagnostics else None
        detail = (
            f"; first: {first['code']} at {first['field']!r}: {first['message']}" if first else ""
        )
        super().__init__(
            f"the workflow definition has {len(diagnostics)} problem(s){detail}", 0, diagnostics
        )
        self.diagnostics = diagnostics


def _workflow_run_assets(assets: Any) -> dict[str, str]:
    """A run's asset bundle on the wire: path -> UTF-8 text. Bytes are
    decoded strictly (invalid UTF-8 is refused) and a leading BOM is kept,
    because the server re-derives each digest from the text's UTF-8 bytes."""
    out: dict[str, str] = {}
    for path, value in (assets or {}).items():
        if isinstance(value, str):
            out[path] = value
            continue
        try:
            out[path] = bytes(value).decode("utf-8")
        except UnicodeDecodeError as error:
            raise ValueError(f"workflow asset {path!r} is not valid UTF-8") from error
    return out


class OperationWaitTimeout(SdkError):
    """``wait_operation``'s own deadline passed before the operation settled."""

    def __init__(self, operation: dict[str, Any]):
        super().__init__(
            f"operation {operation.get('id')} is still {operation.get('status')}",
            0,
            operation,
        )
        self.operation = operation


@dataclass(frozen=True)
class LoopStateRead:
    state_json: Any
    etag: str


@dataclass(frozen=True)
class Budget:
    """The spend ceiling a loop can see BEFORE it hits it.

    `total is None` is uncapped, and so is `remaining is None` — JSON has no
    `Infinity` literal, so the uncapped case is spelled the same way in both
    fields rather than in two encodings.
    """

    unit: str
    total: float | None
    spent: float
    remaining: float | None
    reserved: float
    breakdown: dict[str, float]


class MemoryClient:
    def __init__(self, sdk: "TaskOrchestrationSDK"):
        self._sdk = sdk

    def read(self, filename: str) -> dict[str, Any]:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/memory/{quote(filename, safe='')}"
        )

    def write(self, filename: str, content: str) -> dict[str, Any]:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/memory/{quote(filename, safe='')}",
            method="PUT",
            body={"content": content},
        )

    def append(self, filename: str, entry: str) -> dict[str, Any]:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/memory/{quote(filename, safe='')}/append",
            method="POST",
            body={"entry": entry},
        )

    def search(self, query: str, limit: int = 5) -> list[dict[str, Any]]:
        task_id = self._sdk.task_id()
        response = self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/memory/search",
            method="POST",
            body={"query": query, "limit": limit},
        )
        return list(response.get("results", []))


class ChannelClient:
    def __init__(self, sdk: "TaskOrchestrationSDK"):
        self._sdk = sdk

    def notify(
        self,
        *,
        category: str,
        urgency: str,
        title: str,
        body: str,
        links: list[dict[str, str]] | None = None,
    ) -> dict[str, Any]:
        request: dict[str, Any] = {
            "category": category,
            "urgency": urgency,
            "title": title,
            "body": body,
        }
        if links is not None:
            request["links"] = links
        return self._sdk.request("/manager/notifications", method="POST", body=request)


class ContextFilesClient:
    def __init__(self, sdk: "TaskOrchestrationSDK"):
        self._sdk = sdk

    def list(self) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(f"/tasks/{quote(task_id, safe='')}/context-files")

    def get(self, name: str) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/context-files/{quote(name, safe='')}"
        )

    def put(self, name: str, content: str, etag: str | None = None) -> Any:
        task_id = self._sdk.task_id()
        headers = {"If-Match": etag} if etag else None
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/context-files/{quote(name, safe='')}",
            method="PUT",
            headers=headers,
            body={"content": content},
        )

    def append(self, name: str, text: str) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/context-files/{quote(name, safe='')}/append",
            method="POST",
            body={"text": text},
        )

    def remove(self, name: str) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/context-files/{quote(name, safe='')}",
            method="DELETE",
        )


class FeedbackClient:
    def __init__(self, sdk: "TaskOrchestrationSDK"):
        self._sdk = sdk

    def queue(self, request: Any) -> Any:
        """Create a feedback request naming the session that asks it.

        The session is the request's own ``sessionId``, else the SDK's
        (``session_id``, else ``AH_SESSION_ID``). With none,
        :class:`FeedbackSessionRequired` is raised before the server is
        called.
        """
        body = dict(request or {})
        session_id = _non_blank_session(body.get("sessionId")) or self._sdk.session_id
        if session_id is None:
            raise FeedbackSessionRequired()
        body["sessionId"] = session_id
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/feedback",
            method="POST",
            body=body,
        )

    def ask(self, request: Any) -> Any:
        return self.queue(request)

    def get(self, feedback_id: str) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/feedback/{quote(feedback_id, safe='')}"
        )

    def respond(self, feedback_id: str, response: Any) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/feedback/{quote(feedback_id, safe='')}/respond",
            method="POST",
            body=response,
        )

    def withdraw(self, feedback_id: str) -> Any:
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/feedback/{quote(feedback_id, safe='')}",
            method="DELETE",
        )


class TaskOrchestrationSDK:
    """Thin Python wrapper for the task-scoped manager SDK REST surface."""

    def __init__(
        self,
        *,
        base_url: str | None = None,
        token: str | None = None,
        task_id: str | None = None,
        session_id: str | None = None,
        timeout: float = 30.0,
    ):
        """``session_id`` is the session this SDK runs in, which every feedback
        request it creates names; it defaults to ``AH_SESSION_ID``, the
        variable every session's processes inherit."""
        base_url = base_url or os.environ.get("AH_SDK_BASE_URL")
        token = token or os.environ.get("AH_SDK_TOKEN")
        if not base_url:
            raise ValueError("AH_SDK_BASE_URL is required")
        if not token:
            raise ValueError("AH_SDK_TOKEN is required")
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.timeout = timeout
        self._task_id = task_id
        self.session_id = _non_blank_session(
            session_id if session_id is not None else os.environ.get("AH_SESSION_ID")
        )
        self.memory = MemoryClient(self)
        self.channels = ChannelClient(self)
        self.context_files = ContextFilesClient(self)
        self.feedback = FeedbackClient(self)
        self._contracts: dict[str, Any] | None = None

    def discover(self) -> dict[str, Any]:
        capabilities = self.request("/sdk")
        self._task_id = str(capabilities["taskId"])
        return capabilities

    def negotiate_contracts(self) -> dict[str, Any]:
        """Confirm the server reads this SDK's operations contract version and
        learn which operation kinds it executes. Cached after the first success.

        Raises :class:`UnsupportedContract` against a server that does not
        speak this version, including one that reports no ``contracts`` at all.
        """
        if self._contracts is not None:
            return self._contracts
        contracts = self.discover().get("contracts")
        versions = list(((contracts or {}).get("operations") or {}).get("versions", []))
        if not contracts or OPERATIONS_CONTRACT_VERSION not in versions:
            raise UnsupportedContract(
                f"the server does not speak operations contract "
                f"{OPERATIONS_CONTRACT_VERSION} (it reads {versions or 'none'})",
                "unsupported_contract_version",
                versions,
            )
        self._contracts = contracts
        return contracts

    def negotiate_workflow_graph(self) -> dict[str, Any]:
        """Negotiate the workflow-graph contract: confirm the server reads the
        ``schemaVersion`` this SDK's graph builder writes, and return the
        context a definition must be validated against there (``contract`` —
        the node kinds and expression operators it reads — and ``limits`` —
        its ``graphNodes``/``graphDepth``), as
        :func:`agent_harbor.workflow_graph.validate_workflow_definition` takes it.

        Raises :class:`UnsupportedContract` against a server that does not
        read this schema version, or predates workflow graphs.
        """
        discovered = self.discover()
        graph = (discovered.get("contracts") or {}).get("workflowGraph")
        versions = list((graph or {}).get("schemaVersions", []))
        if not graph or WORKFLOW_GRAPH_SCHEMA_VERSION not in versions:
            raise UnsupportedContract(
                f"the server does not read workflow-graph schemaVersion {WORKFLOW_GRAPH_SCHEMA_VERSION} "
                f"(it reads {versions or 'none'})",
                "unsupported_contract_version",
                versions,
            )
        limits = discovered.get("limits") or {}
        return {
            "contract": graph,
            "limits": {"nodes": int(limits["graphNodes"]), "depth": int(limits["graphDepth"])},
        }

    def start_operation(
        self,
        request: dict[str, Any],
        *,
        asset_root: str | os.PathLike[str] | None = None,
    ) -> dict[str, Any]:
        """Start a durable operation under a stable key, or get back the one
        that key already names (``disposition == 'existing'``).

        ``request`` is the wire body minus ``contractVersion`` (camelCase keys,
        e.g. ``{"kind": "session", "key": "impl/M2", "role": ..., "prompt":
        ...}``). The same key with different input raises
        :class:`OperationRejected` ``operation_key_conflict``. A placement or
        budget refusal does not raise: the operation is recorded
        ``blocked``/``deferred`` and :meth:`resume_operation` re-attempts it.

        A ``script`` request may name its asset by path (``"asset":
        "scripts/x.py"``, optionally with ``"interpreter"``); it is pinned with
        :func:`pin_script_asset` against ``asset_root`` BEFORE anything is
        sent, so an unreadable file or an unknown extension costs no request.
        """
        request = _resolve_operation_request(request, asset_root)
        contracts = self.negotiate_contracts()
        kinds = list(contracts["operations"].get("kinds", []))
        kind = request.get("kind")
        if kind not in kinds:
            raise UnsupportedContract(
                f"the server does not execute {kind!r} operations (it executes {kinds})",
                "unsupported_operation_kind",
                kinds,
            )
        task_id = self.task_id()
        return self.request(
            f"/tasks/{quote(task_id, safe='')}/operations",
            method="POST",
            body={"contractVersion": OPERATIONS_CONTRACT_VERSION, **request},
        )

    def _operation_path(self, operation_id: str) -> str:
        task_id = self.task_id()
        return (
            f"/tasks/{quote(task_id, safe='')}/operations/"
            f"{quote(operation_id, safe='')}"
        )

    def read_operation(self, operation_id: str) -> dict[str, Any]:
        return self.request(self._operation_path(operation_id))

    def list_operations(
        self, *, run_id: str | None = None, status: str | None = None
    ) -> list[dict[str, Any]]:
        task_id = self.task_id()
        query = urlencode(
            {
                key: value
                for key, value in (("runId", run_id), ("status", status))
                if value is not None
            }
        )
        suffix = f"?{query}" if query else ""
        response = self.request(f"/tasks/{quote(task_id, safe='')}/operations{suffix}")
        return list(response.get("operations", []))

    def operation_events(self, operation_id: str) -> list[dict[str, Any]]:
        response = self.request(f"{self._operation_path(operation_id)}/events")
        return list(response.get("events", []))

    def wait_operation_record(
        self, operation_id: str, *, timeout: float | None = None
    ) -> dict[str, Any]:
        """Wait until the operation settles and return its SUCCEEDED record.

        Raises :class:`OperationNotSucceeded` for any other settled status and
        :class:`OperationWaitTimeout` when ``timeout`` (seconds) passes first.

        Each round trip is a server-side long poll (``/wait?timeoutMs=``,
        `Graph-Workflows.md` §"Shared operation API"), so the loop normally
        issues one request per server wait. Two things keep it from spinning
        when a round trip comes back early anyway — a short client socket
        timeout that leaves almost no room for a server-side wait, or a server
        that answers without holding the request: the requested wait is never
        below half the socket timeout (until the caller's own deadline is
        nearer than that), and an unsettled answer that arrives faster than
        :data:`_MIN_WAIT_ROUND_TRIP_S` is followed by a client-side pause for
        the rest of that interval. Neither ever runs past ``timeout``.
        """
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            started = time.monotonic()
            remaining_ms = (
                _DEFAULT_SERVER_WAIT_MS
                if deadline is None
                else max(0, int((deadline - started) * 1000))
            )
            wait_ms = min(remaining_ms, _MAX_SERVER_WAIT_MS, self._server_wait_budget_ms())
            record = self.request(
                f"{self._operation_path(operation_id)}/wait?timeoutMs={wait_ms}"
            )
            if record.get("status") in _SETTLED_OPERATION_STATUSES:
                if record.get("status") != "succeeded":
                    raise OperationNotSucceeded(record)
                return record
            now = time.monotonic()
            if deadline is not None and now >= deadline:
                raise OperationWaitTimeout(record)
            # Pace an early answer so a non-holding server, or a socket budget
            # of a few milliseconds, costs a handful of requests per second
            # rather than as many as the connection can carry.
            pause = _MIN_WAIT_ROUND_TRIP_S - (now - started)
            if deadline is not None:
                pause = min(pause, deadline - now)
            if pause > 0:
                time.sleep(pause)

    def _server_wait_budget_ms(self) -> int:
        """The longest server-side wait that still ends inside this client's
        socket timeout, so a slow operation surfaces as an unsettled record
        rather than a transport error.

        One second of headroom is left for the round trip, but never more than
        half the socket timeout, so the server always gets at least half of it
        to hold the request. A flat one-second deduction made every client with
        ``timeout <= 1`` ask for a zero-millisecond wait and poll as fast as the
        server could answer.
        """
        socket_ms = int(self.timeout * 1000)
        return socket_ms - min(1000, socket_ms // 2)

    def wait_operation(self, operation_id: str, *, timeout: float | None = None) -> Any:
        """Wait for the operation and return its VALIDATED result."""
        return self.wait_operation_record(operation_id, timeout=timeout).get("result")

    def cancel_operation(self, operation_id: str, etag: str = "*") -> dict[str, Any]:
        return self.request(
            f"{self._operation_path(operation_id)}/cancel",
            method="POST",
            headers={"If-Match": etag},
        )

    def resume_operation(self, operation_id: str, etag: str = "*") -> dict[str, Any]:
        return self.request(
            f"{self._operation_path(operation_id)}/resume",
            method="POST",
            headers={"If-Match": etag},
        )

    def reconcile_operation(
        self,
        operation_id: str,
        outcome: str,
        *,
        result: Any | None = None,
        etag: str = "*",
    ) -> dict[str, Any]:
        """Resolve an operation ``blocked`` with ``effect_ambiguous``, after
        establishing outside Agent Harbor whether its effect happened.

        ``outcome="performed"`` settles it ``succeeded`` with ``result``;
        ``outcome="notPerformed"`` returns it to ``pending`` so the effect is
        attempted once more (``result`` must then be omitted). Anything else is
        refused here with :class:`ValueError`, before a request is sent.
        """
        if outcome not in RECONCILE_OUTCOMES:
            raise ValueError(
                f"reconcile outcome must be one of {', '.join(RECONCILE_OUTCOMES)}, "
                f"not {outcome!r}"
            )
        if outcome == "notPerformed" and result is not None:
            raise ValueError("a 'notPerformed' reconciliation carries no result")
        body: dict[str, Any] = {"outcome": outcome}
        if result is not None:
            body["result"] = result
        return self.request(
            f"{self._operation_path(operation_id)}/reconcile",
            method="POST",
            headers={"If-Match": etag},
            body=body,
        )

    def negotiate_workflow_runs(self) -> dict[str, Any]:
        """Confirm the server runs workflow graphs under the contract version
        this SDK writes (GW4). Raises :class:`UnsupportedContract` against a
        server that does not, or predates workflow runs, before anything is
        sent."""
        runs = (self.discover().get("contracts") or {}).get("workflowRuns")
        versions = list((runs or {}).get("versions", []))
        if not runs or WORKFLOW_RUN_CONTRACT_VERSION not in versions:
            raise UnsupportedContract(
                f"the server does not run workflow graphs under contract "
                f"{WORKFLOW_RUN_CONTRACT_VERSION} (it reads {versions or 'none'})",
                "unsupported_contract_version",
                versions,
            )
        return runs

    def start_workflow_run(
        self,
        graph: Any,
        *,
        key: str,
        input: Any = None,
        assets: dict[str, bytes | str] | None = None,
    ) -> dict[str, Any]:
        """Start a durable run of a workflow graph under a stable key, or get
        back the run that key already names (``disposition == 'existing'``).

        ``graph`` is an :class:`agent_harbor.graph.WorkflowGraph` (its
        ``definition`` and pinned ``assets``; the layout is not sent) or a
        plain definition dict, whose asset bytes come from ``assets``. The
        definition is validated FIRST with this SDK's port of the server's
        validator against the negotiated contract and the bundle; a refused
        definition raises :class:`WorkflowDefinitionRejected` and costs no
        request. A different request under the same key raises
        :class:`OperationRejected` ``operation_key_conflict``.
        """
        if isinstance(graph, dict):
            definition, bundle = graph, assets
        else:
            definition = graph.definition
            bundle = assets if assets is not None else getattr(graph, "assets", None)
        wire_assets = _workflow_run_assets(bundle)
        self.negotiate_workflow_runs()
        context = self.negotiate_workflow_graph()
        diagnostics = validate_workflow_definition(definition, {**context, "assets": wire_assets})
        if diagnostics:
            raise WorkflowDefinitionRejected(diagnostics)
        body: dict[str, Any] = {
            "contractVersion": WORKFLOW_RUN_CONTRACT_VERSION,
            "key": key,
            "definition": definition,
        }
        if wire_assets:
            body["assets"] = wire_assets
        if input is not None:
            body["input"] = input
        return self.request(
            f"/tasks/{quote(self.task_id(), safe='')}/workflow-runs", method="POST", body=body
        )

    def _workflow_run_path(self, run_id: str) -> str:
        return f"/tasks/{quote(self.task_id(), safe='')}/workflow-runs/{quote(run_id, safe='')}"

    def read_workflow_run(self, run_id: str) -> dict[str, Any]:
        """The run and every node instance it materialized; reading it brings
        it up to date."""
        return self.request(self._workflow_run_path(run_id))

    def list_workflow_runs(self) -> list[dict[str, Any]]:
        response = self.request(f"/tasks/{quote(self.task_id(), safe='')}/workflow-runs")
        return list(response.get("runs", []))

    def wait_workflow_run_view(self, run_id: str, *, timeout: float | None = None) -> dict[str, Any]:
        """Wait until the run SUCCEEDS and return its view. Any other settled
        status (failed, cancelled, blocked) raises
        :class:`WorkflowRunNotSucceeded`; ``timeout`` (seconds) raises
        :class:`WorkflowRunWaitTimeout`. Paced like :meth:`wait_operation_record`."""
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            started = time.monotonic()
            remaining_ms = (
                _DEFAULT_SERVER_WAIT_MS
                if deadline is None
                else max(0, int((deadline - started) * 1000))
            )
            wait_ms = min(remaining_ms, _MAX_SERVER_WAIT_MS, self._server_wait_budget_ms())
            view = self.request(f"{self._workflow_run_path(run_id)}/wait?timeoutMs={wait_ms}")
            status = (view.get("run") or {}).get("status")
            if status in _SETTLED_WORKFLOW_RUN_STATUSES:
                if status != "succeeded":
                    raise WorkflowRunNotSucceeded(view)
                return view
            now = time.monotonic()
            if deadline is not None and now >= deadline:
                raise WorkflowRunWaitTimeout(view)
            pause = _MIN_WAIT_ROUND_TRIP_S - (now - started)
            if deadline is not None:
                pause = min(pause, deadline - now)
            if pause > 0:
                time.sleep(pause)

    def wait_workflow_run(self, run_id: str, *, timeout: float | None = None) -> Any:
        """Wait for the run to succeed and return its ``output``."""
        return self.wait_workflow_run_view(run_id, timeout=timeout)["run"].get("output")

    def cancel_workflow_run(self, run_id: str, etag: str = "*") -> dict[str, Any]:
        """Cancel an unfinished run (``If-Match`` its ETag, ``'*'`` for any)."""
        return self.request(
            f"{self._workflow_run_path(run_id)}/cancel",
            method="POST",
            headers={"If-Match": etag},
        )

    def deliver_wait_event(
        self,
        event: str,
        event_id: str,
        payload: Any | None = None,
        *,
        correlation: str | None = None,
    ) -> dict[str, Any]:
        """Deliver an event that ``wait`` operations correlate by name and
        correlation key; returns ``{disposition, event}``.

        Redelivering the same ``event_id`` is recognised (``disposition ==
        'existing'``); the same id with different content raises
        :class:`OperationRejected` ``operation_key_conflict``, and a full
        buffer raises ``event_buffer_full`` (retryable; the server sends
        ``Retry-After``). The contract is negotiated first, as for operations.
        """
        self.negotiate_contracts()
        task_id = self.task_id()
        body: dict[str, Any] = {
            "contractVersion": OPERATIONS_CONTRACT_VERSION,
            "event": event,
            "eventId": event_id,
            "payload": payload,
        }
        if correlation is not None:
            body["correlation"] = correlation
        return self.request(
            f"/tasks/{quote(task_id, safe='')}/wait-events",
            method="POST",
            body=body,
        )

    def list_wait_events(self) -> list[dict[str, Any]]:
        """The task's buffered and consumed wait events."""
        task_id = self.task_id()
        response = self.request(f"/tasks/{quote(task_id, safe='')}/wait-events")
        return list(response.get("events", []))

    def task_id(self) -> str:
        if self._task_id is None:
            self.discover()
        assert self._task_id is not None
        return self._task_id

    def spawn_session(
        self,
        *,
        role: str,
        prompt: str,
        parent_session_ids: list[str] | None = None,
        continues_from: str | None = None,
        prompt_prefix: str | None = None,
        compaction_prompt: str | None = None,
        labels: dict[str, str] | None = None,
        metadata: Any | None = None,
        timeout_minutes: int | None = None,
    ) -> dict[str, Any]:
        """Spawn a sub-session of this task.

        ``prompt_prefix`` is text placed in front of ``prompt``, separated by a
        blank line, and that is the whole of what it does. It was called
        ``compaction_prompt``, and that name claimed a behaviour the server does
        not have: nothing is compacted, nothing is summarised and no context
        window is consulted, with or without ``continues_from``. A reader
        looking for a compaction surface found this field and concluded one
        existed.

        ``compaction_prompt`` is deprecated and still accepted, so an existing
        caller is not broken; it means a prompt prefix, because it always did.
        Passing both is an error rather than a silent precedence rule, since the
        two spellings naming different text has no sensible reading.
        """
        if compaction_prompt is not None:
            if prompt_prefix is not None:
                raise TypeError(
                    "spawn_session() got both prompt_prefix and its former name "
                    "compaction_prompt; pass prompt_prefix only"
                )
            warnings.warn(
                "spawn_session(compaction_prompt=...) is deprecated: the field never "
                "controlled compaction. Use prompt_prefix instead.",
                DeprecationWarning,
                stacklevel=2,
            )
            prompt_prefix = compaction_prompt
        task_id = self.task_id()
        request: dict[str, Any] = {"role": role, "prompt": prompt}
        if parent_session_ids is not None:
            request["parentSessionIds"] = parent_session_ids
        if continues_from is not None:
            request["continuesFrom"] = continues_from
        if prompt_prefix is not None:
            request["promptPrefix"] = prompt_prefix
        if labels is not None:
            request["labels"] = labels
        if metadata is not None:
            request["metadata"] = metadata
        if timeout_minutes is not None:
            request["timeoutMinutes"] = timeout_minutes
        return self.request(
            f"/tasks/{quote(task_id, safe='')}/sub-sessions",
            method="POST",
            body=request,
        )

    def read_task(self) -> Any:
        task_id = self.task_id()
        return self.request(f"/tasks/{quote(task_id, safe='')}")

    def read_task_sessions(self) -> Any:
        task_id = self.task_id()
        return self.request(f"/tasks/{quote(task_id, safe='')}/sessions")

    def read_milestones(self) -> Any:
        task_id = self.task_id()
        return self.request(f"/tasks/{quote(task_id, safe='')}/milestones")

    def budget(self) -> Budget:
        """The spend ceiling, what has gone, and what is left.

        Read it BEFORE composing a round rather than after taking a 429: a
        Manager that can see the ceiling coming can plan a shorter round, while
        one that cannot has exactly two behaviours available to it — stop far
        too early, or run into a refusal in the middle of a review round and
        lose the round.

        Read-only. There is no counterpart that writes it: the ceiling is set
        at task creation, and a Manager that wants more asks the user through
        `feedback.ask`.
        """
        task_id = self.task_id()
        response = self.request(f"/tasks/{quote(task_id, safe='')}/budget")
        return Budget(
            unit=response.get("unit", "tokens"),
            total=response.get("total"),
            spent=response.get("spent", 0),
            remaining=response.get("remaining"),
            reserved=response.get("reserved", 0),
            breakdown=response.get("breakdown", {}),
        )

    def read_loop_state(self) -> LoopStateRead:
        task_id = self.task_id()
        response = self.request(f"/tasks/{quote(task_id, safe='')}/loop-state")
        return LoopStateRead(state_json=response["stateJson"], etag=response["etag"])

    def write_loop_state(self, state_json: Any, etag: str) -> dict[str, Any]:
        task_id = self.task_id()
        return self.request(
            f"/tasks/{quote(task_id, safe='')}/loop-state",
            method="PUT",
            headers={"If-Match": etag},
            body=state_json,
        )

    def append_milestone_entry(
        self, *, entry_type: str, milestone_id: str, payload: Any
    ) -> dict[str, Any]:
        task_id = self.task_id()
        return self.request(
            f"/tasks/{quote(task_id, safe='')}/milestones/append",
            method="POST",
            body={
                "type": entry_type,
                "milestoneId": milestone_id,
                "payload": payload,
            },
        )

    def subscribe_events(self, session_id: str) -> Iterator[Any]:
        response = self.raw_request(
            f"/sessions/{quote(session_id, safe='')}/events",
            headers={"Accept": "text/event-stream"},
        )
        data_lines: list[str] = []
        for raw_line in response:
            line = raw_line.decode("utf-8").rstrip("\r\n")
            if line == "":
                if data_lines:
                    yield json.loads("\n".join(data_lines))
                    data_lines = []
                continue
            if line.startswith("data:"):
                data_lines.append(line[len("data:") :].lstrip())
        if data_lines:
            yield json.loads("\n".join(data_lines))

    def pause_session(self, session_id: str) -> Any:
        return self.request(
            f"/sessions/{quote(session_id, safe='')}/pause", method="POST"
        )

    def resume_session(self, session_id: str) -> Any:
        return self.request(
            f"/sessions/{quote(session_id, safe='')}/resume", method="POST"
        )

    def stop_session(self, session_id: str) -> Any:
        return self.request(
            f"/sessions/{quote(session_id, safe='')}/stop", method="POST"
        )

    def branch_session(self, session_id: str, request: Any) -> Any:
        return self.request(
            f"/sessions/{quote(session_id, safe='')}/branch",
            method="POST",
            body=request,
        )

    def cancel_session(self, session_id: str) -> Any:
        return self.request(f"/sessions/{quote(session_id, safe='')}", method="DELETE")

    def request(
        self,
        path: str,
        *,
        method: str = "GET",
        headers: dict[str, str] | None = None,
        body: Any | None = None,
    ) -> Any:
        response = self.raw_request(path, method=method, headers=headers, body=body)
        payload = response.read()
        if not payload:
            return None
        return json.loads(payload.decode("utf-8"))

    def raw_request(
        self,
        path: str,
        *,
        method: str = "GET",
        headers: dict[str, str] | None = None,
        body: Any | None = None,
    ):
        request_headers = {
            "Authorization": f"AhSdkToken {self.token}",
            **(headers or {}),
        }
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            request_headers.setdefault("Content-Type", "application/json")
        request = Request(
            f"{self.base_url}{path}",
            data=data,
            method=method,
            headers=request_headers,
        )
        try:
            return urlopen(request, timeout=self.timeout)
        except HTTPError as error:
            detail = _decode_error_detail(error)
            message = _problem_detail(detail) or f"HTTP {error.code}"
            # Typed contract refusals are matched on their code before the
            # status-based mapping: a `role_forbidden` is a 403 that is not a
            # token-scope violation, and the budget refusal below keeps its own
            # richer type.
            if _is_contract_error(detail) and not (
                error.code == 429 and _is_budget_refusal(detail)
            ):
                raise OperationRejected(
                    f"{detail['error']}: {detail['detail']}", error.code, detail
                ) from error
            if error.code == 403:
                raise SdkScopeViolation(message, error.code, detail) from error
            if error.code == 412:
                raise LoopStateConflict(message, error.code, detail) from error
            # Discriminated on the machine-readable code, never on the message:
            # the ask-COUNT ceiling is also a 429 and calls for a different
            # response — "this loop is looping" rather than "ask the user to
            # raise the spend ceiling".
            if error.code == 429 and _is_budget_refusal(detail):
                raise BudgetExhausted(message, error.code, detail) from error
            raise SdkError(message, error.code, detail) from error


def create_sdk(**options: Any) -> TaskOrchestrationSDK:
    return TaskOrchestrationSDK(**options)


def _is_contract_error(detail: Any) -> bool:
    return (
        isinstance(detail, dict)
        and detail.get("error") in CONTRACT_ERROR_CODES
        and isinstance(detail.get("detail"), str)
    )


def _is_budget_refusal(detail: Any) -> bool:
    return isinstance(detail, dict) and detail.get("error") == "budget_exhausted"


def _decode_error_detail(error: HTTPError) -> Any:
    payload = error.read()
    if not payload:
        return None
    try:
        return json.loads(payload.decode("utf-8"))
    except json.JSONDecodeError:
        return payload.decode("utf-8", errors="replace")


def _problem_detail(detail: Any) -> str | None:
    if isinstance(detail, dict) and isinstance(detail.get("detail"), str):
        return detail["detail"]
    return None
