# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import json
import os
import warnings
from collections.abc import Iterator
from dataclasses import dataclass
from typing import Any
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen


class SdkError(RuntimeError):
    """Base error raised for non-success TaskOrchestrationSDK responses."""

    def __init__(self, message: str, status: int, detail: Any | None = None):
        super().__init__(message)
        self.status = status
        self.detail = detail


class SdkScopeViolation(SdkError):
    """Raised when an SDK token is rejected by the task-scoped allowlist."""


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
        task_id = self._sdk.task_id()
        return self._sdk.request(
            f"/tasks/{quote(task_id, safe='')}/feedback",
            method="POST",
            body=request,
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
        timeout: float = 30.0,
    ):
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
        self.memory = MemoryClient(self)
        self.channels = ChannelClient(self)
        self.context_files = ContextFilesClient(self)
        self.feedback = FeedbackClient(self)

    def discover(self) -> dict[str, Any]:
        capabilities = self.request("/sdk")
        self._task_id = str(capabilities["taskId"])
        return capabilities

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
