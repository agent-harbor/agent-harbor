#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn one recorded fixture run into the files the WebUI views read.

Driven by scripts/record-webui-fixtures.sh; see
webui/app/src/stories/fixtures/recorded/README.md for what each output is and
which view consumes it. Standard library only.

Inputs (all produced by the prebuilt `ah`, i.e. production decoders):
  --session-events  `ah session-file inspect-ahr --json --events` of the live
                    recording (PTY data, resize, the recorder's session events)
  --native-events   the same, of `ah session import`'s AHR of the agent's
                    native session file (user input, thoughts, tool use/result)
  --traffic         `ah agent replay --print-llm-traffic --json` (bodies)
  --traffic-list    `ah --json session traffic --ahr ... --list` (LlmTrafficList)
  --traffic-details `ah --json session traffic --ahr ... --list --details`: each
                    exchange's detail as the real assembler builds it, whose
                    parsed `conversation` and `responseContent` the stand-ins
                    serve (the RAW LLM view's Turn and Conversation tabs)

The only reshaping done here (and nowhere hidden): scrubbing host paths and
names, coalescing PTY records into frames, trimming long strings inside JSON
request bodies, and the documented wire -> feed mapping in `feed_events`.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import subprocess
from pathlib import Path

SESSION_PREFIX = "fixture-"
BODY_STRING_LIMIT = 800  # chars kept of any one string inside a JSON request body
WIRE_STRING_LIMIT = 4000  # chars kept of any one string in a wire session event
FRAME_WINDOW_NS = 50_000_000  # coalesce PTY records written within 50 ms


class Scrubber:
    """Replace host-specific paths and names with stable placeholders."""

    def __init__(self, name: str, workdir: str, scratch: str) -> None:
        home = os.path.expanduser("~")
        user = os.path.basename(home)
        run_dir = os.path.dirname(workdir.rstrip("/"))
        pairs = [
            (workdir.rstrip("/"), f"/workspace/{name}"),
            (os.path.join(run_dir, "home"), "/home/fixture"),
            (os.path.join(run_dir, "codex-home"), "/home/fixture/.codex"),
            (os.path.join(run_dir, "ah-home"), "/home/fixture/.ah"),
            (run_dir, f"/tmp/{name}"),
            (scratch.rstrip("/"), "/tmp"),
            (home, "/home/fixture"),
        ]
        # Claude Code names a project directory after its path, '/' and '.'
        # turned into '-'.
        pairs += [(re.sub(r"[/.]", "-", o), re.sub(r"[/.]", "-", n)) for o, n in pairs if o]
        # Longest first, so a prefix never pre-empts the more specific path.
        self.pairs = sorted({p for p in pairs if p[0]}, key=lambda p: -len(p[0]))
        self.user_re = re.compile(rf"\b{re.escape(user)}\b") if user else None
        self.host = os.uname().nodename

    def text(self, s: str) -> str:
        for old, new in self.pairs:
            s = s.replace(old, new)
        if self.user_re:
            s = self.user_re.sub("fixture", s)
        if self.host:
            s = re.sub(rf"(origin_host[=\":\s]+){re.escape(self.host)}\b", r"\1fixture-host", s)
        return s

    def value(self, v):
        if isinstance(v, str):
            return self.text(v)
        if isinstance(v, list):
            return [self.value(x) for x in v]
        if isinstance(v, dict):
            return {self.text(k): self.value(x) for k, x in v.items()}
        return v


def trim_strings(v, limit: int):
    if isinstance(v, str):
        if len(v) > limit:
            return v[:limit] + f"…[fixture: trimmed {len(v) - limit} chars]"
        return v
    if isinstance(v, list):
        return [trim_strings(x, limit) for x in v]
    if isinstance(v, dict):
        return {k: trim_strings(x, limit) for k, x in v.items()}
    return v


def load(path: str):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def dump(path: Path, value) -> int:
    text = json.dumps(value, indent=1, ensure_ascii=False) + "\n"
    path.write_text(text, encoding="utf-8")
    return len(text.encode())


def agent_events(records):
    for r in records:
        if r.get("type") == "agent_event":
            try:
                yield r["timestamp_ns"], json.loads(r["payload"])
            except (KeyError, ValueError):
                continue


def ms_of(ev: dict, fallback_ns: int) -> int:
    """The wire `timestamp` in ms, as public_session_event_json normalizes it."""
    ts = ev.get("timestamp")
    if isinstance(ts, (int, float)):
        if ts > 1e17:  # ns
            return int(ts // 1_000_000)
        if ts > 1e14:  # µs
            return int(ts // 1000)
        if ts > 1e11:  # ms
            return int(ts)
        return int(ts * 1000)  # s
    return fallback_ns // 1_000_000


def iso(ms: int) -> str:
    import datetime

    return (
        datetime.datetime.fromtimestamp(ms / 1000, tz=datetime.timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


# ---------------------------------------------------------------- terminal ---


def pty_frames(records, scrub: Scrubber):
    """SSE `pty` data payloads, as stream_session_pty / pty_to_sse emit them."""
    frames = []
    buf, buf_ts = [], None

    def flush():
        nonlocal buf, buf_ts
        if buf:
            data = scrub.text("".join(buf)).encode("utf-8")
            frames.append(
                {
                    "type": "terminal",
                    "encoding": "base64",
                    "data": base64.b64encode(data).decode(),
                    "timestamp": buf_ts // 1_000_000,
                }
            )
        buf, buf_ts = [], None

    for r in records:
        t = r.get("type")
        if t == "resize":
            flush()
            frames.append(
                {
                    "type": "terminal_resize",
                    "cols": r["cols"],
                    "rows": r["rows"],
                    "timestamp": r["timestamp_ns"] // 1_000_000,
                }
            )
        elif t == "data":
            if buf_ts is not None and r["timestamp_ns"] - buf_ts > FRAME_WINDOW_NS:
                flush()
            if buf_ts is None:
                buf_ts = r["timestamp_ns"]
            buf.append(r.get("data", ""))
    flush()
    return frames


def asciicast(frames, title: str) -> str:
    size = next((f for f in frames if f["type"] == "terminal_resize"), {"cols": 120, "rows": 36})
    t0 = frames[0]["timestamp"] if frames else 0
    lines = [
        json.dumps(
            {"version": 2, "width": size["cols"], "height": size["rows"], "timestamp": t0 // 1000, "title": title}
        )
    ]
    for f in frames:
        t = (f["timestamp"] - t0) / 1000
        if f["type"] == "terminal":
            lines.append(json.dumps([round(t, 3), "o", base64.b64decode(f["data"]).decode("utf-8", "replace")]))
        else:
            lines.append(json.dumps([round(t, 3), "r", f"{f['cols']}x{f['rows']}"]))
    return "\n".join(lines) + "\n"


# ------------------------------------------------------------------ events ---

# Recorder-internal events that are not activity: the LLM traffic chunks belong
# to RAW LLM mode (llm-traffic.*.json), and the debug logs of the importer are
# the native records verbatim.
def keep_wire(ev: dict) -> bool:
    t = ev.get("type")
    if t == "llm_traffic":
        return False
    if t == "log" and ev.get("level") == "debug":
        return False
    # The recorder's protocol acknowledgement of a tool result: the importer's
    # tool_result (from the native session) carries the real output.
    if t == "tool_result" and ev.get("tool_output") == "protocol tool result accepted for snapshot":
        return False
    return True


# The conversation events the recorder fuses from the agent's native session
# file when it records an interactive session (`--agent-software`).
CONVERSATION_TYPES = {"user_input", "thought", "tool_use", "tool_result"}


def wire_events(live_records, native_records, session_id: str, scrub: Scrubber):
    out = []
    live = list(agent_events(live_records))
    native = list(agent_events(native_records))
    # A recording that fused the native session itself already has the
    # conversation: the imported copy would repeat every event.
    if any(ev.get("type") in CONVERSATION_TYPES for _, ev in live):
        native = [(ns, ev) for ns, ev in native if ev.get("type") not in CONVERSATION_TYPES]
    for ns, ev in live + native:
        if not keep_wire(ev):
            continue
        ev = dict(ev)
        ev.pop("ah_import", None)
        if "targetSessionId" in ev:
            ev["targetSessionId"] = session_id
        ev["timestamp"] = ms_of(ev, ns)
        out.append(trim_strings(scrub.value(ev), WIRE_STRING_LIMIT))
    # A tool's result never comes before the call: the recorder can stamp the
    # result (from the command trace) before it reads the call from the
    # agent's session file. Such a result takes its call's time.
    started = {}
    for e in out:
        if e.get("type") == "tool_use" and e.get("tool_execution_id"):
            started.setdefault(e["tool_execution_id"], e["timestamp"])
    for e in out:
        if e.get("type") == "tool_result" and e.get("tool_execution_id") in started:
            e["timestamp"] = max(e["timestamp"], started[e["tool_execution_id"]])
    out.sort(key=lambda e: (e["timestamp"], 1 if e.get("type") == "tool_result" else 0))
    return drop_composer_questions(out)


def normalized(text: str) -> str:
    return " ".join(str(text or "").split())


def drop_composer_questions(events):
    """Leave out the questions the recorder read off Claude Code's composer.

    The runner types each input into the composer and quits with `/exit`. An
    `ah` whose native-question recognizer predates the fix in
    crates/ah-scenario-format (`is_claude_composer_or_its_menu`) took both
    screens for `AskUserQuestion` pickers: the typed prompt (its wrapped
    lines as the "options", the banner above as the "prompt") and the
    slash-command menu under `❯ /exit`. They are the runner's keystrokes,
    not the agent's questions: the question, its awaiting-input pair and
    nothing else are dropped, keyed by the request id.
    """
    inputs = [normalized(e.get("content")) for e in events if e.get("type") == "user_input"]
    composer = set()
    for e in events:
        if e.get("type") != "agent_question" or ":native-question:" not in str(e.get("request")):
            continue
        prompt = str(e.get("prompt") or "").lstrip()
        typed = normalized(" ".join(str(o.get("label") or "") for o in e.get("options") or []))
        if prompt.startswith("❯") or (typed and any(i.startswith(typed) for i in inputs)):
            composer.add(e.get("request"))
    if not composer:
        return events
    kinds = {"agent_question", "session_awaiting_input", "session_awaiting_input_kind"}
    return [e for e in events if not (e.get("type") in kinds and e.get("request") in composer)]


def last_line(text: str) -> str | None:
    lines = [l for l in text.splitlines() if l.strip()]
    return lines[-1][:200] if lines else None


def strip_codex_chunk_header(text: str) -> str:
    # Codex's exec_command result: "Chunk ID: ..\nWall time: ..\nProcess exited
    # with code N\nOriginal token count: ..\nOutput:\n<output>"
    m = re.match(r"(?s)Chunk ID:.*?\nOutput:\n(.*)", text)
    return m.group(1) if m else text


def exit_code_of(text: str) -> int | None:
    m = re.search(r"Process exited with code (\d+)", text)
    return int(m.group(1)) if m else None


def git_file_edits(workdir: str, scrub: Scrubber):
    """file_edit/diff events for what the run changed, from the workspace's git."""
    if not os.path.isdir(os.path.join(workdir, ".git")):
        return []
    # Intent-to-add makes new files visible to `git diff HEAD`; everything is
    # compared against the initial commit, whatever the index holds.
    subprocess.run(["git", "-C", workdir, "add", "-A", "-N"], check=False, capture_output=True)
    numstat = subprocess.run(
        ["git", "-C", workdir, "diff", "HEAD", "--numstat"], capture_output=True, text=True, check=False
    ).stdout
    edits = []
    for line in numstat.splitlines():
        parts = line.split("\t")
        if len(parts) != 3:
            continue
        added, removed, path = parts
        diff = subprocess.run(
            ["git", "-C", workdir, "diff", "HEAD", "--", path], capture_output=True, text=True, check=False
        ).stdout
        old = subprocess.run(
            ["git", "-C", workdir, "show", f"HEAD:{path}"], capture_output=True, text=True, check=False
        )
        new_path = os.path.join(workdir, path)
        edits.append(
            {
                "path": path,
                "lines_added": int(added) if added.isdigit() else 0,
                "lines_removed": int(removed) if removed.isdigit() else 0,
                "diff": scrub.text(diff),
                "old_text": scrub.text(old.stdout) if old.returncode == 0 else "",
                "new_text": scrub.text(Path(new_path).read_text(encoding="utf-8", errors="replace"))
                if os.path.exists(new_path)
                else "",
            }
        )
    return edits


READ_TOOLS = {"Read", "read", "read_file", "view"}
PLAN_TOOLS = {"TodoWrite", "update_plan"}
QUESTION_TOOLS = {"AskUserQuestion", "request_user_input", "ask_user_question", "ask_user"}
SUBAGENT_TOOLS = {"Task", "Agent", "spawn_agent"}


def tool_feed_event(name: str, args: dict, output: str, session_id: str, ms: int, tid):
    """The dedicated feed event a native tool call stands for, if any."""
    if name in READ_TOOLS:
        path = args.get("file_path") or args.get("path") or args.get("absolute_path") or ""
        lines = output.count("\n") + (0 if output.endswith("\n") or not output else 1)
        offset = int(args.get("offset") or 1)
        ev = {"type": "file_read", "sessionId": session_id, "file_path": path, "ts": iso(ms)}
        if lines:
            ev["start_line"], ev["end_line"] = offset, offset + lines - 1
        return ev
    if name in PLAN_TOOLS:
        items = args.get("todos") or args.get("plan") or []
        entries = [
            {
                "content": i.get("content") or i.get("step") or "",
                "priority": i.get("priority", "medium"),
                "status": i.get("status", "pending"),
            }
            for i in items
            if isinstance(i, dict)
        ]
        is_update = any(x["status"] != "pending" for x in entries[1:]) or all(
            x["status"] == "completed" for x in entries
        )
        return {"type": "plan", "sessionId": session_id, "entries": entries, "is_update": is_update, "ts": iso(ms)}
    if name in QUESTION_TOOLS:
        qs = args.get("questions") or [args]
        q = qs[0] if qs and isinstance(qs[0], dict) else {}
        options = [
            {k: v for k, v in {"id": o.get("id"), "label": o.get("label", ""), "description": o.get("description")}.items() if v}
            for o in q.get("options", [])
            if isinstance(o, dict)
        ]
        kind = "multi_choice" if q.get("multiSelect") else ("single_choice" if options else "free_form")
        return {
            "type": "agent_question",
            "request": tid or "question",
            "kind": kind,
            "prompt": q.get("question") or q.get("prompt") or "",
            "options": options,
            "timestamp": ms,
        }
    if name in SUBAGENT_TOOLS:
        return {
            "type": "sub_agent",
            "subAgentId": tid or "sub-agent",
            "parentSessionId": session_id,
            "innerEvent": {
                "type": "thinking",
                "sessionId": session_id,
                "thought": args.get("description") or args.get("prompt") or args.get("message") or "",
                "ts": iso(ms),
            },
            "timestamp": ms,
        }
    return None


def mentions(args, path: str) -> bool:
    return path in json.dumps(args)


def feed_events(wire, session_id: str, edits):
    """The wire events, mapped onto the TS `SessionEvent` union the activity
    feed's convertSessionEventToCard renders today (js-libs/rest-client/src/types.ts):

      thought                  -> thinking
      tool_use + tool_result   -> tool_execution (paired by tool_execution_id),
                                  except for tools with a dedicated event:
                                  Read/read_file -> file_read,
                                  TodoWrite/update_plan -> plan,
                                  AskUserQuestion/request_user_input -> agent_question,
                                  Task/spawn_agent -> sub_agent (plus the tool_execution)
      user_input               -> user_input (ts as ISO)
      log (info/warn/error)    -> log (ts as ISO)
      orchestration            -> orchestration (unchanged)
      llm_request              -> llm_request (wire shape already matches)
      workspace git diff       -> file_edit + diff, placed at the last tool
                                  call that names the file (else at the end)
      first / last event       -> status running / completed, turn_complete
    """
    out = []
    results = {e.get("tool_execution_id"): e for e in wire if e["type"] == "tool_result"}
    tool_calls = []
    first_ms = wire[0]["timestamp"] if wire else 0
    last_ms = wire[-1]["timestamp"] if wire else 0
    out.append({"type": "status", "sessionId": session_id, "status": "running", "ts": iso(first_ms)})
    total_in = total_out = 0
    for e in wire:
        t, ms = e["type"], e["timestamp"]
        if t == "thought":
            out.append({"type": "thinking", "sessionId": session_id, "thought": e.get("thought", ""), "ts": iso(ms)})
        elif t == "log" and e.get("level") in ("info", "warn", "warning", "error"):
            out.append(
                {"type": "log", "sessionId": session_id, "level": e["level"], "message": e.get("message", ""), "ts": iso(ms)}
            )
        elif t == "orchestration":
            out.append(e)
        elif t == "user_input":
            out.append(
                {
                    "type": "user_input",
                    "sessionId": session_id,
                    "content": e.get("content", ""),
                    "input_type": e.get("input_type", "text"),
                    "user_name": "you",
                    "ts": iso(ms),
                }
            )
        elif t == "tool_use":
            res = results.get(e.get("tool_execution_id"), {})
            raw = res.get("tool_output", "")
            output = strip_codex_chunk_header(raw)
            code = exit_code_of(raw)
            if code is None and isinstance(res.get("exit_code"), int) and res["exit_code"] < 256:
                code = res["exit_code"]
            args = e.get("tool_args") if isinstance(e.get("tool_args"), dict) else {"input": e.get("tool_args")}
            name = e.get("tool_name", "")
            tid = e.get("tool_execution_id")
            # A dedicated event only for a call the agent actually carried out
            # (a refused or unknown tool stays a failed tool_execution card);
            # a question is shown however the agent's own answer turned out.
            ok = res.get("status") not in ("failed", "error")
            special = (
                tool_feed_event(name, args, output, session_id, ms, tid)
                if ok or name in QUESTION_TOOLS
                else None
            )
            if special is not None:
                out.append(special)
                tool_calls.append((ms, args, tid))
                if special["type"] != "sub_agent":
                    continue
            ev = {
                "type": "tool_execution",
                "sessionId": session_id,
                "tool_name": e.get("tool_name", "tool"),
                "tool_args": args,
                "tool_output": output,
                "tool_status": "failed" if (res.get("status") in ("failed", "error") or (code or 0) != 0) else "completed",
                "ts": iso(ms),
            }
            ll = last_line(output)
            if ll:
                ev["last_line"] = ll
            if code is not None:
                ev["exit_code"] = code
            out.append(ev)
            tool_calls.append((ms, args, e.get("tool_execution_id")))
        elif t == "llm_request":
            usage = e.get("usage") or {}
            tin = e.get("inputTokens", usage.get("input_tokens", 0)) or 0
            tout = e.get("outputTokens", usage.get("output_tokens", 0)) or 0
            total_in += tin
            total_out += tout
            out.append(
                {
                    "type": "llm_request",
                    "model": e.get("model", ""),
                    "messageCount": e.get("messageCount", 0),
                    "responseSummary": e.get("responseSummary", "")[:400],
                    "hasToolCalls": bool(e.get("hasToolCalls")),
                    "inputTokens": tin,
                    "outputTokens": tout,
                    "isSessionTied": bool(e.get("isSessionTied", True)),
                    "timestamp": ms,
                }
            )
    for ed in edits:
        at = [(ms, tid) for ms, args, tid in tool_calls if mentions(args, ed["path"])]
        ms, tid = at[-1] if at else (last_ms, None)
        ms += 1  # just after the tool call that made it
        out.append(
            {
                "type": "file_edit",
                "sessionId": session_id,
                "file_path": ed["path"],
                "lines_added": ed["lines_added"],
                "lines_removed": ed["lines_removed"],
                "diff_preview": ed["diff"][:4000],
                "ts": iso(ms),
            }
        )
        diff = {"type": "diff", "sessionId": session_id, "path": ed["path"], "ts": iso(ms)}
        if tid:
            diff["tool_execution_id"] = tid
        diff["old_text"] = ed["old_text"][:8000]
        diff["new_text"] = ed["new_text"][:8000]
        diff["truncated"] = len(ed["old_text"]) > 8000 or len(ed["new_text"]) > 8000
        out.append(diff)
    out.append(
        {
            "type": "turn_complete",
            "sessionId": session_id,
            "stop_reason": "end_turn",
            "input_tokens": total_in,
            "output_tokens": total_out,
            "ts": iso(last_ms),
        }
    )
    out.append({"type": "status", "sessionId": session_id, "status": "completed", "ts": iso(last_ms + 1)})

    def key(e):
        return e.get("timestamp") or 0 if "ts" not in e else int(
            __import__("datetime").datetime.fromisoformat(e["ts"].replace("Z", "+00:00")).timestamp() * 1000
        )

    out.sort(key=key)
    return out


# ------------------------------------------------------------- LLM traffic ---


def coalesce_sse_deltas(body: str) -> tuple[str, int]:
    """Merge runs of streaming delta events into one event each.

    The concatenated text is identical (an SSE parser accumulating deltas gets
    the same message); only the number of events shrinks. Handles OpenAI
    Responses (`response.*.delta`, string `delta`) and Anthropic Messages
    (`content_block_delta`, `delta.{text,thinking,partial_json}`). Returns the
    new body and how many events were merged away.
    """
    blocks = body.split("\n\n")
    out: list[tuple[str | None, dict | None, str]] = []  # (event, data, raw)
    merged = 0

    def parse(block: str):
        name, data = None, None
        for line in block.split("\n"):
            if line.startswith("event:"):
                name = line[6:].strip()
            elif line.startswith("data:"):
                try:
                    data = json.loads(line[5:].strip())
                except ValueError:
                    data = None
        return name, data

    def delta_key(name, data):
        if not isinstance(data, dict):
            return None
        if name and name.startswith("response.") and name.endswith(".delta") and isinstance(data.get("delta"), str):
            return (name, data.get("item_id"), data.get("output_index"), data.get("content_index"))
        if name == "content_block_delta" and isinstance(data.get("delta"), dict):
            d = data["delta"]
            field = next((f for f in ("text", "thinking", "partial_json") if isinstance(d.get(f), str)), None)
            if field:
                return (name, data.get("index"), d.get("type"), field)
        return None

    for block in blocks:
        name, data = parse(block)
        key = delta_key(name, data)
        if key and out and out[-1][0] is not None and delta_key(out[-1][0], out[-1][1]) == key:
            prev = out[-1][1]
            if key[0] == "content_block_delta":
                prev["delta"][key[3]] += data["delta"][key[3]]
            else:
                prev["delta"] += data["delta"]
            merged += 1
            continue
        out.append((name, data if key else None, block))

    def render(name, data, raw):
        if data is None:
            return raw
        return f"event: {name}\ndata: {json.dumps(data, ensure_ascii=False, separators=(',', ':'))}"

    return "\n\n".join(render(*x) for x in out), merged


def traffic_files(report, listing, parsed, session_id: str, scrub: Scrubber):
    listing = scrub.value(listing)
    listing["sessionId"] = session_id
    by_id = {x.get("exchangeId"): x for x in report.get("exchanges", [])}
    parsed_by_id = {d.get("summary", {}).get("id"): d for d in parsed or []}
    details = {}
    coalesced = [0]
    for summary in listing.get("exchanges", []):
        x = by_id.get(summary["id"])
        detail = {"summary": summary}
        # The assembler's own parse of the bodies, trimmed like the bodies.
        assembled = parsed_by_id.get(summary["id"]) or {}
        for field in ("conversation", "responseContent"):
            if assembled.get(field) is not None:
                detail[field] = scrub.value(trim_strings(assembled[field], BODY_STRING_LIMIT))
        if x:
            for side in ("request", "response"):
                part = x.get(side) or {}
                body = part.get("body")
                if body is None:
                    continue
                try:
                    body = json.dumps(trim_strings(json.loads(body), BODY_STRING_LIMIT), ensure_ascii=False)
                except ValueError:
                    body, n = coalesce_sse_deltas(body)
                    coalesced[0] += n
                p = {
                    "headers": scrub.value((part.get("head") or {}).get("headers", [])),
                    "body": scrub.text(body),
                }
                if part.get("missingChunks"):
                    p["missingChunks"] = part["missingChunks"]
                    p["incomplete"] = True
                detail[side] = p
        details[summary["id"]] = detail
    return listing, details, coalesced[0]


# -------------------------------------------------------------------- main ---


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--session-events", required=True)
    ap.add_argument("--native-events", required=True)
    ap.add_argument("--traffic", required=True)
    ap.add_argument("--traffic-list", required=True)
    ap.add_argument("--traffic-details", default=None)
    ap.add_argument("--scenario", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--agent", required=True)
    ap.add_argument("--agent-version", default="")
    ap.add_argument("--ah-version", default="")
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--scratch", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    scrub = Scrubber(a.name, a.workdir, a.scratch)
    session_id = SESSION_PREFIX + a.name.replace("_", "-")

    live = load(a.session_events)
    native = load(a.native_events)
    frames = pty_frames(live, scrub)
    wire = wire_events(live, native, session_id, scrub)
    edits = git_file_edits(a.workdir, scrub)
    feed = feed_events(wire, session_id, edits)
    parsed = load(a.traffic_details) if a.traffic_details else []
    listing, details, coalesced = traffic_files(
        load(a.traffic), load(a.traffic_list), parsed, session_id, scrub
    )

    sizes = {}
    sizes["pty-sse.json"] = dump(out / "pty-sse.json", frames)
    cast = asciicast(frames, a.name)
    (out / "terminal.cast").write_text(cast, encoding="utf-8")
    sizes["terminal.cast"] = len(cast.encode())
    sizes["events.wire.json"] = dump(out / "events.wire.json", wire)
    sizes["events.feed.json"] = dump(out / "events.feed.json", feed)
    sizes["llm-traffic.list.json"] = dump(out / "llm-traffic.list.json", listing)
    sizes["llm-traffic.exchanges.json"] = dump(out / "llm-traffic.exchanges.json", details)

    def tally(evs):
        counts: dict[str, int] = {}
        for e in evs:
            counts[e["type"]] = counts.get(e["type"], 0) + 1
        return dict(sorted(counts.items()))

    # The model the scenario's mock LLM served: the WebUI names the session's
    # agent rows after it (no fixture default; the wire's own requests may say
    # `unknown` when the agent's proxy does not report one).
    def served_model():
        named = lambda m: isinstance(m, str) and m.strip() and m != "unknown"
        for x in listing.get("exchanges", []):
            if x.get("inference") and named(x.get("model")):
                return x["model"]
        for e in wire:
            if e.get("type") == "llm_request" and named(e.get("model")):
                return e["model"]
        return None

    meta = {
        "name": a.name,
        "sessionId": session_id,
        "scenario": a.scenario,
        "agent": a.agent,
        "agentVersion": a.agent_version,
        "model": served_model(),
        "ahVersion": a.ah_version,
        "regenerate": f"just record-webui-fixtures {a.name}",
        "terminal": {
            "frames": len(frames),
            "bytes": sum(len(base64.b64decode(f["data"])) for f in frames if f["type"] == "terminal"),
        },
        "wireEventTypes": tally(wire),
        "feedEventTypes": tally(feed),
        "llmTraffic": {
            "exchanges": len(details),
            "threads": len(listing.get("threads", [])),
            "bodyStringLimit": BODY_STRING_LIMIT,
            "sseDeltaEventsCoalesced": coalesced,
        },
        "fileEdits": [e["path"] for e in edits],
        "sizes": sizes,
    }
    dump(out / "meta.json", meta)

    # Fail closed on leaks: nothing host-specific may remain.
    user = os.path.basename(os.path.expanduser("~"))
    for f in out.iterdir():
        text = f.read_text(encoding="utf-8")
        if f.name in ("pty-sse.json",):
            text += "".join(
                base64.b64decode(x["data"]).decode("utf-8", "replace") for x in frames if x["type"] == "terminal"
            )
        for needle in filter(None, [user, os.path.expanduser("~"), a.scratch, scrub.host if len(scrub.host) >= 6 else None]):
            if re.search(rf"(?<![A-Za-z0-9]){re.escape(needle)}(?![A-Za-z0-9])", text):
                raise SystemExit(f"{f}: still contains host-specific {needle!r}")
    print(json.dumps({"out": str(out), "sizes": sizes}, indent=1))


if __name__ == "__main__":
    main()
