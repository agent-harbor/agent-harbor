#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Does the remote LLM proxy see the fleet's traffic? (LSM8-D11, part 1)

Read-only. For one hour (default: the last full UTC hour) it compares what the
remote proxy counted with what other sources saw, and prints one table: each
pair, the ratio proxy / other, and a verdict per line and overall.

- ``bypass``: the other side is much higher (more than 1.5x the proxy's);
- ``idle``: they agree within 25%;
- ``inconclusive``: the sources cannot be compared, with the reason.

Sources, all read with credentials this host already holds:

- the proxy's own series in Prometheus (``--prometheus``, the fleet's server;
  its HTTP API needs no credential): ``ah_llm_proxy_usage_exchanges_total``,
  ``ah_llm_proxy_usage_tokens_total``, ``ah_llm_proxy_account_tokens_total``,
  ``ah_llm_proxy_account_window_utilization_ratio``,
  ``ah_llm_proxy_capture_sessions_active``, ``ah_llm_proxy_account_live_sessions``;
- the hub's sessions and their LLM exchange records, through the ``ah`` CLI
  (``ah session list`` and ``ah session traffic --export jsonl``), which
  authenticates with the session ``ah login`` stored for the hub. The script
  never reads, prints or stores a credential.

What (b) can and cannot see: it compares each account's window rise with the
fleet's MEDIAN proxy dollars per point, so it sees a NON-uniform bypass (some
accounts used much more than the proxy counted for them) and is blind to a
uniform undercount (every account missing the same share): no meter weights
exist to turn the providers' percentages into tokens. A 1-point rise on the
whole-percent header is too coarse to judge and reads ``inconclusive``.

Account names never reach the output: accounts are shown as ``a-1``, ``a-2``,
... in the order of their proxy token count. The traffic records carry no
token counts for exchanges the proxy logged (metadata only), so the hub side
is compared in exchanges, and the token pair says why it is inconclusive.

Usage: scripts/proxy_usage_coverage.py [--hour-end 2026-12-01T13:00:00Z]
       [--hub URL] [--prometheus URL] [--json]
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import json
import subprocess
import sys
import urllib.parse
import urllib.request

DEFAULT_HUB = "http://macbook-2012.home.arpa:39030"
DEFAULT_PROMETHEUS = "http://high-mem-server.home.arpa:9090"
BYPASS_RATIO = 1.5
IDLE_TOLERANCE = 0.25
CLI_TIMEOUT_SECS = 300


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--hub", default=DEFAULT_HUB, help="the hub's REST URL")
    parser.add_argument("--prometheus", default=DEFAULT_PROMETHEUS)
    parser.add_argument(
        "--hour-end",
        help="end of the hour compared, UTC ISO-8601 (default: the last full hour)",
    )
    parser.add_argument("--json", action="store_true", help="print the rows as JSON")
    parser.add_argument("--workers", type=int, default=6, help="parallel traffic reads")
    return parser.parse_args(argv)


def hour_window(hour_end: str | None) -> tuple[dt.datetime, dt.datetime]:
    if hour_end:
        end = dt.datetime.fromisoformat(hour_end.replace("Z", "+00:00"))
    else:
        end = dt.datetime.now(dt.timezone.utc).replace(minute=0, second=0, microsecond=0)
    return end - dt.timedelta(hours=1), end


# --- Prometheus -----------------------------------------------------------


def prom_query(base: str, query: str, at: dt.datetime) -> list[dict]:
    url = f"{base}/api/v1/query?" + urllib.parse.urlencode(
        {"query": query, "time": f"{at.timestamp():.3f}"}
    )
    with urllib.request.urlopen(url, timeout=30) as response:
        body = json.load(response)
    if body.get("status") != "success":
        raise RuntimeError(f"Prometheus refused {query!r}: {body.get('error')}")
    return body["data"]["result"]


def prom_scalar(base: str, query: str, at: dt.datetime) -> float | None:
    result = prom_query(base, query, at)
    return float(result[0]["value"][1]) if result else None


def prom_by(base: str, query: str, at: dt.datetime, label: str) -> dict[str, float]:
    return {
        sample["metric"].get(label, ""): float(sample["value"][1])
        for sample in prom_query(base, query, at)
    }


def utilization_movement(base: str, start: dt.datetime, end: dt.datetime) -> dict[str, float]:
    """Per account, how far the 5-hour window's used share rose in the hour
    (summed rises, so a reset inside the hour does not cancel the use before
    it), from the limit headers the proxy reports."""
    url = f"{base}/api/v1/query_range?" + urllib.parse.urlencode(
        {
            "query": 'max by (account) (ah_llm_proxy_account_window_utilization_ratio{window="rolling_5h",scope=""})',
            "start": f"{start.timestamp():.0f}",
            "end": f"{end.timestamp():.0f}",
            "step": "60",
        }
    )
    with urllib.request.urlopen(url, timeout=60) as response:
        body = json.load(response)
    moved: dict[str, float] = {}
    for series in body["data"]["result"]:
        values = [float(value) for _, value in series["values"]]
        moved[series["metric"].get("account", "")] = sum(
            max(0.0, after - before) for before, after in zip(values, values[1:])
        )
    return moved


# --- The hub, through the ah CLI -------------------------------------------


def ah_json(args: list[str]) -> object:
    completed = subprocess.run(
        ["ah", *args], capture_output=True, text=True, timeout=CLI_TIMEOUT_SECS, check=False
    )
    if completed.returncode != 0:
        raise RuntimeError(f"ah {args[0]} {args[1]} failed: {completed.stderr.strip()[:300]}")
    return completed.stdout


def list_pages(hub: str, extra: list[str], stop=None, max_pages: int = 12) -> list[dict]:
    """Every page of `ah session list` (50 a page: larger pages time out on a
    loaded hub), until there is no next page or `stop(items)` says so."""
    items: list[dict] = []
    for page in range(1, max_pages + 1):
        body = json.loads(
            ah_json(
                ["session", "list", "--server", hub, *extra, "--per-page", "50", "--page", str(page), "--json"]
            )
        )
        items.extend(body["items"])
        if not body.get("nextPage") or not body["items"] or (stop and stop(body["items"])):
            break
    return items


def sessions_in_hour(hub: str, start: dt.datetime) -> tuple[list[dict], int, bool]:
    """The sessions that ran during the hour: every running one, and the ones
    that ended after it began (from the newest pages of all sessions). Returns
    them, the running count, and whether the pages read reached back to the
    hour's start (False: some ended sessions may be missing)."""
    running = list_pages(hub, ["--status", "running"])

    def before_start(items: list[dict]) -> bool:
        updated = items[-1].get("updatedAt") or items[-1].get("ended_at")
        return bool(updated) and parse_time(updated) < start

    recent = list_pages(hub, [], stop=before_start, max_pages=6)
    by_id = {session["id"]: session for session in running}
    reached = bool(recent) and before_start(recent)
    for session in recent:
        ended = session.get("ended_at")
        if ended and parse_time(ended) >= start:
            by_id.setdefault(session["id"], session)
    return list(by_id.values()), len(running), reached


def parse_time(value: str) -> dt.datetime:
    return dt.datetime.fromisoformat(value.replace("Z", "+00:00"))


def exchanges_of(hub: str, session_id: str, start_ms: int, end_ms: int) -> dict:
    """The session's inference exchanges inside the hour, by origin and by
    account (the account name stays inside this process)."""
    out = ah_json(["session", "traffic", session_id, "--server", hub, "--export", "jsonl"])
    counts = {"proxy": 0, "other": 0, "accounts": {}, "error": None}
    for line in out.splitlines():
        if not line.strip():
            continue
        record = json.loads(line).get("ah", {})
        if not record.get("inference"):
            continue
        started = record.get("startedAtMs") or 0
        if not start_ms <= started < end_ms:
            continue
        origin = "proxy" if record.get("origin") == "remote-proxy" else "other"
        counts[origin] += 1
        account = record.get("account") or ""
        counts["accounts"][account] = counts["accounts"].get(account, 0) + 1
    return counts


# --- The table --------------------------------------------------------------


def verdict(proxy: float | None, other: float | None) -> tuple[str, float | None]:
    if proxy is None or other is None:
        return "inconclusive", None
    if other == 0 and proxy == 0:
        return "idle", None
    if proxy == 0:
        return "bypass", 0.0
    ratio = proxy / other if other else float("inf")
    if other > BYPASS_RATIO * proxy:
        return "bypass", ratio
    if abs(ratio - 1.0) <= IDLE_TOLERANCE:
        return "idle", ratio
    return "inconclusive", ratio


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    start, end = hour_window(args.hour_end)
    prom = args.prometheus
    rows: list[dict] = []

    def row(name: str, proxy, other, note: str = "", forced: str | None = None) -> None:
        result, ratio = verdict(proxy, other)
        rows.append(
            {
                "pair": name,
                "proxy": proxy,
                "other": other,
                "ratio": ratio,
                "verdict": forced or result,
                "note": note,
            }
        )

    # (a) exchanges and tokens over the hour.
    proxy_exchanges = prom_scalar(prom, "sum(increase(ah_llm_proxy_usage_exchanges_total[1h]))", end)
    proxy_tokens = prom_by(
        prom, "sum by (type) (increase(ah_llm_proxy_usage_tokens_total[1h]))", end, "type"
    )
    # The proxy's usage records waiting for, or lost on the way to, the hub
    # (LRC-AREQ1): what the hub can hold for the hour.
    feed_buffered = prom_scalar(prom, "max_over_time(sum(ah_llm_proxy_ingest_buffer_entries)[1h:1m])", end)
    feed_dropped = prom_scalar(prom, "sum(increase(ah_llm_proxy_ingest_dropped_total[1h]))", end)
    sessions, running_count, reached = sessions_in_hour(args.hub, start)
    start_ms, end_ms = int(start.timestamp() * 1000), int(end.timestamp() * 1000)
    hub_proxy = hub_other = 0
    failures = 0
    failure_reasons: dict[str, int] = {}
    hub_accounts: dict[str, int] = {}
    sessions_active = sessions_via_proxy = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = {
            pool.submit(exchanges_of, args.hub, session["id"], start_ms, end_ms): session
            for session in sessions
        }
        for future in concurrent.futures.as_completed(futures):
            try:
                counts = future.result()
            except Exception as error:  # one unreadable session must not hide the rest
                failures += 1
                reason = type(error).__name__
                failure_reasons[reason] = failure_reasons.get(reason, 0) + 1
                continue
            hub_proxy += counts["proxy"]
            hub_other += counts["other"]
            if counts["proxy"] + counts["other"]:
                sessions_active += 1
            if counts["proxy"]:
                sessions_via_proxy += 1
            for account, count in counts["accounts"].items():
                hub_accounts[account] = hub_accounts.get(account, 0) + count
    hub_total = hub_proxy + hub_other
    row(
        "(a1) exchanges in the hour: proxy usage_exchanges_total vs hub exchange records",
        proxy_exchanges,
        float(hub_total),
        f"{len(sessions)} hub sessions read, {failures} unreadable"
        + (f" ({', '.join(f'{n} {r}' for r, n in sorted(failure_reasons.items()))})" if failures else "")
        + ("" if reached else "; the newest pages did not reach the hour's start"),
        forced="inconclusive" if hub_total == 0 and (proxy_exchanges or 0) > 0 else None,
    )
    row(
        "(a1b) the proxy's usage feed to the hub: records buffered (hour max) / dropped (hour)",
        feed_buffered,
        feed_dropped,
        "a backlog here means the hub cannot yet hold the hour's records, so (a1) and (c2) "
        "under-count the hub side",
        forced="inconclusive" if (feed_buffered or 0) > 100 or (feed_dropped or 0) > 0 else "idle",
    )
    row(
        "(a2) hub exchange records the proxy did not log (device-side origin)",
        float(hub_proxy),
        float(hub_total),
        f"{hub_other} records with another origin",
    )
    output = proxy_tokens.get("output")
    row(
        "(a3) tokens in the hour: proxy usage_tokens_total vs hub session usage",
        sum(proxy_tokens.values()) if proxy_tokens else None,
        None,
        "the hub's exchange records hold no token counts for exchanges the proxy logged "
        f"(metadata only); proxy output tokens {output:,.0f} = {output / 3600:,.0f}/s, "
        f"cache reads {proxy_tokens.get('cache_read', 0):,.0f}"
        if output is not None
        else "no proxy token series",
        forced="inconclusive",
    )

    # (b) per account: the provider's own utilization movement vs the proxy's tokens.
    moved = utilization_movement(prom, start, end)
    # Dollars at list price weigh input, output and cache tokens as the
    # providers' meters roughly do (cache reads are cheap); raw tokens, which
    # cache reads dominate, would not track the window's movement.
    account_tokens = prom_by(
        prom,
        "sum by (account) (increase(ah_llm_proxy_usage_list_price_cost_usd_total[1h]))",
        end,
        "account",
    )
    names = sorted(set(moved) | set(account_tokens), key=lambda name: -account_tokens.get(name, 0.0))
    alias = {name: f"a-{index}" for index, name in enumerate(names, start=1)}
    per_pct = [
        account_tokens[name] / (moved[name] * 100)
        for name in names
        if moved.get(name, 0) > 0.005 and account_tokens.get(name, 0) > 0
    ]
    per_pct.sort()
    median = per_pct[len(per_pct) // 2] if per_pct else None
    quiet = 0
    for name in names:
        used = moved.get(name, 0.0) * 100
        tokens = account_tokens.get(name, 0.0)
        if used < 0.5:
            if tokens < 1.0:
                quiet += 1
                continue
            rows.append(
                {
                    "pair": f"(b) {alias[name]}: 5h-window used-share rise vs proxy list-price USD",
                    "proxy": tokens,
                    "other": used,
                    "ratio": None,
                    "verdict": "inconclusive",
                    "note": "the window moved < 0.5 pts (the header is whole percents) while the proxy priced the traffic",
                }
            )
            continue
        expected = median * used if median else None
        result, ratio = verdict(tokens, expected)
        if used < 1.5 and result == "bypass":
            # One whole-percent step: the header's rounding alone is up to a
            # point, so a shortfall here says nothing.
            result = "inconclusive"
        rows.append(
            {
                "pair": f"(b) {alias[name]}: 5h-window used-share rise ({used:.0f} pts) vs proxy list-price USD",
                "proxy": tokens,
                "other": expected,
                "ratio": ratio,
                "verdict": result if median else "inconclusive",
                "note": "other = USD the fleet's median USD per point predicts (no meter weights exist to convert)",
            }
        )
    if quiet:
        rows.append(
            {
                "pair": f"(b) {quiet} more accounts: window still and no proxy traffic",
                "proxy": 0.0,
                "other": 0.0,
                "ratio": None,
                "verdict": "idle",
                "note": "",
            }
        )

    # (c) sessions routed to the proxy.
    capture = prom_scalar(prom, "avg_over_time(sum(ah_llm_proxy_capture_sessions_active)[1h:1m])", end)
    live = prom_scalar(prom, "avg_over_time(sum(ah_llm_proxy_account_live_sessions)[1h:1m])", end)
    rows.append(
        {
            "pair": "(c1) sessions: proxy account_live_sessions (hour avg) vs hub running sessions",
            "proxy": live,
            "other": float(running_count),
            "ratio": (live / running_count) if live is not None and running_count else None,
            "verdict": "idle"
            if live is not None and running_count and live >= running_count * (1 - IDLE_TOLERANCE)
            else "bypass"
            if live is not None and running_count > BYPASS_RATIO * live
            else "inconclusive",
            "note": (f"capture_sessions_active hour avg {capture:.0f}; " if capture is not None else "")
            + "the proxy holding MORE sessions than the hub runs is no bypass",
        }
    )
    row(
        "(c2) hub sessions with exchanges in the hour that went through the proxy",
        float(sessions_via_proxy),
        float(sessions_active),
        "",
    )

    # Overall: a bypass on a fleet-wide line, or on more than a third of the
    # accounts whose window moved, is a bypass; idle needs every fleet-wide
    # line idle; anything else is inconclusive.
    fleet = [r for r in rows if not r["pair"].startswith("(b)")]
    moving = [r for r in rows if r["pair"].startswith("(b)") and r["ratio"] is not None]
    if any(r["verdict"] == "bypass" for r in fleet) or (
        moving and sum(r["verdict"] == "bypass" for r in moving) * 3 > len(moving)
    ):
        overall = "bypass"
    elif all(r["verdict"] == "idle" for r in fleet):
        overall = "idle"
    else:
        overall = "inconclusive"
    caveat = (
        "no sign of non-uniform bypass; a uniform undercount cannot be excluded: no meter weights exist"
        if overall != "bypass"
        else "a non-uniform bypass on the lines marked bypass"
    )
    if args.json:
        print(
            json.dumps(
                {
                    "start": start.isoformat(),
                    "end": end.isoformat(),
                    "rows": rows,
                    "overall": overall,
                    "caveat": caveat,
                },
                indent=2,
            )
        )
        return 0
    print(f"Hour {start:%Y-%m-%d %H:%M}Z to {end:%H:%M}Z")
    print(
        "(b) compares each account with the fleet's median proxy USD per window point: it can show a "
        "non-uniform bypass only; a uniform undercount reads idle (no meter weights exist)."
    )
    print(f"| pair | proxy | other | proxy/other | verdict | note |")
    print("|---|---|---|---|---|---|")
    fmt = lambda value: "-" if value is None else f"{value:,.1f}" if value < 100 else f"{value:,.0f}"
    for r in rows:
        ratio = "-" if r["ratio"] is None else f"{r['ratio']:.2f}"
        print(f"| {r['pair']} | {fmt(r['proxy'])} | {fmt(r['other'])} | {ratio} | {r['verdict']} | {r['note']} |")
    print(f"Overall: {overall} ({caveat})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
