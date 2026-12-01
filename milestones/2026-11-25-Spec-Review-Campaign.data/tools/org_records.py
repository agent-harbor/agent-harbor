#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Bookkeeping records as org-mode files: one top-level heading per record, its fields in a property drawer.

    * Heading text
    :PROPERTIES:
    :ID: unique-key
    :STATE: checked
    :END:

The org file is the source of truth (human-readable and editable, readable by the daemon's workspace index,
see `specs/Workspace-Index.md`); nothing else holds the same state. A record is a dict: ``heading`` plus the
properties, upper-cased in the file and lower-cased here. Values are one line (a newline becomes a space).

``write_file`` replaces the file atomically (temp file, then rename) under an exclusive lock, so a reader never
sees half a file and two writers do not interleave. ``read_file`` takes the shared lock.

Library use: ``parse``, ``dump``, ``read_file``, ``write_file``, ``table_read``, ``table_write``.
"""
from __future__ import annotations

import fcntl
import os
import re
import tempfile
from pathlib import Path

_PROP = re.compile(r"^:([A-Za-z0-9_-]+):\s?(.*)$")


def parse(text: str) -> list[dict[str, str]]:
    records: list[dict[str, str]] = []
    cur: dict[str, str] | None = None
    in_drawer = False
    for line in text.splitlines():
        if line.startswith("* "):
            cur = {"heading": line[2:].strip()}
            records.append(cur)
            in_drawer = False
        elif cur is not None and line.strip() == ":PROPERTIES:":
            in_drawer = True
        elif line.strip() == ":END:":
            in_drawer = False
        elif cur is not None and in_drawer:
            m = _PROP.match(line.strip())
            if m:
                cur[m.group(1).lower()] = m.group(2).strip()
    return records


def _one_line(v: object) -> str:
    return " ".join(str(v).split())


def dump(records: list[dict[str, str]]) -> str:
    out = ["# Generated and edited by the spec-review pipeline; the property drawers are the data.\n"]
    for r in records:
        out.append(f"* {_one_line(r.get('heading', ''))}\n:PROPERTIES:\n")
        out.extend(f":{k.upper()}: {_one_line(v)}\n" for k, v in r.items() if k != "heading")
        out.append(":END:\n")
    return "".join(out)


def read_file(path: Path) -> list[dict[str, str]]:
    if not path.is_file():
        return []
    with path.open("r", encoding="utf-8") as fh:
        fcntl.flock(fh, fcntl.LOCK_SH)
        return parse(fh.read())


def write_file(path: Path, records: list[dict[str, str]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    lock = path.with_name(path.name + ".lock")
    with lock.open("a") as lk:
        fcntl.flock(lk, fcntl.LOCK_EX)
        fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=path.name + ".")
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(dump(records))
            os.replace(tmp, path)
        except BaseException:
            Path(tmp).unlink(missing_ok=True)
            raise


def table_read(path: Path, columns: list[str], heading: str) -> list[list[str]]:
    """Rows of a table whose columns are the properties `columns` (the first is the record's heading)."""
    return [[r.get(c, "") for c in columns] for r in read_file(path)]


def table_write(path: Path, columns: list[str], rows: list[list[str]]) -> None:
    write_file(path, [{"heading": r[0], **{c: v for c, v in zip(columns, r)}} for r in rows])
