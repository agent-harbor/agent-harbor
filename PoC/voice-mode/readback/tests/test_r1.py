# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R1: the read-back pipeline after the STT (r1_readback.py), the bench's
analysis and I/O pieces (r1_bench.py) and the checker (check_r1_results.py),
with negative controls.

- r1_readback: compose() keeps T4's corrections and their spans; both
  renders mark every correction and escape every piece of text; a broken
  span or template is refused.
- r1_bench: stages() and the pipeline-order check on stored times; the
  counted read-back is the last; verdict() at and just over each limit;
  the pseudo-terminal round trip; the first audible offset; the WAV writer.
- check_r1_results: a synthetic complete export, in a throwaway git
  repository holding the pre-registration commit, passes (exit 0); a slow
  one is valid and FAILS (exit 2); each mutation (a stored time, a stored
  corrected text, a loosened threshold, another manifest hash, a dropped
  record, a flipped verdict, a pipeline file measured at other contents, a
  missing markdown label, too few runs) makes it invalid (exit 1).
- run_item() with the conductor's real TurnDetector over a real corpus WAV
  in real time (needs the conductor venv and the T1 WAVs; skipped
  otherwise), and speak() against a local streaming server (needs aiohttp).

Doubles, and why each is justified:
- Synthetic run records (`synthetic_run`): a real run is about ten minutes
  of real-time audio per rule through voice-stt and voice-tts on
  gpu-server-002, which a unit test must not load. The records have the
  shape Pipeline and run_item write, with a perfect STT (the transcript is
  the spoken text) put through the real T4, compose and renders, so the
  checker's recomputation is exercised on real pipeline output; only the
  times are made up, chosen so every statistic is known in advance.
- A recording pipeline in test_run_item_with_the_real_vad: the test checks
  the real VAD's turn ends and what audio reaches the pipeline, not
  transcription; it must not send audio to the shared GPU.
- A local aiohttp server in test_speak_streams_pcm: it streams PCM in
  chunks as voice-tts does, so speak()'s first-byte and first-audible times
  can be checked without loading the shared GPU.
- The throwaway git repository: the checker reads the pre-registration
  commit with git show; the test commits copies of the real files, since
  the real pre-registration commit does not exist when the test is written.
"""

import copy
import json
import shutil
import subprocess
from pathlib import Path

import pytest

import check_r1_results as check
import r1_bench as bench
import r1_readback as R

MANIFEST = bench.load_manifest()


# --------------------------------------------------------------------------
# r1_readback
# --------------------------------------------------------------------------

def _group(ctx, i=0):
    return MANIFEST["contexts"][ctx][i]


def test_compose_keeps_t4_corrections_and_spans(testlog):
    g = _group("call-brief")
    res = R.corrector(g["material"]).correct("Go with option B and keep ledger writer single threaded.")
    rb = R.compose("cb1u1", "call-brief", g["name"], res)
    testlog(rb)
    assert rb.corrected == "Go with option B and keep LedgerWriter single-threaded."
    assert [c.corrected_text for c in rb.corrections] == ["LedgerWriter", "single-threaded"]
    for c in rb.corrections:
        assert rb.corrected[c.span[0]:c.span[1]] == c.corrected_text
    assert rb.understood == "Decision for the ledger-sync call." and rb.destination == "call_decision"


def test_compose_per_context_and_unknown_context():
    for ctx, (_, dest) in R.UNDERSTOOD.items():
        g = _group(ctx)
        rb = R.compose("x", ctx, g["name"], R.corrector(g["material"]).correct("nothing to fix here"))
        assert rb.destination == dest and g["name"] in rb.understood and rb.corrections == ()
    with pytest.raises(ValueError):
        R.compose("x", "memo", "g", R.corrector([]).correct("hi"))


def test_renders_mark_every_correction_and_escape_text(testlog):
    g = _group("call-brief")
    res = R.corrector(g["material"]).correct('<script>x</script> keep ledger writer & "single threaded"')
    rb = R.compose("id\"<", "call-brief", g["name"], res)
    cli = R.render_cli(rb)
    page = R.render_page(rb, R.PAGE_TEMPLATE.read_text())
    testlog(cli)
    testlog(page)
    assert cli.count(R.UNDERLINE_ON) == len(rb.corrections) == 2
    assert f"{R.UNDERLINE_ON}LedgerWriter{R.UNDERLINE_OFF}" in cli
    assert "<script>" not in page and "&lt;script&gt;" in page
    assert page.count('<mark class="correction"') == 2 and 'title="heard: ledger writer"' in page
    assert 'data-id="id&quot;&lt;"' in page and R.PAGE_SLOT not in page
    assert R.spoken_text(rb) == f"{rb.understood} {rb.corrected}"


def test_renders_refuse_bad_spans_and_templates():
    import answers as A

    rb = A.ReadBack("x", "short", (A.Correction("a", "b", span=(3, 9)),), "u", (), "task_draft")
    with pytest.raises(ValueError):
        R.render_cli(rb)
    rb = A.ReadBack("x", "abcdef", (A.Correction("a", "abc", span=(0, 3)), A.Correction("b", "bcd", span=(1, 4))),
                    "u", (), "task_draft")
    with pytest.raises(ValueError):
        R.render_fragment(rb)
    ok = A.ReadBack("x", "abc", (), "u", (), "task_draft")
    for bad in ("<html></html>", f"{R.PAGE_SLOT}{R.PAGE_SLOT}"):
        with pytest.raises(ValueError):
            R.render_page(ok, bad)


# --------------------------------------------------------------------------
# synthetic runs
# --------------------------------------------------------------------------

def pipeline_of(entry, t0, te, stt, tfb, transcript=None):
    """One pipeline record as Pipeline writes it, from the real T4/compose/renders."""
    import hashlib

    g = bench.groups_by_key(MANIFEST)[(entry["context"], entry["group"])]
    text = entry["spoken"] if transcript is None else transcript
    res = R.corrector(g["material"]).correct(text)
    rb = R.compose(entry["id"], entry["context"], g["name"], res)
    cli, page = R.render_cli(rb), R.render_page(rb, R.PAGE_TEMPLATE.read_text())
    t = {"turn_end": t0 + te}
    t["stt_sent"] = t["turn_end"] + 0.001
    t["stt_done"] = t["stt_sent"] + stt
    t["correction_start"] = t["stt_done"] + 0.0001
    t["correction_done"] = t["correction_start"] + 0.0001
    t["compose_start"] = t["correction_done"]
    t["compose_done"] = t["compose_start"] + 0.0001
    t["render_start"] = t["compose_done"]
    t["render_done"] = t["render_start"] + 0.001
    t["tts_sent"] = t["render_done"] + 0.0005
    t["tts_first"] = t["tts_sent"] + tfb
    t["tts_first_audible"] = t["tts_first"] + 0.05
    t["tts_done"] = t["tts_first"] + 0.3
    t = {k: round(v, 6) for k, v in t.items()}
    return {"t": t, "audio_bytes": 64000, "error": None, "transcript": text, "corrected": rb.corrected,
            "corrections": [c.as_dict() for c in res.corrections], "understood": rb.understood,
            "destination": rb.destination, "cli_sha256": hashlib.sha256(cli.encode()).hexdigest(),
            "page_sha256": hashlib.sha256(page.encode()).hexdigest(), "spoken": R.spoken_text(rb),
            "tts_bytes": 96000, "tts_audio_secs": 2.0, "tts_sha256": "0" * 64, "withdrawn": False}


def snap(load=6.0):
    return {"host": "m1-mini", "at": 1.0, "loadavg": [load, load, load], "memory_pressure": "warning",
            "memory_free_pct": 40, "swap_used_mb": 1000.0}


def synthetic_run(rule, repeat, te=0.62, stt=0.3, tfb=0.1, started=1000.0):
    recs = []
    for i, e in enumerate(MANIFEST["items"]):
        jitter = (i % 10) * 0.01  # spreads the values so p10 / p90 differ from the median
        p = pipeline_of(e, 1.0, te + jitter, stt + jitter, tfb)
        recs.append({"id": e["id"], "context": e["context"], "group": e["group"], "stop_ms": bench.RULES[rule],
                     "true_end_secs": 2.0, "lead_frames": 25, "true_end_frame": 125, "true_end_t": 1.0,
                     "events": [], "pipelines": [p], "frames": 200, "feed_lag": 0.001, "process_max": 0.002})
    return {"name": f"syn-{rule}-r{repeat}", "stamp": "syn", "rule": rule, "stop_ms": bench.RULES[rule],
            "repeat": repeat, "limited": False, "started": started, "wall": 600.0, "load_before": snap(),
            "load_after": snap(7.0), "server_before": {"loadavg": [100.0]}, "server_after": {"loadavg": [110.0]},
            "guard_checks": [{"host": snap(), "reasons": []}], "guard_pauses": [], "records": recs, "feed_lag_max": 0.001, "process_max": 0.002,
            "file_sha256": bench.file_hashes(), "versions": {}}


def synthetic_runs(**kw):
    out, seen = [], {}
    for k, rule in enumerate(bench.ORDER):
        seen[rule] = seen.get(rule, 0) + 1
        te = 1.55 if rule == "silence1500" else 0.62
        out.append(synthetic_run(rule, seen[rule], te=kw.get("te", te), stt=kw.get("stt", 0.3),
                                 tfb=kw.get("tfb", 0.1), started=1000.0 + k))
    return out


@pytest.fixture(scope="module")
def prereg_repo(tmp_path_factory):
    """A throwaway git repository with the pre-registered files at their repo paths, committed."""
    root = tmp_path_factory.mktemp("repo")
    files = list(bench.PREREG["pipeline"]["files"]) + [check.PREREG_REPO_PATH, bench.PREREG["corpus"]["manifest"]]
    for f in files:
        (root / f).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(bench.REPO / f, root / f)
    git = ["git", "-C", str(root), "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false",
           "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
    subprocess.run(git[:3] + ["init", "-q"], check=True)
    subprocess.run(git + ["add", "-A"], check=True)
    subprocess.run(git + ["commit", "-q", "-m", "prereg"], check=True)
    sha = subprocess.run(git[:3] + ["rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
    return root, sha


def write(tmp_path, runs, sha, name="x"):
    meta = {"stamp": "syn", "host": "m1-mini", "generated": "now", "prereg_commit": sha, "t1_export": None,
            "guard_rule": "since-first-check", "guard_limits": bench.es.GUARD_RULES["since-first-check"]}
    ex = bench.build_export(runs, MANIFEST, bench.PREREG["corpus"]["manifest_sha256"], meta)
    md, js = bench.write_export(ex, tmp_path / name)
    return ex, js


def rewrite(js, ex):
    js.write_text(json.dumps(ex))


# --------------------------------------------------------------------------
# r1_bench analysis
# --------------------------------------------------------------------------

def test_stages_from_stored_times():
    r = synthetic_run("vad600", 1)["records"][0]
    s = bench.stages(r)
    assert s["turn_end"] == pytest.approx(0.62) and s["stt"] == pytest.approx(0.3)
    assert s["shown"] == pytest.approx(0.62 + 0.001 + 0.3 + 0.0001 + 0.0001 + 0.0001 + 0.001)
    assert s["first_audio"] == pytest.approx(s["shown"] + 0.0005 + 0.1)
    assert s["other"] == pytest.approx(0.001 + 0.0001, abs=1e-6)
    assert bench.time_order_problems(r) == []
    bad = copy.deepcopy(r)
    bad["pipelines"][0]["t"]["stt_done"] = 0.5
    assert bench.time_order_problems(bad)
    bad["pipelines"] = []
    assert bench.time_order_problems(bad) == ["no turn end"]


def test_counted_readback_is_the_last_and_early_ones_are_counted():
    run = synthetic_run("vad600", 1)
    r = run["records"][0]
    early = copy.deepcopy(r["pipelines"][0])
    early["withdrawn"] = True
    r["pipelines"] = [early] + r["pipelines"]
    r["pipelines"][1]["t"] = {k: v + 1.0 for k, v in r["pipelines"][1]["t"].items()}
    assert bench.counted_pipeline(r) is r["pipelines"][1]
    s = bench.rule_summary([run], MANIFEST)
    assert s["early_readbacks"] == 1 and s["records_with_early_readback"] == [r["id"]]


def test_verdict_at_and_over_each_limit():
    def summ(sh50, sh90, fa50, fa90):
        return {"shown": {"median": sh50, "p90": sh90}, "first_audio": {"median": fa50, "p90": fa90}}

    assert bench.verdict(summ(1.5, 2.5, 2.5, 4.0))["meets"]
    for i in range(4):
        v = [1.5, 2.5, 2.5, 4.0]
        v[i] += 0.001
        assert not bench.verdict(summ(*v))["meets"]
    assert not bench.verdict(summ(None, None, None, None))["meets"]


def test_run_validity():
    run = synthetic_run("vad600", 1)
    assert bench.run_validity(run, MANIFEST) == []
    r = copy.deepcopy(run)
    r["records"] = r["records"][:-1]
    assert "does not cover the corpus exactly once" in bench.run_validity(r, MANIFEST)
    r = copy.deepcopy(run)
    r["records"][3]["pipelines"][0]["error"] = "RuntimeError: TTS 500"
    assert any("record problem" in x for x in bench.run_validity(r, MANIFEST))
    r = copy.deepcopy(run)
    r["limited"] = True
    assert bench.run_validity(r, MANIFEST)


def test_terminal_round_trip():
    term = bench.Terminal()
    try:
        text = "Read-back: x\n  " + "y" * 3000 + "\n"
        assert term.show(text) == len(text.encode())
    finally:
        term.close()


def test_first_audible_offset_and_wav(tmp_path):
    import array
    import wave

    quiet = array.array("h", [10] * 960).tobytes()
    loud = array.array("h", [2000, -2000] * 480).tobytes()
    assert bench.first_audible_offset(quiet + loud) == 960 * 2
    assert bench.first_audible_offset(quiet) is None
    bench.write_wav(tmp_path / "a.wav", quiet + loud + b"\x01")
    with wave.open(str(tmp_path / "a.wav")) as w:
        assert (w.getframerate(), w.getnframes()) == (24000, 1920)


# --------------------------------------------------------------------------
# the checker
# --------------------------------------------------------------------------

def test_checker_passes_a_complete_export(tmp_path, prereg_repo, testlog):
    root, sha = prereg_repo
    ex, js = write(tmp_path, synthetic_runs(), sha)
    code, problems, _ = check.check(js, root)
    testlog(code, problems, ex["verdict"])
    assert (code, problems, ex["verdict"]) == (check.PASS, [], "PASS")
    assert ex["rules"]["vad600"]["records"] == 240


def test_checker_fails_an_honest_slow_export(tmp_path, prereg_repo):
    root, sha = prereg_repo
    ex, js = write(tmp_path, synthetic_runs(stt=1.2), sha)
    code, problems, _ = check.check(js, root)
    assert (code, problems, ex["verdict"]) == (check.FAIL, [], "FAIL")


def _mutations():
    def time_(ex):
        ex["runs"][0]["records"][5]["pipelines"][0]["t"]["render_done"] -= 0.3

    def corrected(ex):
        ex["runs"][0]["records"][0]["pipelines"][0]["corrected"] = "something else"

    def threshold(ex):
        ex["prereg"]["threshold"]["shown_p50_s"] = 3.0

    def manifest_sha(ex):
        ex["manifest"]["sha256"] = "0" * 64

    def dropped(ex):
        ex["runs"][1]["records"].pop()

    def verdict(ex):
        ex["verdict"] = "FAIL"

    def code_hash(ex):
        ex["runs"][2]["file_sha256"]["PoC/voice-mode/readback/r1_readback.py"] = "0" * 64

    def summary(ex):
        ex["rules"]["vad600"]["shown"]["p90"] = 0.1

    def run_removed(ex):
        ex["runs"].pop(0)

    def reasons(ex):
        ex["runs"][0]["reasons"] = ["made up"]

    def true_end(ex):  # every time still in order, every read-back 0.2 s faster
        for r in ex["runs"][0]["records"]:
            r["true_end_t"] += 0.2

    def guard_rule(ex):  # the runs were guarded by the original rule
        ex["meta"]["guard_rule"] = "rolling-10-min"
        ex["meta"]["guard_limits"] = bench.es.GUARD_RULES["rolling-10-min"]

    def guard_check(ex):
        ex["runs"][0]["guard_checks"] = [{"host": {}, "reasons": [], "guard_rule": "rolling-10-min"}]

    return [time_, true_end, guard_rule, guard_check, corrected, threshold, manifest_sha, dropped, verdict, code_hash, summary, run_removed, reasons]


@pytest.mark.parametrize("mutate", _mutations(), ids=lambda f: f.__name__)
def test_checker_negative_controls(tmp_path, prereg_repo, mutate, testlog):
    root, sha = prereg_repo
    ex, js = write(tmp_path, synthetic_runs(), sha)
    bad = json.loads(js.read_text())
    mutate(bad)
    rewrite(js, bad)
    code, problems, _ = check.check(js, root)
    testlog(mutate.__name__, problems)
    assert code == check.INVALID and problems


def test_checker_needs_the_markdown_label_and_the_commit(tmp_path, prereg_repo):
    root, sha = prereg_repo
    ex, js = write(tmp_path, synthetic_runs(), sha)
    md = js.with_suffix(".md")
    md.write_text(md.read_text().replace(bench.guard.EVERYDAY_LABEL, ""))
    assert check.check(js, root)[0] == check.INVALID
    ex, js = write(tmp_path, synthetic_runs(), "0" * 40, name="y")
    code, problems, _ = check.check(js, root)
    assert code == check.INVALID and any("is not in commit" in p for p in problems)


# --------------------------------------------------------------------------
# with the real detector / a local streaming server (skipped when unavailable)
# --------------------------------------------------------------------------

def test_run_item_with_the_real_vad(testlog):
    pytest.importorskip("pipecat")
    np = pytest.importorskip("numpy")
    import asyncio

    entry = MANIFEST["items"][0]
    if not (bench.WAV_DIR / entry["wav"]).exists():
        pytest.skip("the T1 WAVs are not here")
    calls = []

    async def fake_pipeline(e, pcm16, clock, turn_end_t, index):
        calls.append((len(pcm16), turn_end_t))
        t = {"turn_end": turn_end_t}
        for k in ("stt_sent", "stt_done", "correction_start", "correction_done", "compose_start", "compose_done",
                  "render_start", "render_done", "tts_sent", "tts_first", "tts_done"):
            t[k] = clock()
        return {"t": t, "error": None}

    rec = asyncio.run(bench.run_item(entry, bench.WAV_DIR, 600, fake_pipeline))
    testlog(json.dumps({k: v for k, v in rec.items() if k != "pipelines"}))
    pcm = bench.es.tb.read_pcm(bench.WAV_DIR / entry["wav"])
    assert np is not None and calls and rec["true_end_t"] is not None
    st = bench.stages(rec)
    assert 0.4 <= st["turn_end"] <= 1.0
    assert calls[-1][0] == len(pcm) * 2 or calls[-1][0] >= int(rec["true_end_secs"] * 32000)
    assert bench.record_problems(rec) == []


def test_speak_streams_pcm(testlog):
    web = pytest.importorskip("aiohttp.web")
    import array
    import asyncio

    import aiohttp

    chunks = [array.array("h", [0] * 2400).tobytes(), array.array("h", [3000, -3000] * 1200).tobytes()]

    async def handler(request):
        body = await request.json()
        assert body["response_format"] == "pcm" and body["stream"] is True
        resp = web.StreamResponse()
        await resp.prepare(request)
        for c in chunks:
            await resp.write(c)
            await asyncio.sleep(0.05)
        await resp.write_eof()
        return resp

    async def go():
        app = web.Application()
        app.router.add_post("/v1/audio/speech", handler)
        runner = web.AppRunner(app)
        await runner.setup()
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        port = site._server.sockets[0].getsockname()[1]
        try:
            async with aiohttp.ClientSession() as s:
                import time

                return await bench.speak(s, "hello", time.perf_counter, f"http://127.0.0.1:{port}/v1/audio/speech")
        finally:
            await runner.cleanup()

    t, pcm = asyncio.run(go())
    testlog(t)
    assert pcm == b"".join(chunks)
    assert t["tts_sent"] <= t["tts_first"] < t["tts_first_audible"] <= t["tts_done"]


# --------------------------------------------------------------------------
# the gpu2 lock gate and declared deviations (added 2026-11-26)
# --------------------------------------------------------------------------

def local_shell(cmd):
    """Runs the lock's commands in a local shell: the lock is a plain
    directory, so a temporary one exercises exactly what ssh runs on m4."""
    r = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True)
    return r.returncode, r.stdout


def test_gpu2_lock_take_hold_release(tmp_path):
    path = str(tmp_path / "gpu2-lock")
    lock = bench.Gpu2Lock("local", path, "r1", retry_secs=0.05, run_cmd=local_shell, log=lambda *_: None)
    assert not lock.held()
    lock.acquire()
    assert lock.held() and (tmp_path / "gpu2-lock.owner").read_text().startswith("r1 ")
    lock.acquire()  # already ours: no second mkdir, no wait
    lock.release()
    assert not (tmp_path / "gpu2-lock").exists() and not lock.held()


def test_gpu2_lock_waits_for_another_track_and_never_releases_it(tmp_path):
    import threading
    import time

    path = tmp_path / "gpu2-lock"
    path.mkdir()
    (tmp_path / "gpu2-lock.owner").write_text("i1i2 someone\n")
    lock = bench.Gpu2Lock("local", str(path), "r1", retry_secs=0.05, run_cmd=local_shell, log=lambda *_: None)
    lock.release()  # not ours: left alone
    assert path.exists()
    t = threading.Timer(0.3, path.rmdir)
    t.start()
    t0 = time.monotonic()
    lock.acquire()
    t.join()
    assert time.monotonic() - t0 >= 0.25 and lock.held()


def test_checker_accepts_only_declared_bench_only_deviations(tmp_path, prereg_repo):
    root, sha = prereg_repo
    git = ["git", "-C", str(root), "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false",
           "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
    bench_file = root / check.BENCH_REPO_PATH
    bench_file.write_text(bench_file.read_text() + "\n# a harness change\n")
    subprocess.run(git + ["commit", "-q", "-am", "harness"], check=True)
    dev = subprocess.run(git[:3] + ["rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
    import hashlib

    new_h = hashlib.sha256(bench_file.read_bytes()).hexdigest()
    runs = synthetic_runs()
    runs[1]["file_sha256"][check.BENCH_REPO_PATH] = new_h
    ex, js = write(tmp_path, runs, sha, name="dev-undeclared")
    assert check.check(js, root)[0] == check.INVALID
    meta = {"stamp": "syn", "host": "m1-mini", "generated": "now", "prereg_commit": sha, "t1_export": None,
            "guard_rule": "since-first-check", "guard_limits": bench.es.GUARD_RULES["since-first-check"],
            "deviation_commits": [dev]}
    ex = bench.build_export(runs, MANIFEST, bench.PREREG["corpus"]["manifest_sha256"], meta)
    bench.write_export(ex, tmp_path / "dev-declared")
    assert check.check(tmp_path / "dev-declared.json", root)[:2] == (check.PASS, [])
    other = root / "PoC/voice-mode/readback/r1_readback.py"
    other.write_text(other.read_text() + "\n# a pipeline change\n")
    subprocess.run(git + ["commit", "-q", "-am", "pipeline"], check=True)
    bad = subprocess.run(git[:3] + ["rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
    meta["deviation_commits"] = [bad]
    ex = bench.build_export(runs, MANIFEST, bench.PREREG["corpus"]["manifest_sha256"], meta)
    bench.write_export(ex, tmp_path / "dev-bad")
    code, problems, _ = check.check(tmp_path / "dev-bad.json", root)
    assert code == check.INVALID and any("not only" in p for p in problems)
