# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_spike_results.py on synthetic exports (synthetic.py says why).

An export built by spike_analysis.export from a good raw record passes. The
negative controls are the edits a careless or dishonest export could carry,
and each must fail the check: an edited median, an edited verdict, a
loosened bar or fallback, a dropped run, a pre-registration commit that
does not hold prereg.json or holds another version of it, a raw record made
with another prereg.json, a missing or contradicting markdown.

The pre-registration commit is a real one, in a throwaway git repository
under tmp_path (`git init`, one commit of prereg.json at its repo path):
the checker's `git show` runs for real; only the repository is not
agent-harbor's, so that a test can commit a different prereg.json.
"""

import copy
import json
import shutil
import subprocess

import check_spike_results as check
import pytest
import spike_analysis as sa
import synthetic as syn


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, check=True).stdout.strip()


@pytest.fixture
def repo(tmp_path):
    """A git repo whose one commit holds prereg.json at its agent-harbor path."""
    root = tmp_path / "repo"
    dest = root / sa.PREREG_REPO_PATH
    dest.parent.mkdir(parents=True)
    shutil.copy(sa.PREREG, dest)
    git(root.parent, "init", "-q", str(root))
    git(root, "-c", "user.email=t@example.invalid", "-c", "user.name=t", "add", ".")
    git(root, "-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-q", "-m", "prereg")
    return root, git(root, "rev-parse", "HEAD")


def write_export(tmp_path, doc, md=None):
    out = tmp_path / "2026-11-27-tts-decode-spike.json"
    out.write_text(json.dumps(doc, indent=1))
    out.with_suffix(".md").write_text(sa.markdown(doc) if md is None else md)
    return out


def export(commit, raw=None):
    # Through a JSON round trip, as the file on disk is.
    return json.loads(json.dumps(sa.build_export(raw or syn.good_raw(), syn.PREREG, syn.PREREG_SHA, commit)))


def run_check(tmp_path, repo, doc, md=None):
    root, _ = repo
    return check.check(write_export(tmp_path, doc, md), prereg_path=root / sa.PREREG_REPO_PATH, repo=root)


def test_good_export_passes(tmp_path, repo, testlog):
    problems = run_check(tmp_path, repo, export(repo[1]))
    testlog(problems)
    assert problems == []


def test_an_invalid_run_still_checks_honestly(tmp_path, repo, testlog):
    raw = syn.mutated(lambda runs: runs["v2_warm"]["profile"].update(graph_launches=0))
    doc = export(repo[1], raw)
    problems = run_check(tmp_path, repo, doc)
    testlog(doc["verdict"]["verdict"], problems)
    assert doc["verdict"]["verdict"] == "invalid" and problems == []


def _edit_median(doc):
    doc["summary"]["variants"]["v2_warm"]["steps"]["median"] = 1.0


def _flip_verdict(doc):
    doc["verdict"]["verdict"] = "pass_load_not_reached"


def _loosen_bar(doc):
    doc["bar"]["median_step_ms_max"] = 4.0


def _loosen_fallback(doc):
    doc["fallback"]["median_step_ms_max"] = 8.0


def _drop_run(doc):
    doc["runs"].pop("v1_cold")


def _faster_steps(doc):
    # The raw steps edited without the summary: the recomputation differs.
    for r in doc["runs"]["v2_warm"]["replies"]:
        r["decode_ms"] = [1.0] * len(r["decode_ms"])


def _bogus_commit(doc):
    doc["prereg"]["commit"] = "0" * 40


def _no_commit(doc):
    doc["prereg"]["commit"] = None


def _raw_other_prereg(doc):
    doc["prereg"]["raw_prereg_sha256"] = "e" * 64


def _export_other_prereg(doc):
    doc["prereg"]["sha256"] = "e" * 64


def _schema(doc):
    doc["schema"] = "vuc-spike-tts-decode/0"


MUTATIONS = {f.__name__.strip("_"): f for f in (_edit_median, _flip_verdict, _loosen_bar, _loosen_fallback, _drop_run,
                                                 _faster_steps, _bogus_commit, _no_commit, _raw_other_prereg,
                                                 _export_other_prereg, _schema)}


@pytest.mark.parametrize("name", sorted(MUTATIONS))
def test_each_mutation_fails(name, tmp_path, repo, testlog):
    doc = export(repo[1])
    MUTATIONS[name](doc)
    problems = run_check(tmp_path, repo, doc)
    testlog(name, problems)
    assert problems


def test_prereg_changed_after_its_commit_fails(tmp_path, repo, testlog):
    root, commit = repo
    path = root / sa.PREREG_REPO_PATH
    loosened = copy.deepcopy(syn.PREREG)
    loosened["bar"]["median_step_ms_max"] = 4.0
    path.write_text(json.dumps(loosened, indent=2) + "\n")
    problems = check.check(write_export(tmp_path, export(commit)), prereg_path=path, repo=root)
    testlog(problems)
    assert any("is not the prereg.json beside" in p for p in problems)


def test_markdown_missing_or_contradicting_fails(tmp_path, repo, testlog):
    doc = export(repo[1])
    out = write_export(tmp_path, doc)
    out.with_suffix(".md").unlink()
    root = repo[0]
    missing = check.check(out, prereg_path=root / sa.PREREG_REPO_PATH, repo=root)
    wrong = run_check(tmp_path, repo, doc, md=sa.markdown(doc).replace("Verdict: pass\n", "Verdict: fail\n"))
    testlog(missing, wrong)
    assert any("is missing" in p for p in missing)
    assert any("does not state" in p for p in wrong)


def test_main_exit_codes(tmp_path, repo, testlog, capsys):
    assert check.main([]) == 2
    bad = tmp_path / "nope.json"
    assert check.main([str(bad)]) == 1
    testlog(capsys.readouterr().out[-200:])
