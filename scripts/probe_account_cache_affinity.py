#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Probe prompt-cache account affinity through `llm-api-proxy raw-tls-mitm-launch`.

RAR1 (`milestones/2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org`,
`specs/3rd-Party-Agents/Prompt-Caching.md` § "Per-Account Prompt-Cache Isolation
and Empirical MITM Research Protocol", scenarios F8/F9 of
`specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`).

Every scenario replays one byte-identical prefix (>= 4,096 tokens) through the
raw TLS MITM, which rewrites the account-bound headers (`Authorization`,
`x-api-key`, `chatgpt-account-id`, `OpenAI-Organization`) to whichever
credential profile is active and records an account-attributed ledger
(`<out-dir>/cache-affinity-ledger.jsonl`). The probe reads the ledger and
classifies each scenario:

  control          A -> A: the second turn must read the prefix, else the run
                   is inconclusive (prefix divergence or below the minimum).
  cross-account    A -> B with every account-bound header rewritten: does B
                   read A's prefix (shared) or write it again (isolated)?
  cross-account-authorization-only
                   A -> B rewriting only `Authorization` (B's other account
                   headers stay A's): does the provider refuse it?
  same-org         A -> A2, two keys of one organization: shared or isolated?
  wait-out         A -> (wait dt) -> A for each dt: did the prefix survive?
  after-429        A -> 429 -> (wait dt) -> A: does a throttled request evict?
  f8               the response is held for dt in {60, 180, 600, 900}s: does
                   the client survive the hold, and is A's prefix still warm?
  native           user-supplied agent commands run under account A, then
                   resumed under account B, attributed by the credential each
                   presented (no rewrite).

Two modes:

  simulator (CI)   runs against `llm-api-proxy account-cache-simulator`, the
                   deterministic multi-tenant provider model, on a virtual
                   clock. Its outcomes are known in advance, so the run checks
                   the probe pipeline itself and exits non-zero on a mismatch.
                   They are NOT provider measurements.
  real             runs against a provider with credential profiles you
                   supply (`--account ID=PROFILE.json`); costs real money, so
                   it requires `--confirm-real-spend`.

Credential profile JSON (the format `raw-tls-mitm-launch --account-credential`
reads): {"upstream_account_fingerprint": "org-...", "headers":
{"x-api-key": "..."}}. Credential material stays in those files; the ledger and
this report carry profile ids and hashes only.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import http.client
import json
import os
import shlex
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
TARGET_DIR = (
    Path(os.environ["CARGO_TARGET_DIR"])
    if os.environ.get("CARGO_TARGET_DIR")
    else REPO_ROOT / "target"
)

# Placeholder origin for `--origin`: the driver reaches the MITM through
# HTTPS_PROXY (CONNECT), so this TEST-NET-1 address (RFC 5737) is never dialed.
PLACEHOLDER_ORIGIN = "192.0.2.1:443"
# The Codex subscription host and path: the MITM treats `/backend-api/codex/responses`
# as inference only on chatgpt.com. The driver reaches it through the MITM, which
# routes it to the local simulator, so nothing leaves the machine.
SIM_HOST = "chatgpt.com"
SIM_PATH = "/backend-api/codex/responses"
PREFIX_WORDS = 4096
F8_DELTAS = (60, 180, 600, 900)
SIM_TTL_SECONDS = 300
SIM_FAULT_HEADER = "x-ah-sim-fault"
SIM_RESET_HEADER = "x-ah-sim-reset-seconds"
SIM_HOLD_HEADER = "x-ah-sim-hold-seconds"

PROVIDERS = {
    "anthropic": {
        "host": "api.anthropic.com",
        "path": "/v1/messages",
        "dialect": "anthropic-messages",
        "extra_headers": {"anthropic-version": "2023-06-01"},
    },
    "openai": {
        "host": "api.openai.com",
        "path": "/v1/responses",
        "dialect": "openai-responses",
        "extra_headers": {},
    },
}


# --------------------------------------------------------------------------
# Prompt construction
# --------------------------------------------------------------------------


def prefix_text(seed: str, words: int = PREFIX_WORDS) -> str:
    """A deterministic prefix of `words` whitespace-separated words.

    The simulator counts one token per word; real tokenizers count at least
    one token per word for these strings, so the prefix clears every
    provider's minimum cacheable length (4,096 tokens is the largest
    documented minimum). `seed` makes each scenario's prefix distinct so no
    scenario finds a prefix another one warmed.
    """
    return " ".join(f"{seed}-{index}" for index in range(words))


def request_body(dialect: str, model: str, prefix: str, question: str, cache_key: str) -> dict[str, Any]:
    if dialect == "anthropic-messages":
        return {
            "model": model,
            "max_tokens": 8,
            "system": [
                {"type": "text", "text": prefix, "cache_control": {"type": "ephemeral"}}
            ],
            "messages": [{"role": "user", "content": question}],
        }
    return {
        "model": model,
        "prompt_cache_key": cache_key,
        "max_output_tokens": 16,
        "store": False,
        "input": [
            {"role": "developer", "content": prefix},
            {"role": "user", "content": question},
        ],
    }


# --------------------------------------------------------------------------
# Driver (runs as the child of raw-tls-mitm-launch)
# --------------------------------------------------------------------------


def drive(plan_path: Path) -> int:
    """Execute one scenario plan: switches, turns, waits and native commands."""
    plan = json.loads(plan_path.read_text())
    proxy = urllib.parse.urlsplit(os.environ["HTTPS_PROXY"])
    ca_file = os.environ["AH_RAW_TLS_MITM_CA_CERT"]
    context = ssl.create_default_context(cafile=ca_file)
    results: list[dict[str, Any]] = []
    prefix = plan["prefix"]
    turn = 0
    for step in plan["steps"]:
        kind = step["kind"]
        if kind == "switch":
            Path(plan["active_account_file"]).write_text(step["account"] + "\n")
            continue
        if kind == "wait":
            seconds = int(step["seconds"])
            if plan.get("simulator_url"):
                # Virtual time: the simulator's clock jumps, nothing sleeps.
                simulator_post(plan["simulator_url"], "/__sim/advance-clock", {"seconds": seconds})
            else:
                time.sleep(seconds)
            results.append({"kind": "wait", "seconds": seconds})
            continue
        if kind == "exec":
            started = time.monotonic()
            completed = subprocess.run(step["argv"], check=False)
            results.append(
                {
                    "kind": "exec",
                    "label": step["label"],
                    "exit_code": completed.returncode,
                    "elapsed_seconds": round(time.monotonic() - started, 3),
                }
            )
            continue
        if kind != "turn":
            raise SystemExit(f"unknown plan step kind {kind!r}")
        turn += 1
        body = request_body(
            plan["dialect"], plan["model"], prefix, f"Reply with OK. Probe turn {turn}.", plan["cache_key"]
        )
        headers = {
            "content-type": "application/json",
            "connection": "close",
            # The agent's own (placeholder) credential: the MITM replaces every
            # account-bound header with the active profile's.
            "authorization": "Bearer probe-placeholder-credential",
            **plan.get("extra_headers", {}),
            **step.get("headers", {}),
        }
        timeout = step.get("client_timeout_seconds")
        connection = http.client.HTTPSConnection(
            proxy.hostname, proxy.port, context=context, timeout=timeout
        )
        connection.set_tunnel(plan["host"], 443)
        started = time.monotonic()
        record: dict[str, Any] = {"kind": "turn", "turn": turn, "label": step["label"]}
        try:
            connection.request("POST", plan["path"], body=json.dumps(body), headers=headers)
            response = connection.getresponse()
            payload = response.read()
            record.update({"status": response.status, "timed_out": False, "bytes": len(payload)})
        except (TimeoutError, socket.timeout):
            record.update({"status": None, "timed_out": True})
        except OSError as error:
            record.update({"status": None, "timed_out": False, "error": str(error)})
        finally:
            connection.close()
        record["elapsed_seconds"] = round(time.monotonic() - started, 3)
        results.append(record)
    Path(plan["result_path"]).write_text(json.dumps(results, indent=2) + "\n")
    return 0


def simulator_post(base_url: str, path: str, payload: dict[str, Any]) -> Any:
    request = urllib.request.Request(
        base_url + path,
        data=json.dumps(payload).encode(),
        headers={"content-type": "application/json"},
        method="POST",
    )
    # The simulator is plain loopback HTTP: never route it through a proxy.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=10) as response:
        return json.loads(response.read())


# --------------------------------------------------------------------------
# Orchestration
# --------------------------------------------------------------------------


@dataclass
class Scenario:
    name: str
    steps: list[dict[str, Any]]
    initial_account: str | None
    # Sim mode: the outcome the documented-boundary model must produce.
    expect: dict[str, Any] = field(default_factory=dict)
    note: str = ""


def turn_step(label: str, **extra: Any) -> dict[str, Any]:
    return {"kind": "turn", "label": label, **extra}


def build_scenarios(args: argparse.Namespace, accounts: dict[str, str | None]) -> list[Scenario]:
    """Scenario plans for the selected account roles."""
    a, b, a2 = accounts["a"], accounts["b"], accounts["same_org"]
    simulated = args.mode == "simulator"
    scenarios: list[Scenario] = []
    selected = set(args.scenario or [])

    def wanted(name: str) -> bool:
        return not selected or name in selected

    if wanted("control") and a:
        scenarios.append(
            Scenario("control", [turn_step("A warm-up"), turn_step("A replay")], a,
                     expect={"replay_read": True})
        )
    if wanted("cross-account") and a and b:
        scenarios.append(
            Scenario(
                "cross-account",
                [turn_step("A warm-up"), {"kind": "switch", "account": b}, turn_step("B replay")],
                a,
                expect={"replay_read": False, "replay_status": 200},
            )
        )
    if wanted("cross-account-authorization-only") and a and b and accounts.get("b_authorization_only"):
        scenarios.append(
            Scenario(
                "cross-account-authorization-only",
                [
                    turn_step("A warm-up"),
                    {"kind": "switch", "account": accounts["b_authorization_only"]},
                    turn_step("B replay, Authorization rewritten only"),
                ],
                a,
                expect={"replay_status": 403},
            )
        )
    if wanted("same-org") and a2 and accounts.get("same_org_base"):
        base = accounts["same_org_base"]
        scenarios.append(
            Scenario(
                "same-org",
                [turn_step("key 1 warm-up"), {"kind": "switch", "account": a2}, turn_step("key 2 replay")],
                base,
                expect={"replay_read": True},
            )
        )
    if wanted("wait-out") and a:
        for seconds in args.wait_seconds:
            scenarios.append(
                Scenario(
                    f"wait-out-{seconds}s",
                    [turn_step("A warm-up"), {"kind": "wait", "seconds": seconds}, turn_step(f"A after {seconds}s")],
                    a,
                    expect={"replay_read": seconds <= SIM_TTL_SECONDS},
                )
            )
    if wanted("after-429") and a:
        if simulated:
            for seconds in args.wait_seconds:
                scenarios.append(
                    Scenario(
                        f"after-429-{seconds}s",
                        [
                            turn_step("A warm-up"),
                            turn_step("A throttled", headers={SIM_FAULT_HEADER: "rate_limit", SIM_RESET_HEADER: str(seconds)}),
                            {"kind": "wait", "seconds": seconds},
                            turn_step(f"A after 429 + {seconds}s"),
                        ],
                        a,
                        expect={"replay_read": seconds <= SIM_TTL_SECONDS, "throttled_status": 429},
                    )
                )
        else:
            scenarios.append(
                Scenario("after-429", [], a, note="not run: a real provider's 429 cannot be scripted; "
                         "rerun with an account that is currently rate-limited")
            )
    if wanted("f8") and a:
        if simulated:
            for seconds in args.f8_seconds:
                scenarios.append(
                    Scenario(
                        f"f8-hold-{seconds}s",
                        [
                            turn_step("A warm-up"),
                            turn_step(
                                f"A held {seconds}s",
                                headers={SIM_HOLD_HEADER: str(seconds)},
                                client_timeout_seconds=args.client_timeout_seconds * args.time_scale,
                            ),
                            turn_step("A after hold"),
                        ],
                        a,
                        expect={
                            "client_survived": seconds < args.client_timeout_seconds,
                            "replay_read": seconds <= SIM_TTL_SECONDS,
                        },
                    )
                )
        else:
            scenarios.append(
                Scenario("f8", [], a, note="not run: holding a response for dt is a simulator capability; "
                         "real-provider client-timeout survival is measured with --mode simulator")
            )
    if wanted("native") and args.native_command_a:
        steps = [{"kind": "exec", "label": "native A", "argv": shlex.split(args.native_command_a)}]
        if args.native_command_b:
            steps.append({"kind": "exec", "label": "native B", "argv": shlex.split(args.native_command_b)})
        scenarios.append(Scenario("native", steps, None))
    return scenarios


def find_binary(name: str, explicit: str | None) -> str:
    if explicit:
        if Path(explicit).is_file():
            return explicit
        raise SystemExit(f"{name} not found: {explicit}")
    for candidate in (TARGET_DIR / "debug" / name, TARGET_DIR / "release" / name):
        if candidate.is_file():
            return str(candidate)
    found = shutil.which(name)
    if found:
        return found
    raise SystemExit(f"{name} not found in {TARGET_DIR}/{{debug,release}} or PATH; run `just probe-account-cache-affinity`")


def find_shim(explicit: str | None) -> str:
    if explicit:
        return explicit
    suffix = ".dylib" if sys.platform == "darwin" else ".so"
    for directory in (TARGET_DIR / "debug", TARGET_DIR / "debug" / "deps", TARGET_DIR / "release" / "deps"):
        matches = sorted(directory.glob(f"libah_command_trace_shim*{suffix}")) if directory.is_dir() else []
        if matches:
            return str(matches[0])
    raise SystemExit("command-trace shim not found; build ah-command-trace-shim (the just recipe does)")


def resolve_origins(host: str) -> list[str]:
    origins: list[str] = []
    for info in socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM):
        address = info[4][0]
        origin = f"[{address}]:443" if ":" in address else f"{address}:443"
        if origin not in origins:
            origins.append(origin)
    return origins


def start_simulator(proxy_bin: str, work: Path, args: argparse.Namespace) -> tuple[subprocess.Popen[bytes], str]:
    """Start the simulator with two subscription accounts and one two-key org."""
    config = {
        "ttl_seconds": SIM_TTL_SECONDS,
        "min_cacheable_tokens": 1024,
        "time_scale": args.time_scale,
        "credentials": [
            {"token": "sim-tok-a", "account_id": "acct-a", "cache_partition": "chatgpt:acct-a", "require_account_header": True},
            {"token": "sim-tok-b", "account_id": "acct-b", "cache_partition": "chatgpt:acct-b", "require_account_header": True},
            {"token": "sim-sk-org1-key1", "account_id": "org1-key1", "organization": "org-1", "cache_partition": "org:org-1"},
            {"token": "sim-sk-org1-key2", "account_id": "org1-key2", "organization": "org-1", "cache_partition": "org:org-1"},
        ],
    }
    config_path = work / "simulator.json"
    config_path.write_text(json.dumps(config, indent=2))
    ready = work / "simulator.ready"
    process = subprocess.Popen(
        [proxy_bin, "account-cache-simulator", "--config", str(config_path), "--ready-file", str(ready)],
        stdout=(work / "simulator.stdout.log").open("wb"),
        stderr=(work / "simulator.stderr.log").open("wb"),
    )
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if ready.is_file() and ready.read_text().strip():
            return process, ready.read_text().strip()
        if process.poll() is not None:
            raise SystemExit(f"simulator exited early; see {work / 'simulator.stderr.log'}")
        time.sleep(0.05)
    process.kill()
    raise SystemExit("simulator did not become ready within 30s")


def simulator_profiles(work: Path) -> dict[str, Path]:
    profiles = {
        "sim-codex-a": {"upstream_account_fingerprint": "chatgpt:acct-a",
                        "headers": {"authorization": "Bearer sim-tok-a", "chatgpt-account-id": "acct-a"}},
        "sim-codex-b": {"upstream_account_fingerprint": "chatgpt:acct-b",
                        "headers": {"authorization": "Bearer sim-tok-b", "chatgpt-account-id": "acct-b"}},
        "sim-codex-b-authorization-only": {
            "upstream_account_fingerprint": "chatgpt:acct-b",
            "headers": {"authorization": "Bearer sim-tok-b", "chatgpt-account-id": "acct-b"},
            "rewrite_only": ["authorization"],
        },
        "sim-api-org1-key1": {"upstream_account_fingerprint": "org:org-1",
                              "headers": {"authorization": "Bearer sim-sk-org1-key1", "openai-organization": "org-1"}},
        "sim-api-org1-key2": {"upstream_account_fingerprint": "org:org-1",
                              "headers": {"authorization": "Bearer sim-sk-org1-key2", "openai-organization": "org-1"}},
    }
    paths = {}
    for name, profile in profiles.items():
        path = work / "profiles" / f"{name}.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(profile))
        paths[name] = path
    return paths


def authorization_only_profile(source: Path, work: Path, account: str) -> Path | None:
    """B's profile narrowed to rewrite `Authorization` only, when B has more."""
    profile = json.loads(source.read_text())
    headers = {name.lower() for name in profile.get("headers", {})}
    if "authorization" not in headers or len(headers) < 2:
        return None
    profile["rewrite_only"] = ["authorization"]
    path = work / "profiles" / f"{account}-authorization-only.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(profile))
    os.chmod(path, 0o600)
    return path


def run_scenario(
    scenario: Scenario,
    *,
    args: argparse.Namespace,
    proxy_bin: str,
    shim: str,
    work: Path,
    profiles: dict[str, Path],
    target: dict[str, Any],
    simulator_url: str | None,
) -> dict[str, Any]:
    out_dir = work / scenario.name
    out_dir.mkdir(parents=True, exist_ok=True)
    active_file = out_dir / "active-account"
    if scenario.initial_account:
        active_file.write_text(scenario.initial_account + "\n")
    prefix = prefix_text(f"{scenario.name}-{args.run_id}")
    plan = {
        "host": target["host"],
        "path": target["path"],
        "dialect": target["dialect"],
        "model": args.model,
        "extra_headers": target["extra_headers"],
        "cache_key": f"rar1-{scenario.name}-{args.run_id}",
        "prefix": prefix,
        "active_account_file": str(active_file),
        "simulator_url": simulator_url,
        "result_path": str(out_dir / "driver-result.json"),
        "steps": scenario.steps,
    }
    plan_path = out_dir / "plan.json"
    plan_path.write_text(json.dumps(plan))
    command = [
        proxy_bin,
        "raw-tls-mitm-launch",
        "--out-dir", str(out_dir / "mitm"),
        "--route", f"{target['host']}={target['upstream']}",
        "--disable-http2",
        "--cache-affinity-ledger",
        "--ah-session-id", f"rar1-{scenario.name}",
        "--child-env-template", "HTTPS_PROXY=http://{mitm_addr}",
        "--shim", shim,
    ]
    for origin in target["origins"]:
        command.extend(["--origin", origin])
    if scenario.initial_account:
        for name, path in profiles.items():
            command.extend(["--account-credential", f"{name}={path}"])
        command.extend(["--active-account-file", str(active_file)])
    command.extend(["--", sys.executable, str(Path(__file__).resolve()), "drive", "--plan", str(plan_path)])
    env = os.environ.copy()
    env.setdefault("AH_CMDTRACE_LOG", "0")
    started = time.monotonic()
    completed = subprocess.run(command, env=env, capture_output=True, text=True, check=False)
    elapsed = round(time.monotonic() - started, 3)
    ledger_path = out_dir / "mitm" / "cache-affinity-ledger.jsonl"
    ledger = (
        [json.loads(line) for line in ledger_path.read_text().splitlines() if line.strip()]
        if ledger_path.is_file()
        else []
    )
    summary_path = out_dir / "mitm" / "cache-affinity-summary.json"
    driver_path = out_dir / "driver-result.json"
    return {
        "scenario": scenario.name,
        "launcher_exit_code": completed.returncode,
        "elapsed_seconds": elapsed,
        "prefix_sha256": hashlib.sha256(prefix.encode()).hexdigest(),
        "ledger": ledger,
        "summary": json.loads(summary_path.read_text()) if summary_path.is_file() else None,
        "driver": json.loads(driver_path.read_text()) if driver_path.is_file() else [],
        "stderr_tail": completed.stderr[-2000:],
        "out_dir": str(out_dir),
    }


def classify(scenario: Scenario, run: dict[str, Any]) -> dict[str, Any]:
    """Reduce a scenario run to the measured facts and check simulator expectations."""
    turns = [step for step in run["driver"] if step.get("kind") == "turn"]
    ledger = run["ledger"]
    final = ledger[-1] if ledger else None
    facts: dict[str, Any] = {
        "statuses": [turn.get("status") for turn in turns],
        "credentials": [entry["credential_id"] for entry in ledger],
        "fingerprints": [entry["upstream_account_fingerprint"] for entry in ledger],
        "cache_read_tokens": [entry["cache_read_tokens"] for entry in ledger],
        "cache_creation_tokens": [entry["cache_creation_tokens"] for entry in ledger],
        "cross_account_cache_cold_reset": [entry["account"]["crossAccountCacheColdReset"] for entry in ledger],
        "models": sorted({entry["model"] for entry in ledger}),
    }
    if turns:
        facts["replay_status"] = turns[-1].get("status")
        facts["client_survived"] = all(not turn.get("timed_out") and turn.get("status") for turn in turns[:-1])
    if final is not None and turns and turns[-1].get("status") and 200 <= turns[-1]["status"] < 300:
        facts["replay_read"] = final["cache_read_tokens"] > 0
    throttled = [turn.get("status") for turn in turns if turn.get("status") == 429]
    if throttled:
        facts["throttled_status"] = 429
    if scenario.name == "control" and facts.get("replay_read") is False:
        facts["verdict"] = "inconclusive: the A -> A control missed"
    mismatches = {
        key: {"expected": expected, "measured": facts.get(key)}
        for key, expected in scenario.expect.items()
        if facts.get(key) != expected
    }
    return {"facts": facts, "mismatches": mismatches}


def markdown_table(report: dict[str, Any]) -> str:
    lines = [
        f"Run {report['run_id']} ({report['date']}, mode `{report['mode']}`, provider `{report['provider']}`, "
        f"model `{report['model']}`):",
        "",
        "| Scenario | Credentials (ledger order) | HTTP | `cache_read` | `cache_write` | Cold reset | Outcome |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for result in report["scenarios"]:
        if result.get("note"):
            lines.append(f"| {result['scenario']} | — | — | — | — | — | {result['note']} |")
            continue
        facts = result["facts"]
        outcome = "matches model" if not result["mismatches"] else f"MISMATCH {result['mismatches']}"
        if report["mode"] == "real":
            outcome = facts.get("verdict", "measured")
        lines.append(
            "| {name} | {creds} | {status} | {read} | {write} | {cold} | {outcome} |".format(
                name=result["scenario"],
                creds=" → ".join(facts["credentials"]),
                status=", ".join(str(s) for s in facts["statuses"]),
                read=", ".join(str(v) for v in facts["cache_read_tokens"]),
                write=", ".join(str(v) for v in facts["cache_creation_tokens"]),
                cold=", ".join("yes" if v else "no" for v in facts["cross_account_cache_cold_reset"]),
                outcome=outcome,
            )
        )
    return "\n".join(lines)


def run(args: argparse.Namespace) -> int:
    proxy_bin = find_binary("llm-api-proxy", args.llm_api_proxy)
    shim = find_shim(args.shim)
    work = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp(prefix="rar1-probe-"))
    work.mkdir(parents=True, exist_ok=True)
    simulator: subprocess.Popen[bytes] | None = None
    try:
        if args.mode == "simulator":
            simulator, simulator_url = start_simulator(proxy_bin, work, args)
            profiles = simulator_profiles(work)
            target = {
                "host": SIM_HOST,
                "path": SIM_PATH,
                "dialect": "openai-responses",
                "extra_headers": {},
                "upstream": simulator_url,
                "origins": [PLACEHOLDER_ORIGIN],
            }
            accounts = {
                "a": "sim-codex-a",
                "b": "sim-codex-b",
                "b_authorization_only": "sim-codex-b-authorization-only",
                "same_org_base": "sim-api-org1-key1",
                "same_org": "sim-api-org1-key2",
            }
            args.model = args.model or "sim-model"
            provider = "simulator"
        else:
            if not args.confirm_real_spend:
                raise SystemExit("--mode real sends billable requests; pass --confirm-real-spend")
            if not args.model:
                raise SystemExit("--mode real requires --model")
            provider = args.provider
            spec = PROVIDERS[provider]
            simulator_url = None
            profiles = {}
            for item in args.account:
                name, _, path = item.partition("=")
                if not path or not Path(path).is_file():
                    raise SystemExit(f"--account expects ID=PROFILE.json, got {item!r}")
                profiles[name] = Path(path)
            accounts = {"a": args.account_a, "b": args.account_b, "same_org": args.same_org_account,
                        "same_org_base": args.account_a if args.same_org_account else None}
            for role, name in accounts.items():
                if name and name not in profiles:
                    raise SystemExit(f"{role} account {name!r} has no --account profile")
            if args.account_b:
                narrowed = authorization_only_profile(profiles[args.account_b], work, args.account_b)
                if narrowed:
                    profiles[f"{args.account_b}-authorization-only"] = narrowed
                    accounts["b_authorization_only"] = f"{args.account_b}-authorization-only"
            target = {
                "host": spec["host"],
                "path": spec["path"],
                "dialect": spec["dialect"],
                "extra_headers": spec["extra_headers"],
                "upstream": f"https://{spec['host']}",
                "origins": resolve_origins(spec["host"]),
            }
        scenarios = build_scenarios(args, accounts)
        if not scenarios:
            raise SystemExit("no scenario is runnable with the given accounts")
        results = []
        for scenario in scenarios:
            if not scenario.steps:
                results.append({"scenario": scenario.name, "note": scenario.note})
                continue
            run_result = run_scenario(
                scenario, args=args, proxy_bin=proxy_bin, shim=shim, work=work,
                profiles=profiles, target=target, simulator_url=simulator_url,
            )
            outcome = classify(scenario, run_result)
            results.append({**run_result, **outcome})
            print(f"{scenario.name}: {outcome['facts']['statuses']} read={outcome['facts']['cache_read_tokens']}"
                  f" write={outcome['facts']['cache_creation_tokens']}"
                  f"{' MISMATCH ' + json.dumps(outcome['mismatches']) if outcome['mismatches'] else ''}",
                  file=sys.stderr)
        report = {
            "run_id": args.run_id,
            "date": dt.date.today().isoformat(),
            "mode": args.mode,
            "provider": provider,
            "model": args.model,
            "work_dir": str(work),
            "scenarios": results,
        }
        report_path = Path(args.out) if args.out else work / "report.json"
        report_path.write_text(json.dumps(report, indent=2) + "\n")
        print(markdown_table(report))
        print(f"\nreport: {report_path}", file=sys.stderr)
        failed = [
            r["scenario"] for r in results
            if not r.get("note") and (r["launcher_exit_code"] != 0 or not r["ledger"]
                                      or (args.mode == "simulator" and r["mismatches"]))
        ]
        if failed:
            print(f"failed scenarios: {failed}", file=sys.stderr)
            return 1
        return 0
    finally:
        if simulator is not None:
            simulator.terminate()
            try:
                simulator.wait(timeout=10)
            except subprocess.TimeoutExpired:
                simulator.kill()


# --------------------------------------------------------------------------
# Real-agent F8 hold (RAR5 calibration)
# --------------------------------------------------------------------------
#
# `agent-hold` measures a real agent binary's client HTTP timeout
# T_client_max(agent) and same-account warm-prefix survival across a held wait
# (`specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md` F8/F9).
# The agent runs under `raw-tls-mitm-launch`, whose route sends its inference
# endpoint to a local hold-forward backend: the backend holds the agent's
# first inference request of a run for dt BEFORE forwarding it upstream, so
# the held request costs nothing until it is released, then forwards it to
# the real provider with the agent's own headers and streams the answer back.
# Every inference request (the held one, any client retry, the warm-up) is
# recorded with its arrival time relative to the held request and the
# provider-reported cache usage of its response.
#
# Credentials never leave the agent's own login: the agent reads its normal
# home (Claude Code's keychain / ~/.codex/auth.json) and the backend relays
# its headers verbatim; nothing here reads, stores or prints them.

AGENT_HOLD_TARGETS: dict[str, dict[str, Any]] = {
    # Claude Code reaches the MITM through ANTHROPIC_BASE_URL (the transport
    # `ah agent start` uses for transparent capture), so the MITM sees the
    # loopback host; Codex reaches it through HTTPS_PROXY (CONNECT).
    "claude": {
        "host": "api.anthropic.com",
        "route_host": "127.0.0.1",
        "inference_prefixes": ("/v1/messages",),
        "inference_exclude": ("/v1/messages/count_tokens",),
        "ca_args": ["--inject-node-extra-ca", "--inject-curl-ca"],
        "child_env": ["ANTHROPIC_BASE_URL={mitm_url}"],
    },
    "codex": {
        "host": "chatgpt.com",
        "route_host": "chatgpt.com",
        "inference_prefixes": ("/backend-api/codex/responses",),
        "inference_exclude": (),
        "ca_args": ["--inject-codex-ca", "--inject-curl-ca", "--inject-node-extra-ca"],
        "child_env": [
            "HTTPS_PROXY=http://{mitm_addr}",
            "https_proxy=http://{mitm_addr}",
            "NO_PROXY=localhost,127.0.0.1,::1",
            "no_proxy=localhost,127.0.0.1,::1",
        ],
    },
}

HOP_BY_HOP_HEADERS = {
    "connection", "keep-alive", "proxy-connection", "transfer-encoding", "te", "trailer",
    "upgrade", "host", "content-length", "accept-encoding",
}


def usage_from_response(body: bytes) -> dict[str, Any]:
    """Provider-reported token usage of an Anthropic Messages or OpenAI
    Responses answer (JSON or SSE). Only counters are returned."""
    usage: dict[str, Any] = {}

    def fold(payload: Any) -> None:
        if not isinstance(payload, dict):
            return
        anthropic = payload.get("usage") or (payload.get("message") or {}).get("usage")
        if isinstance(anthropic, dict) and "input_tokens" in anthropic:
            for key in ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"):
                if anthropic.get(key) is not None:
                    usage[key] = anthropic[key]
        response = payload.get("response")
        if isinstance(response, dict) and isinstance(response.get("usage"), dict):
            openai = response["usage"]
            usage["input_tokens"] = openai.get("input_tokens")
            usage["cached_tokens"] = (openai.get("input_tokens_details") or {}).get("cached_tokens")

    text = body.decode("utf-8", errors="replace")
    try:
        fold(json.loads(text))
    except ValueError:
        for line in text.splitlines():
            if line.startswith("data:"):
                try:
                    fold(json.loads(line[5:].strip()))
                except ValueError:
                    continue
    return usage


class HoldForwardBackend:
    """A loopback HTTP backend for one upstream host that holds the first
    inference request for `hold_seconds`, then forwards everything upstream."""

    def __init__(self, agent: str, hold_seconds: int, ledger: Path):
        import http.server
        import threading

        target = AGENT_HOLD_TARGETS[agent]
        self.host = target["host"]
        self.inference_prefixes = target["inference_prefixes"]
        self.inference_exclude = target["inference_exclude"]
        self.hold_seconds = hold_seconds
        self.ledger = ledger
        self.lock = threading.Lock()
        self.held_at: float | None = None
        self.records: list[dict[str, Any]] = []
        backend = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_args: Any) -> None:  # keep the probe quiet
                return

            def do_GET(self) -> None:  # noqa: N802
                backend.handle(self)

            def do_POST(self) -> None:  # noqa: N802
                backend.handle(self)

            def do_PUT(self) -> None:  # noqa: N802
                backend.handle(self)

            def do_DELETE(self) -> None:  # noqa: N802
                backend.handle(self)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}"

    def is_inference(self, method: str, path: str) -> bool:
        path = path.split("?", 1)[0]
        return (
            method == "POST"
            and path.startswith(self.inference_prefixes)
            and not path.startswith(self.inference_exclude)
        )

    def handle(self, request: Any) -> None:
        arrived = time.monotonic()
        length = int(request.headers.get("content-length") or 0)
        body = request.rfile.read(length) if length else b""
        if request.headers.get("upgrade", "").lower() == "websocket":
            # No WebSocket relay here: refuse, so the agent uses its HTTP/SSE
            # transport (the one whose timeout is measured).
            request.send_response(404)
            request.send_header("content-length", "0")
            request.end_headers()
            self.record({"method": request.command, "path": request.path, "websocket_refused": True,
                         "arrived_s": self.relative(arrived)})
            return
        inference = self.is_inference(request.command, request.path)
        held = False
        if inference and self.hold_seconds > 0:
            with self.lock:
                if self.held_at is None:
                    self.held_at = arrived
                    held = True
        entry: dict[str, Any] = {
            "method": request.command,
            "path": request.path.split("?", 1)[0],
            "inference": inference,
            "held": held,
            "arrived_s": self.relative(arrived),
        }
        if held:
            time.sleep(self.hold_seconds)
            entry["released_s"] = self.relative(time.monotonic())
        headers = {
            name: value for name, value in request.headers.items()
            if name.lower() not in HOP_BY_HOP_HEADERS
        }
        headers["accept-encoding"] = "identity"
        upstream = http.client.HTTPSConnection(self.host, 443, timeout=600)
        captured = bytearray()
        try:
            upstream.request(request.command, request.path, body=body or None, headers=headers)
            response = upstream.getresponse()
            entry["status"] = response.status
            # Writes to the agent side fail once an agent has abandoned the
            # request; the upstream answer is still read in full so its cache
            # usage after the hold is recorded.
            client_alive = True
            try:
                request.send_response(response.status)
                for name, value in response.getheaders():
                    if name.lower() not in HOP_BY_HOP_HEADERS:
                        request.send_header(name, value)
                request.send_header("connection", "close")
                request.end_headers()
            except OSError:
                client_alive = False
            while True:
                chunk = response.read(16384)
                if not chunk:
                    break
                if inference and len(captured) < 4 * 1024 * 1024:
                    captured.extend(chunk)
                if client_alive:
                    try:
                        request.wfile.write(chunk)
                        request.wfile.flush()
                    except OSError:
                        client_alive = False
            entry["client_received_response"] = client_alive
        except OSError as error:
            entry["upstream_error"] = type(error).__name__
        finally:
            upstream.close()
        if inference:
            entry["usage"] = usage_from_response(bytes(captured))
        entry["finished_s"] = self.relative(time.monotonic())
        self.record(entry)

    def relative(self, instant: float) -> float | None:
        # Seconds since the held request arrived (negative before it).
        return None if self.held_at is None else round(instant - self.held_at, 3)

    def record(self, entry: dict[str, Any]) -> None:
        with self.lock:
            self.records.append(entry)
            with self.ledger.open("a") as handle:
                handle.write(json.dumps(entry) + "\n")

    def wait_for_held(self, timeout: float) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                if self.held_at is None or any(r.get("held") for r in self.records):
                    return
            time.sleep(1)

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def agent_hold_command(agent: str, binary: str, prompt: str, model: str | None,
                       resume_id: str | None, extra: list[str]) -> list[str]:
    if agent == "claude":
        command = [binary, "--print", "--no-session-persistence", "--output-format", "json"]
        if model:
            command += ["--model", model]
        return command + extra + [prompt]
    options = ["--json", "--skip-git-repo-check"]
    if model:
        options += ["--model", model]
    options += extra
    if resume_id:
        return [binary, "exec", "resume", *options, resume_id, prompt]
    return [binary, "exec", "--sandbox", "read-only", *options, prompt]


def run_agent_hold_once(args: argparse.Namespace, *, proxy_bin: str, shim: str, run_dir: Path,
                        cwd: Path, hold_seconds: int, prompt: str, resume_id: str | None) -> dict[str, Any]:
    target = AGENT_HOLD_TARGETS[args.agent]
    run_dir.mkdir(parents=True, exist_ok=True)
    backend = HoldForwardBackend(args.agent, hold_seconds, run_dir / "backend-ledger.jsonl")
    command = [
        proxy_bin, "raw-tls-mitm-launch",
        "--out-dir", str(run_dir / "mitm"),
        "--route", f"{target['route_host']}={backend.url},backend={backend.url}",
        "--origin", PLACEHOLDER_ORIGIN,
        "--shim", shim,
        *target["ca_args"],
    ]
    for assignment in target["child_env"]:
        command += ["--child-env-template", assignment]
    binary = args.agent_binary or shutil.which(args.agent) or args.agent
    command += ["--", *agent_hold_command(args.agent, binary, prompt, args.model, resume_id, args.agent_arg)]
    env = os.environ.copy()
    env.setdefault("AH_CMDTRACE_LOG", "0")
    env["DISABLE_AUTOUPDATER"] = "1"
    started = time.monotonic()
    try:
        completed = subprocess.run(command, env=env, cwd=cwd, capture_output=True, text=True,
                                   stdin=subprocess.DEVNULL,
                                   timeout=hold_seconds + args.agent_grace_seconds, check=False)
        exit_code: int | None = completed.returncode
        timed_out = False
    except subprocess.TimeoutExpired:
        exit_code, timed_out = None, True
    elapsed = round(time.monotonic() - started, 3)
    # An agent that abandoned the held request has exited before it was
    # released; keep the backend up until the held request has been forwarded,
    # so its provider-reported cache usage after the full hold is recorded.
    backend.wait_for_held(timeout=hold_seconds + 120)
    backend.close()
    stdout = (run_dir / "mitm" / "child.stdout.log")
    child_stdout = stdout.read_text(errors="replace") if stdout.is_file() else ""
    thread_id = None
    for line in child_stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict) and event.get("type") == "thread.started":
            thread_id = event.get("thread_id")
    inference = [r for r in backend.records if r.get("inference")]
    held = next((r for r in inference if r.get("held")), None)
    # A retry is an inference request that arrives while the held one is still
    # pending (before its answer finished); requests after that are the
    # agent's follow-up turns.
    held_finished = (held or {}).get("finished_s")
    retries = [
        r for r in inference
        if not r.get("held") and r.get("arrived_s") is not None and r["arrived_s"] >= 0
        and (held_finished is None or r["arrived_s"] < held_finished)
    ]
    return {
        "hold_seconds": hold_seconds,
        "agent_exit_code": exit_code,
        "agent_killed_after_grace": timed_out,
        "agent_elapsed_seconds": elapsed,
        "held_request": held,
        "first_retry_arrived_s": retries[0]["arrived_s"] if retries else None,
        "inference_requests": len(inference),
        "websocket_refused": any(r.get("websocket_refused") for r in backend.records),
        "thread_id": thread_id,
        "run_dir": str(run_dir),
    }


def classify_agent_hold(result: dict[str, Any]) -> str:
    """`survived` when the held request's answer reached the agent and the
    agent finished without retrying; `client_timeout` when the agent retried
    or gave up during the hold."""
    retry = result["first_retry_arrived_s"]
    if retry is not None and retry < result["hold_seconds"]:
        return "client_timeout"
    held = result["held_request"] or {}
    if result["agent_exit_code"] == 0 and held.get("status") == 200 and retry is None:
        return "survived"
    if result["agent_exit_code"] not in (0, None) or result["agent_killed_after_grace"]:
        return "client_timeout"
    return "inconclusive"


def run_agent_hold(args: argparse.Namespace) -> int:
    if not args.confirm_real_spend:
        raise SystemExit("agent-hold drives a real agent against its real provider; pass --confirm-real-spend")
    proxy_bin = find_binary("llm-api-proxy", args.llm_api_proxy)
    shim = find_shim(args.shim)
    work = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp(prefix="rar5-agent-hold-"))
    work.mkdir(parents=True, exist_ok=True)
    results = []
    for seconds in args.f8_seconds:
        cwd = work / f"cwd-{seconds}s"
        cwd.mkdir(parents=True, exist_ok=True)
        prompt = (f"Calibration probe {args.run_id}-{seconds}. Do not run any commands or tools. "
                  "Reply with exactly: OK")
        warm = run_agent_hold_once(args, proxy_bin=proxy_bin, shim=shim, run_dir=work / f"{seconds}s-warm",
                                   cwd=cwd, hold_seconds=0, prompt=prompt, resume_id=None)
        warm_usage = [r.get("usage") for r in json_lines(work / f"{seconds}s-warm" / "backend-ledger.jsonl")
                      if r.get("inference")]
        held = run_agent_hold_once(args, proxy_bin=proxy_bin, shim=shim, run_dir=work / f"{seconds}s-held",
                                   cwd=cwd, hold_seconds=seconds, prompt=prompt,
                                   resume_id=warm["thread_id"] if args.agent == "codex" else None)
        outcome = classify_agent_hold(held)
        entry = {"hold_seconds": seconds, "outcome": outcome, "warm": warm, "warm_usage": warm_usage,
                 "held": held}
        results.append(entry)
        print(f"{args.agent} hold {seconds}s: {outcome} exit={held['agent_exit_code']} "
              f"retry_at={held['first_retry_arrived_s']} held_usage={(held['held_request'] or {}).get('usage')}",
              file=sys.stderr)
    report = {
        "run_id": args.run_id,
        "date": dt.date.today().isoformat(),
        "host": socket.gethostname(),
        "agent": args.agent,
        "model": args.model,
        "results": results,
    }
    report_path = Path(args.out) if args.out else work / "agent-hold-report.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    print(f"report: {report_path}", file=sys.stderr)
    return 0


def json_lines(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def parse_seconds(value: str) -> list[int]:
    return [int(part) for part in value.split(",") if part.strip()]


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command")
    drive_parser = sub.add_parser("drive", help="internal: execute a scenario plan as the MITM child")
    drive_parser.add_argument("--plan", required=True)
    run_parser = sub.add_parser("run", help="run the probe (default)")
    run_parser.add_argument("--mode", choices=["simulator", "real"], default="simulator")
    run_parser.add_argument("--provider", choices=sorted(PROVIDERS), default="anthropic")
    run_parser.add_argument("--model", help="model id (required in real mode)")
    run_parser.add_argument("--account", action="append", default=[], help="ID=PROFILE.json (real mode)")
    run_parser.add_argument("--account-a", help="profile id of account A (real mode)")
    run_parser.add_argument("--account-b", help="profile id of account B, another account/org (real mode)")
    run_parser.add_argument("--same-org-account", help="profile id of a second key in A's organization")
    run_parser.add_argument(
        "--scenario", action="append",
        choices=["control", "cross-account", "cross-account-authorization-only", "same-org",
                 "wait-out", "after-429", "f8", "native"],
        help="run only these scenarios (repeatable; default: all runnable)",
    )
    run_parser.add_argument("--wait-seconds", type=parse_seconds, default=[120, 360],
                            help="wait-out / after-429 delays, comma-separated (default 120,360)")
    run_parser.add_argument("--f8-seconds", type=parse_seconds, default=list(F8_DELTAS),
                            help="F8 hold durations, comma-separated (default 60,180,600,900)")
    run_parser.add_argument("--client-timeout-seconds", type=float, default=300.0,
                            help="the probe client's HTTP timeout for F8 holds (default 300)")
    run_parser.add_argument("--time-scale", type=float, default=0.005,
                            help="simulator: real seconds per simulated second of an F8 hold (default 0.005)")
    run_parser.add_argument("--native-command-a", help="agent command run under its own account A login")
    run_parser.add_argument("--native-command-b", help="agent command resuming the session under account B")
    run_parser.add_argument("--confirm-real-spend", action="store_true")
    run_parser.add_argument("--llm-api-proxy")
    run_parser.add_argument("--shim")
    run_parser.add_argument("--work-dir")
    run_parser.add_argument("--out", help="report JSON path (default <work-dir>/report.json)")
    run_parser.add_argument("--run-id", default=dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    hold_parser = sub.add_parser(
        "agent-hold",
        help="RAR5 F8: hold a real agent's first inference request for dt through raw-tls-mitm-launch",
    )
    hold_parser.add_argument("--agent", choices=sorted(AGENT_HOLD_TARGETS), required=True)
    hold_parser.add_argument("--agent-binary")
    hold_parser.add_argument("--model")
    hold_parser.add_argument("--agent-arg", action="append", default=[],
                             help="extra agent argument (repeatable), e.g. -c model_reasoning_effort=low")
    hold_parser.add_argument("--f8-seconds", type=parse_seconds, default=list(F8_DELTAS),
                             help="hold durations, comma-separated (default 60,180,600,900)")
    hold_parser.add_argument("--agent-grace-seconds", type=int, default=420,
                             help="how long past the hold the agent may run before it is killed")
    hold_parser.add_argument("--confirm-real-spend", action="store_true")
    hold_parser.add_argument("--llm-api-proxy")
    hold_parser.add_argument("--shim")
    hold_parser.add_argument("--work-dir")
    hold_parser.add_argument("--out")
    hold_parser.add_argument("--run-id", default=dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    if not argv or argv[0] not in ("drive", "run", "agent-hold", "-h", "--help"):
        argv = ["run", *argv]
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.command == "drive":
        return drive(Path(args.plan))
    if args.command == "agent-hold":
        return run_agent_hold(args)
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
