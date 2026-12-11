#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Check a staging hub against what a proxy-only pin from `agents` sends it.

A proxy pinned from `agents` ahead of the hub's own release posts two things
the hub may not take yet: usage items numbered with `seq`
(`specs/LLM-Request-Capture.md` LRC-AREQ1, "Record numbers") and
account-limit observation batches that it replays after a lost answer and
numbers with gaps (`specs/Account-Limits-Dashboard.md`, "Push: every
collection point to the hub"). This script asks a staging hub how it answers
each, and prints one table row per check: expected, observed, OK.

  (a) `POST /api/v1/llm-proxy/usage`, one item carrying `seq`: an older hub
      refuses it `400` or `422` with a body that has **no** `code` member
      (its items deny unknown fields; production hub hff13 answers `422`
      with a plain-text body, which has no members at all;
      `specs/LLM-Request-Capture.md`, "A hub that does not take `seq`
      yet"). The row shows the status and the body's member names, never
      the body's text.
  (b) the same item without `seq`: `2xx`.
  (c) `POST /api/v1/account-limits/observations:batch` with a small valid
      batch, then the same batch again (same observation ids and
      `local_seq`): both `2xx`; the replay is acknowledged, not `409`.
  (d) a batch whose `local_seq` has a gap (n+1, n+3, n+4): `2xx`.

It also prints the version the hub reports at `/api/v1/version` (or
`/version`), when either answers.

Read-mostly, and nothing it sends names a real account or session: every id
is synthetic and starts `pinchk-<random>` (observation ids are random ULIDs,
the only form the hub takes). The observations it posts are stored under the
credential's device; their `local_seq` numbers start above the current Unix
time in milliseconds times 1000, so they never collide with a real sender's
numbers or with an earlier run of this script (a collision is a `409`, which
is what (c) must not see for a replay).

The service token is read from a file given by path, which must be a regular
file of mode 0600 (no group or other bits). It is sent only as the
`Authorization` header and is never printed, logged or put in an error
message.

Usage:

    scripts/pin_staging_check.py --hub https://staging.example \\
        --token-file ~/.config/ah/staging-proxy-token

Exit status: 0 when every check is OK, 1 when one is not, 2 when the
arguments or the token file are unusable.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import secrets
import stat
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any, Callable, Optional

# `crates/ah-rest-api-contract/src/llm_proxy.rs` LLM_PROXY_USAGE_PATH.
USAGE_PATH = "/api/v1/llm-proxy/usage"
# `crates/ah-rest-api-contract/src/account_limits.rs`
# ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH, under `/api/v1`.
OBSERVATIONS_PATH = "/api/v1/account-limits/observations:batch"
VERSION_PATHS = ("/api/v1/version", "/version")

SYNTHETIC_PREFIX = "pinchk-"
# `ah-account-limits` ObservationId: a ULID in Crockford base 32.
CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


class TokenFileError(Exception):
    """The token file is missing, unreadable, empty or not mode 0600."""


def read_token(path: str) -> str:
    """The service token in `path`, which must be a regular file of mode 0600.

    The messages of the errors raised name the path and the problem, never
    any of the file's content.
    """
    try:
        info = os.stat(path)
    except OSError as error:
        raise TokenFileError(f"{path}: {error.strerror}") from None
    if not stat.S_ISREG(info.st_mode):
        raise TokenFileError(f"{path}: not a regular file")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise TokenFileError(
            f"{path}: mode {stat.S_IMODE(info.st_mode):04o}, must be 0600 "
            "(no group or other access)"
        )
    try:
        with open(path, encoding="utf-8") as handle:
            token = handle.read().strip()
    except (OSError, UnicodeDecodeError):
        raise TokenFileError(f"{path}: cannot be read as UTF-8 text") from None
    if not token or any(character.isspace() for character in token):
        raise TokenFileError(f"{path}: must hold one token and nothing else")
    return token


@dataclass
class Answer:
    """What the hub answered: the status and the body parsed as JSON, if it was."""

    status: int
    body: Any

    @property
    def ok(self) -> bool:
        return 200 <= self.status < 300

    def keys(self) -> list[str]:
        """The member names of a JSON object body, sorted; [] otherwise."""
        return sorted(self.body) if isinstance(self.body, dict) else []

    def shape(self) -> str:
        """Status and body member names (and a `code` value), never body text."""
        shown = f"{self.status} keys={','.join(self.keys()) or '-'}"
        if isinstance(self.body, dict) and isinstance(self.body.get("code"), str):
            shown += f" code={self.body['code']}"
        return shown


class Hub:
    """A hub base URL and the token sent as `Authorization: Bearer`."""

    def __init__(self, base_url: str, token: str, timeout: float = 30.0):
        self.base_url = base_url.rstrip("/")
        self._token = token
        self.timeout = timeout

    def __repr__(self) -> str:
        # Never show the token, even in a traceback's locals.
        return f"Hub({self.base_url!r})"

    def request(self, method: str, path: str, payload: Any = None, auth: bool = True) -> Answer:
        data = None if payload is None else json.dumps(payload).encode()
        request = urllib.request.Request(self.base_url + path, data=data, method=method)
        request.add_header("Accept", "application/json")
        if data is not None:
            request.add_header("Content-Type", "application/json")
        if auth:
            request.add_header("Authorization", f"Bearer {self._token}")
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                return Answer(response.status, parse_json(response.read()))
        except urllib.error.HTTPError as error:
            return Answer(error.code, parse_json(error.read()))
        except (urllib.error.URLError, OSError) as error:
            # The reason names the host or the socket error, never a header.
            reason = getattr(error, "reason", error)
            raise SystemExit(f"cannot reach {self.base_url}{path}: {reason}") from None


def parse_json(raw: bytes) -> Any:
    try:
        return json.loads(raw) if raw else None
    except ValueError:
        return None


def ulid(timestamp_ms: int) -> str:
    """A fresh ULID (48-bit time, 80 random bits), as the hub's observation ids."""
    value = (timestamp_ms & ((1 << 48) - 1)) << 80 | secrets.randbits(80)
    return "".join(CROCKFORD[(value >> (5 * (25 - index))) & 0x1F] for index in range(26))


@dataclass
class Synthetic:
    """The synthetic identities one run uses; all start `pinchk-<random>`."""

    tag: str
    seq_base: int
    now_ms: int

    @classmethod
    def fresh(cls) -> "Synthetic":
        now_ms = int(time.time() * 1000)
        return cls(tag=SYNTHETIC_PREFIX + secrets.token_hex(4), seq_base=now_ms * 1000, now_ms=now_ms)

    def usage_item(self, seq: Optional[int]) -> dict:
        """One usage record item, as `LlmProxyUsageItem` serializes it."""
        item = {
            "capture_session_id": f"{self.tag}-capture",
            "ah_session_id": f"{self.tag}-session",
            "device_id": f"{self.tag}-device",
            # A digest of a synthetic value: no real token is named.
            "token_sha256": hashlib.sha256(f"{self.tag}-token".encode()).hexdigest(),
            "record": {
                "requestId": f"{self.tag}-request",
                "role": "main",
                "model": "pinchk-model",
                "estimated": False,
                "source": "remote-proxy",
                "startedAtMs": self.now_ms,
                "completedAtMs": self.now_ms,
                "timestamp": self.now_ms,
            },
        }
        if seq is not None:
            item["seq"] = seq
        return item

    def observation(self, local_seq: int) -> dict:
        """One window observation, as `AccountLimitObservationUpload` serializes it."""
        return {
            "observation_id": ulid(self.now_ms),
            "local_seq": local_seq,
            "account_id": f"claude:{self.tag}",
            "agent": "claude",
            "limit_provider": "anthropic",
            "window_kind": "rolling_5h",
            "scope": "",
            "label": "five_hour",
            "used_percent": 1.0,
            "status": "ok",
            "reset_at_ms": self.now_ms + 3_600_000,
            "window_seconds": 18_000,
            "observed_at_raw_ms": self.now_ms,
            "reset_basis": "absolute",
            "source": "proxy_header",
            "source_detail": "pinchk",
        }

    def batch(self, local_seqs: list[int]) -> dict:
        return {
            "sent_at_ms": self.now_ms,
            "observations": [self.observation(self.seq_base + seq) for seq in local_seqs],
        }


@dataclass
class Row:
    check: str
    expected: str
    observed: str
    ok: bool


def check_seq_refused(hub: Hub, ids: Synthetic) -> Row:
    answer = hub.request("POST", USAGE_PATH, {"items": [ids.usage_item(seq=1)]})
    # A body that is not a JSON object (hff13's plain-text 422) has no `code`.
    codeless = not (isinstance(answer.body, dict) and "code" in answer.body)
    ok = answer.status in (400, 422) and codeless
    return Row("(a) usage item with seq", "400 or 422, body without `code`", answer.shape(), ok)


def check_no_seq_taken(hub: Hub, ids: Synthetic) -> Row:
    answer = hub.request("POST", USAGE_PATH, {"items": [ids.usage_item(seq=None)]})
    return Row("(b) same item without seq", "2xx", answer.shape(), answer.ok)


def check_replay_acked(hub: Hub, ids: Synthetic) -> Row:
    batch = ids.batch([1, 2])
    first = hub.request("POST", OBSERVATIONS_PATH, batch)
    again = hub.request("POST", OBSERVATIONS_PATH, batch)
    observed = f"first {first.shape()}; replay {again.shape()}"
    return Row("(c) observations batch, then replayed", "2xx, then 2xx (not 409)", observed, first.ok and again.ok)


def check_gap_accepted(hub: Hub, ids: Synthetic) -> Row:
    # Above (c)'s numbers (1, 2): the gap is inside this batch.
    answer = hub.request("POST", OBSERVATIONS_PATH, ids.batch([3, 5, 6]))
    return Row("(d) batch with local_seq n+1,n+3,n+4", "2xx", answer.shape(), answer.ok)


CHECKS: tuple[Callable[[Hub, Synthetic], Row], ...] = (
    check_seq_refused,
    check_no_seq_taken,
    check_replay_acked,
    check_gap_accepted,
)


def hub_version(hub: Hub) -> Optional[str]:
    """The version the hub reports, from the first version route that answers."""
    for path in VERSION_PATHS:
        answer = hub.request("GET", path, auth=False)
        if answer.ok and isinstance(answer.body, dict) and answer.body.get("version"):
            version = str(answer.body["version"])
            build = answer.body.get("build_info")
            if isinstance(build, dict) and build.get("git_sha"):
                version += f" (git {build['git_sha']})"
            return f"{version} [{path}]"
    return None


def render(rows: list[Row]) -> str:
    header = Row("check", "expected", "observed", True)
    widths = [max(len(getattr(row, name)) for row in [header, *rows]) for name in ("check", "expected", "observed")]

    def line(row: Row, ok: str) -> str:
        cells = [row.check, row.expected, row.observed]
        return "| " + " | ".join(cell.ljust(width) for cell, width in zip(cells, widths)) + f" | {ok} |"

    rule = "|" + "|".join("-" * (width + 2) for width in widths) + "|----|"
    return "\n".join([line(header, "OK"), rule, *(line(row, "yes" if row.ok else "NO") for row in rows)])


def run(base_url: str, token: str, out=sys.stdout, ids: Optional[Synthetic] = None) -> int:
    hub = Hub(base_url, token)
    ids = ids or Synthetic.fresh()
    print(f"hub: {hub.base_url}", file=out)
    print(f"hub version: {hub_version(hub) or 'not reported'}", file=out)
    print(f"synthetic ids: {ids.tag}-*, local_seq base {ids.seq_base}", file=out)
    rows = [check(hub, ids) for check in CHECKS]
    print(render(rows), file=out)
    return 0 if all(row.ok for row in rows) else 1


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--hub", required=True, help="the staging hub's base URL")
    parser.add_argument("--token-file", required=True, help="file holding the service token, mode 0600")
    args = parser.parse_args(argv)
    try:
        token = read_token(os.path.expanduser(args.token_file))
    except TokenFileError as error:
        print(f"pin_staging_check: {error}", file=sys.stderr)
        return 2
    return run(args.hub, token)


if __name__ == "__main__":
    sys.exit(main())
