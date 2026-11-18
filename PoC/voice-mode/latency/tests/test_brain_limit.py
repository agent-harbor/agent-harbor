# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain bench and the provider's usage limit (2026-11-12, m1-mini: the
account had hit its weekly limit, every warm-up and question came back as
"You've hit your weekly limit · resets Nov 13 at 8pm (Europe/Sofia)", and
brain_bench accepted those runs as unanswered ones), and its refusal of the
account itself (2026-11-17, m1-mini: errorKind "oauth_org_not_allowed" for
the warm-up and the turn, and the bench accepted the run as unanswered).

A turn the provider refused for its usage limit is a run that failed
outright (the m1-mini rule, decided 2026-11-04 by Zahary Karadjov: only
runs that fail outright are discarded): the bench rejects it, stops at once
with exit brain_bench.EXIT_PROVIDER_LIMIT and the reset time, and exports
nothing; refused at the warm-up, it stops before any measured turn. An
ordinary unanswered result is still accepted and exported. The checker
refuses an export whose accepted run is a refusal. An account refusal is
the same kind of failure (brain.account_refusal): rejected, the bench
stopped with brain_bench.EXIT_ACCOUNT_REFUSED, nothing exported.

What is real: brain_bench.main (the lock, the plan, run_one, the rejection
and the export), brain.py as its own process with --trace (its real
AcpAgent over stdio, its warm-up, /v1/brain/events, /v1/brain/trace and its
OpenTelemetry receiver), brain_bench.measure / measurement_reasons and
check_brain_results.

Doubles, and why each is justified:
- fake_acp_agent.py (conductor/tests, as in test_brain_amend.py) replaces
  Claude Code behind claude-agent-acp: a real session cannot be put at its
  usage limit on cue, and a real refusal costs nothing only when the account
  is already at its limit. It fails the scripted prompts exactly as
  claude-agent-acp 0.52.0 relays a refused turn (the notice as the turn's
  text, then a JSON-RPC internal error carrying data.errorKind, or none),
  and posts the api_request / api_error 429 telemetry Claude Code would.
- brain/run.sh is replaced by a script that runs brain.py with that agent:
  run.sh's only work is entering the dev shell that provides the real
  adapter.
- fake_conductor.py replaces conductor.py: the real one needs the GPU talker
  and STT on gpu-server-002 and the VAD and Smart Turn models. It asks the
  brain over the real /v1/brain/events and writes the report fields the
  bench reads; what is under test is what the bench does with the brain's
  answer, not the conversation.
- guard's host and talker-host snapshots, bench.wait_until_idle,
  bench.wait_for_talker and bench.make_wav (`say`) are replaced by fixed
  m1-mini-shaped values: the load of the host running the test is not
  under test, and nothing may be spoken or played.
"""

import json
import os
import stat
import sys
from pathlib import Path

import pytest

import bench
import brain_bench
import check_brain_results as checker
import guard
import test_check_brain_results as tcb

HERE = Path(__file__).resolve().parent
BRAIN = HERE.parents[1] / "brain" / "brain.py"
FAKE_AGENT = HERE.parents[1] / "conductor" / "tests" / "fake_acp_agent.py"
FAKE_CONDUCTOR = HERE / "fake_conductor.py"
LIMIT = "You've hit your weekly limit · resets Nov 13 at 8pm (Europe/Sofia)"
# The account refusal of 2026-11-17 (m1-mini, the VMP-M11 cloud brain bench):
# the account Agent Harbor chose belonged to an organization that refuses
# Claude Code subscription access; claude-agent-acp relayed it with errorKind
# "oauth_org_not_allowed" for the warm-up and every turn.
ORG_REFUSED = ("Your organization has disabled Claude subscription access for Claude Code · Use an Anthropic "
               "API key instead, or ask your admin to enable access")
M1 = {"host": "m1-mini", "at": 1.0, "loadavg": [40.0, 30.0, 30.0], "ncpu": 10, "memory_pressure": "warning",
      "memory_free_pct": 29, "swap_used_mb": 100.0}


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


@pytest.fixture
def bench_env(tmp_path, monkeypatch):
    """A bench on m1-mini whose brain is brain.py over the scripted agent;
    returns run(script, *bench args) -> (exit code, printed output, out dir)."""
    workspace = tmp_path / "workspace"
    (workspace / "platform" / ".git").mkdir(parents=True)
    (workspace / "platform" / ".git" / "HEAD").write_text("ref: refs/heads/dev\n")
    (workspace / "infra").mkdir()
    agent_log = tmp_path / "agent.jsonl"
    script = tmp_path / "script.json"
    brain_run = executable(tmp_path / "brain-run.sh",
                           f'#!/usr/bin/env bash\nexec "{sys.executable}" "{BRAIN}" "$@" '
                           f'--agent-command "{sys.executable} {FAKE_AGENT}"\n')
    python = executable(tmp_path / "python", f'#!/usr/bin/env bash\nshift\nexec "{sys.executable}" "{FAKE_CONDUCTOR}" "$@"\n')
    monkeypatch.setattr(brain_bench, "BRAIN_RUN", brain_run)
    monkeypatch.setattr(bench, "BENCH_CACHE", tmp_path / "cache")
    monkeypatch.setattr(bench, "make_wav", lambda path, text: None)
    monkeypatch.setattr(bench, "wait_for_talker", lambda url, indent="": True)
    monkeypatch.setattr(bench, "wait_until_idle", lambda args, talker, threshold: (dict(M1), tcb.server(),
                                                                                  {"clients": 0}))
    monkeypatch.setattr(guard, "host_load", lambda: dict(M1))
    monkeypatch.setattr(guard, "server_load", lambda host: tcb.server())
    monkeypatch.setenv("FAKE_ACP_SCRIPT", str(script))
    monkeypatch.setenv("FAKE_ACP_LOG", str(agent_log))
    out = tmp_path / "cache" / "results"

    def run(rules, *argv, capsys):
        script.write_text(json.dumps(rules))
        monkeypatch.setattr(sys, "argv", ["brain_bench.py", "--host-mode", "m1-mini", "--repeat", "1",
                                          "--utts", "branch", "--stamp", "t", "--out", str(out),
                                          "--python", str(python), "--workspace", str(workspace),
                                          "--brain-start-wait", "60", "--export", str(tmp_path / "export" / "x"),
                                          *argv])
        rc = brain_bench.main()
        printed = capsys.readouterr().out
        prompts = [json.loads(line) for line in agent_log.read_text().splitlines()] if agent_log.exists() else []
        return rc, printed, out, [p for p in prompts if p["event"] == "prompt"]

    return run


def run_files(out):
    return sorted(p.name for p in (out / "runs").glob("*.json")), \
        sorted(p.name for p in (out / "runs" / "rejected").glob("*.json"))


@pytest.mark.parametrize("error_kind", ["rate_limit", None], ids=["errorKind", "text-only"])
def test_a_limit_at_the_warm_up_stops_before_any_measured_turn(bench_env, capsys, error_kind):
    rc, printed, out, prompts = bench_env({"limit": {"text": LIMIT, "on": "warmup", "error_kind": error_kind},
                                           "default": "NOTHING"}, "--variants", "late,early", capsys=capsys)
    assert rc == brain_bench.EXIT_PROVIDER_LIMIT == 5, printed
    assert "STOPPED: the provider's usage limit (warm-up)" in printed, printed
    assert "resets Nov 13 at 8pm (Europe/Sofia)" in printed, printed
    assert "not exported" in printed and not (out.parent.parent / "export").exists()
    # One brain, its warm-up only: no thinker prompt, no second run.
    assert len(prompts) == 1 and "Reply to this message with just: Ready." in prompts[0]["text"], prompts
    accepted, rejected = run_files(out)
    assert accepted == [] and rejected == ["t-brain-late-branch-r1-a1.json"]
    b = json.loads((out / "runs" / "rejected" / rejected[0]).read_text())["bench"]
    assert not b["accepted"] and b["limit"]["request"] == "warm-up"
    assert b["limit"]["source"] == ("error_kind" if error_kind else "text")
    assert b["rejected"][0].startswith("the provider refused the brain's turn for its usage limit, resets Nov 13")


@pytest.mark.parametrize("error_kind", ["rate_limit", None], ids=["errorKind", "text-only"])
def test_a_limit_mid_run_stops_the_bench_and_exports_nothing(bench_env, capsys, error_kind):
    rc, printed, out, prompts = bench_env({"limit": {"text": LIMIT, "on": "thinker", "error_kind": error_kind},
                                           "default": "NOTHING"}, "--variants", "late,early", capsys=capsys)
    assert rc == brain_bench.EXIT_PROVIDER_LIMIT, printed
    assert "STOPPED: the provider's usage limit (fake-conductor-1)" in printed, printed
    assert "resets Nov 13 at 8pm (Europe/Sofia)" in printed and "accepted:" not in printed, printed
    assert not (out.parent.parent / "export").exists()
    # The first run's warm-up and question, then nothing: the second run never started.
    assert len(prompts) == 2 and "Which branch is the platform repo on?" in prompts[1]["text"], prompts
    accepted, rejected = run_files(out)
    assert accepted == [] and rejected == ["t-brain-late-branch-r1-a1.json"]
    data = json.loads((out / "runs" / "rejected" / rejected[0]).read_text())
    assert not data["bench"]["accepted"]
    assert any(r.startswith("the provider refused the brain's turn for its usage limit") for r in
               data["bench"]["rejected"])
    # The brain's own record of the refusal: its trace keeps the ACP error and the errorKind.
    result = [e for e in data["brain_trace"][0]["turn"]["trace"] if e["what"] == "prompt_result"][0]
    assert result["stop_reason"] == "error" and result["error_kind"] == error_kind
    assert result["error"] == f"Internal error: {LIMIT}"
    # Resuming the stamp does not count it as done.
    assert brain_bench.accepted_runs(out, "t") == {}


def test_an_ordinary_unanswered_run_is_still_accepted_and_exported(bench_env, capsys):
    rc, printed, out, prompts = bench_env({"rules": [], "default": "NOTE: I could not check that."}, capsys=capsys)
    assert rc == 0, printed
    assert "accepted: first useful None s from the end of speech (answered False)" in printed, printed
    names = [f"t-brain-{v}-branch-r1" for v in ("early", "early-facts", "late")]
    accepted, rejected = run_files(out)
    assert accepted == [f"{n}.json" for n in names] and rejected == []
    for name in accepted:
        b = json.loads((out / "runs" / name).read_text())["bench"]
        assert b["accepted"] and b["limit"] is None and b["warmup"]["limit"] is None
        assert b["warmup"]["text"] == "Ready." and b["warmup"]["stop_reason"] == "end_turn"
    doc = json.loads((out.parent.parent / "export" / "x.json").read_text())
    assert sorted(r["name"] for r in doc["runs"]) == names and doc["rejected"] == []
    assert [s["answered"] for s in doc["summary"]] == [0, 0, 0]


# --------------------------------------------------------------------------
# the export and the checker (synthetic records, as test_check_brain_results)
# --------------------------------------------------------------------------

def refused(data):
    """Make a run report's brain answer the 2026-11-12 refusal, as the bench
    before the fix recorded it (accepted; the trace without error_kind)."""
    data["brain_requests"][0]["note"] = LIMIT
    data["brain_requests"][0]["stream"][1]["note"] = LIMIT
    data["brain_trace"][0].update(raw=LIMIT, note=LIMIT, turn={"trace": [
        {"t": 0, "what": "prompt_sent"},
        {"t": 1, "what": "prompt_result", "stop_reason": "error", "error": f"Internal error: {LIMIT}"}]})
    return data


def test_the_checker_refuses_an_export_with_an_accepted_refusal(tmp_path):
    out = tmp_path / "cache"
    tcb.write_runs(out, "s")
    js, md = brain_bench.export(tcb.args_of(out, "s"), tmp_path / "x")
    readme = tmp_path / "README.md"
    readme.write_text(md.name)
    assert checker.check(js, 3, readme) == []

    def forge(doc):  # an export written by the bench before the fix: the refusal accepted
        run = doc["runs"][0]
        data = refused({"brain_requests": run["brain_requests"], "brain_trace": run["brain_trace"]})
        run.update(data)
        run["measured"] = brain_bench.measure({"utterances": [run["utterance"]], **data}, data["brain_trace"],
                                              run["expected"])
        doc["summary"] = brain_bench.summary(doc["runs"])

    tcb.edit(js, forge)
    found = checker.check(js, 3, readme)
    assert any("the provider refused the brain's turn for its usage limit, resets Nov 13 at 8pm (Europe/Sofia)" in p
               for p in found), found
    assert not any("does not match a recomputation" in p for p in found), found
    assert checker.main([str(js), "--readme", str(readme)]) == 1


def test_a_refusal_the_old_bench_accepted_is_run_again_and_exported_as_rejected(tmp_path):
    out = tmp_path / "cache"
    tcb.write_runs(out, "s")
    path = out / "runs" / f"{brain_bench.run_name('s', 'late', 'branch', 1)}.json"
    path.write_text(json.dumps(refused(json.loads(path.read_text()))))
    assert json.loads(path.read_text())["bench"]["accepted"]  # as the 2026-11-12 runs were recorded
    done = brain_bench.accepted_runs(out, "s")  # a resume of the stamp runs it again
    assert path.stem not in done and len(done) == 17
    js, md = brain_bench.export(tcb.args_of(out, "s"), tmp_path / "x")
    doc = json.loads(js.read_text())
    assert path.stem not in [r["name"] for r in doc["runs"]]
    assert [r["name"] for r in doc["rejected"]] == [path.stem] and not doc["rejected"][0]["accepted"]
    (tmp_path / "README.md").write_text(md.name)
    assert checker.check(js, 3, tmp_path / "README.md") == ["missing run late/branch r1"]


def test_usage_limit_reads_the_structured_signal_and_the_notice_only():
    assert brain_bench.usage_limit(LIMIT)["resets"] == "Nov 13 at 8pm (Europe/Sofia)"
    assert brain_bench.usage_limit("", "rate_limit", "Internal error: x")["source"] == "error_kind"
    assert brain_bench.usage_limit("", "overloaded", "Internal error: overloaded") is None
    for answer in ("NOTE: The platform repo is on the dev branch.", "NOTE: I could not check that.", "NOTHING",
                   "NOTE: You've hit your weekly limit, says the README.", None):
        assert brain_bench.usage_limit(answer) is None, answer


# --------------------------------------------------------------------------
# the provider's refusal of the account (2026-11-17)
# --------------------------------------------------------------------------

@pytest.mark.parametrize("error_kind", ["oauth_org_not_allowed", None], ids=["errorKind", "text-only"])
def test_a_refused_account_at_the_warm_up_stops_before_any_measured_turn(bench_env, capsys, error_kind):
    # As on 2026-11-17: the warm-up and every turn after it refused.
    rc, printed, out, prompts = bench_env({"limit": {"text": ORG_REFUSED, "on": "all", "error_kind": error_kind,
                                                     "status_code": 403}, "default": "NOTHING"},
                                          "--variants", "late,early", capsys=capsys)
    assert rc == brain_bench.EXIT_ACCOUNT_REFUSED == 6, printed
    assert "STOPPED: the provider refused the brain's account (warm-up" in printed, printed
    assert "accepted:" not in printed and "usage limit" not in printed, printed
    assert "not exported" in printed and not (out.parent.parent / "export").exists()
    # One brain, its warm-up only: no question was asked, no second run started.
    assert len(prompts) == 1 and "Reply to this message with just: Ready." in prompts[0]["text"], prompts
    accepted, rejected = run_files(out)
    assert accepted == [] and rejected == ["t-brain-late-branch-r1-a1.json"]
    b = json.loads((out / "runs" / "rejected" / rejected[0]).read_text())["bench"]
    assert not b["accepted"] and b["rc"] == "account refused at the warm-up"
    assert b["limit"]["request"] == "warm-up" and b["limit"]["kind"] == "account"
    assert b["limit"]["source"] == ("error_kind" if error_kind else "text")
    assert b["limit"]["error_kind"] == error_kind and b["limit"]["message"] == ORG_REFUSED
    assert b["rejected"][0].startswith("the provider refused the brain's account (")


def test_a_refused_account_mid_run_is_a_failed_run_never_an_unanswered_one(bench_env, capsys):
    rc, printed, out, prompts = bench_env({"limit": {"text": ORG_REFUSED, "on": "thinker",
                                                     "error_kind": "oauth_org_not_allowed", "status_code": 403},
                                           "default": "NOTHING"}, "--variants", "late,early", capsys=capsys)
    assert rc == brain_bench.EXIT_ACCOUNT_REFUSED, printed
    assert "STOPPED: the provider refused the brain's account (fake-conductor-1, oauth_org_not_allowed)" in printed
    assert "accepted:" not in printed, printed
    assert not (out.parent.parent / "export").exists()
    assert len(prompts) == 2 and "Which branch is the platform repo on?" in prompts[1]["text"], prompts
    accepted, rejected = run_files(out)
    assert accepted == [] and rejected == ["t-brain-late-branch-r1-a1.json"]
    data = json.loads((out / "runs" / "rejected" / rejected[0]).read_text())
    assert not data["bench"]["accepted"] and data["bench"]["limit"]["kind"] == "account"
    assert ("the provider refused the brain's account (oauth_org_not_allowed): " + repr(ORG_REFUSED)
            in data["bench"]["rejected"]), data["bench"]["rejected"]
    assert brain_bench.accepted_runs(out, "t") == {}


def org_refused(data):
    """Make a run report's brain answer the 2026-11-17 refusal, as the bench
    before the fix recorded it (accepted, the trace with the errorKind)."""
    data["brain_requests"][0]["note"] = ORG_REFUSED
    data["brain_requests"][0]["stream"][1]["note"] = ORG_REFUSED
    data["brain_trace"][0].update(raw=ORG_REFUSED, note=ORG_REFUSED, turn={"trace": [
        {"t": 0, "what": "prompt_sent"},
        {"t": 1, "what": "prompt_result", "stop_reason": "error", "error": f"Internal error: {ORG_REFUSED}",
         "error_kind": "oauth_org_not_allowed"}]})
    return data


def test_an_accepted_account_refusal_is_run_again_and_refused_by_the_checker(tmp_path):
    out = tmp_path / "cache"
    tcb.write_runs(out, "s")
    path = out / "runs" / f"{brain_bench.run_name('s', 'late', 'branch', 1)}.json"
    path.write_text(json.dumps(org_refused(json.loads(path.read_text()))))
    assert json.loads(path.read_text())["bench"]["accepted"]  # as the 2026-11-17 run was recorded
    done = brain_bench.accepted_runs(out, "s")
    assert path.stem not in done and len(done) == 17
    js, md = brain_bench.export(tcb.args_of(out, "s"), tmp_path / "x")
    doc = json.loads(js.read_text())
    assert [r["name"] for r in doc["rejected"]] == [path.stem]
    assert doc["rejected"][0]["rejected"][-1].startswith("the provider refused the brain's account")
    (tmp_path / "README.md").write_text(md.name)
    assert checker.check(js, 3, tmp_path / "README.md") == ["missing run late/branch r1"]
    # An export that kept it accepted (forged back) fails the check on the refusal itself.
    run = doc["rejected"][0]
    run.update(accepted=True, rejected=[])
    doc["runs"].append(run)
    doc["rejected"] = []
    doc["summary"] = brain_bench.summary(doc["runs"])
    js.write_text(json.dumps(doc))
    found = checker.check(js, 3, tmp_path / "README.md")
    assert any("the provider refused the brain's account (oauth_org_not_allowed)" in p for p in found), found


def test_turn_refusal_tells_the_account_from_the_limit_and_from_an_answer():
    org = brain_bench.turn_refusal("", "oauth_org_not_allowed", f"Internal error: {ORG_REFUSED}")
    assert org == {"kind": "account", "source": "error_kind", "error_kind": "oauth_org_not_allowed",
                   "message": ORG_REFUSED, "resets": None}
    for kind in ("authentication_failed", "billing_error"):
        assert brain_bench.turn_refusal("", kind, "Internal error: x")["kind"] == "account", kind
    assert brain_bench.turn_refusal(ORG_REFUSED)["source"] == "text"
    assert brain_bench.turn_refusal(LIMIT)["kind"] == "usage_limit"
    assert brain_bench.turn_refusal("", "rate_limit", "Internal error: x")["kind"] == "usage_limit"
    # The account's errorKind wins over a text that reads like a limit.
    assert brain_bench.turn_refusal(LIMIT, "oauth_org_not_allowed", LIMIT)["kind"] == "account"
    assert brain_bench.turn_refusal("", "overloaded", "Internal error: overloaded") is None
    for answer in ("NOTE: The platform repo is on the dev branch.", "NOTE: I could not check that.", "NOTHING",
                   "NOTE: Your organization has disabled nothing, says the README.", None):
        assert brain_bench.turn_refusal(answer) is None, answer
    # A refusal recorded before refusals had a kind reads as a usage limit.
    assert brain_bench.limit_reason({"message": "m", "resets": None}).startswith(
        "the provider refused the brain's turn for its usage limit")
