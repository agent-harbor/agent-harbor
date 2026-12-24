#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests of scripts/session_search_baseline_compare.py (Fleet-Session-Archive.md §4, "The acceptance comparison").

No mocks: every case writes real files in a temporary directory and runs the
command's entry point (``main``). The data is synthetic: the baseline has the
columns of ``fleet-session-search find``, and the results the documented form
of ``ah search --sessions --format json`` (specs/CLI/search.md), with invented
hosts, ids and paths. Every refusal asserts its own reason and an empty stdout.
"""

from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import session_search_baseline_compare as cmp  # noqa: E402

URL = "https://github.com/example-org/ledger/pull/42"
STEM = "example-org-ledger-42"
URL2 = "https://github.com/example-org/site.docs/pull/7"
STEM2 = "example-org-site.docs-7"


def uid(n):
    return f"{n:08x}-1111-4222-8333-444444444444"


def tsv(columns, rows):
    return "".join("\t".join(r) + "\n" for r in [columns, *rows])


def row(rank, session, agent="claude", host="host-a", file="/srv/store/transcript.jsonl"):
    return (rank, host, agent, session, "2026-01-02T03:04:05.678Z", "-", "-", "2026-01-02T04:00:00Z", "-", file)


def hit(session, kind="agent_harbor"):
    """An imported session's hit (its server id differs from the native one), or a native one."""
    if kind == "agent_harbor":
        return {"session_kind": kind, "session_id": "server-side-id", "native_session_id": session}
    return {"session_kind": kind, "session_id": session}


def results(*hits, **changes):
    """The search document; ``Case.search`` fills in ``request.q`` unless ``changes`` names a request."""
    doc = {"schema_version": 1, "total_hits": len(hits), "truncated": False, "index_pending": 0, "unserved": [], "hits": list(hits)}
    doc.update(changes)
    return doc


def plain(n):
    return {"plain": n, "triage": 0}


PLAIN2 = plain(2)


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = tmp.name
        for d in ("baseline", "url", "body"):
            os.mkdir(os.path.join(self.dir, d))
        self.sample(URL)

    def write(self, name, text):
        with open(os.path.join(self.dir, name), "w", encoding="utf-8", newline="") as f:
            f.write(text)

    def sample(self, *urls):
        """The sample; each known pull request gets the .err file of a search that every host answered."""
        self.write("sample.tsv", tsv(cmp.SAMPLE_COLUMNS, [("census", "", u, "", "") for u in urls]))
        for url, stem in ((URL, STEM), (URL2, STEM2)):
            if url in urls:
                self.err(name=stem, url=url)

    def baseline(self, *rows, name=STEM):
        self.write(f"baseline/{name}.tsv", tsv(cmp.BASELINE_COLUMNS, rows))

    def search(self, url, body, stem=STEM):
        queries = {"url": {STEM: URL, STEM2: URL2}[stem], "body": "a sentence of the body"}
        for d, doc in (("url", url), ("body", body)):
            if doc is not None:
                if isinstance(doc, dict):
                    doc = {"request": {"q": queries[d], "agent": None, "limit": 100, "server": "hub"}, **doc}
                self.write(f"{d}/{stem}.json", json.dumps(doc))

    def err(self, *hosts, name=STEM, url=URL, head="topic"):
        self.write(f"baseline/{name}.err", f"# {url} state=OPEN head={head} created=- closed=-\n" + "".join(f"# {h}: unreachable\n" for h in hosts))

    def explain(self, *rows):
        self.write("explained.tsv", tsv(cmp.EXPLAINED_COLUMNS, rows))

    def run_cmd(self, *extra):
        p = lambda n: os.path.join(self.dir, n)  # noqa: E731
        args = ["--sample", p("sample.tsv"), "--baseline", p("baseline"), "--url-results", p("url"), "--body-results", p("body")]
        if os.path.exists(p("explained.tsv")):
            args += ["--explained", p("explained.tsv")]
        out, err = io.StringIO(), io.StringIO()
        return cmp.main(args + list(extra), out, err), out.getvalue(), err.getvalue()

    def result(self):
        code, out, err = self.run_cmd("--json")
        self.assertEqual((code, err), (0, ""))
        return json.loads(out)

    def pull(self):
        pulls = self.result()["pull_requests"]
        self.assertEqual(len(pulls), 1)
        return pulls[0]

    def refused(self, reason):
        code, out, err = self.run_cmd("--require-accepted")
        self.assertEqual((code, out), (2, ""))
        self.assertIn(reason, err)


class Verdicts(Case):
    def test_found_when_both_searches_return_every_creator_and_closer(self):
        self.baseline(row("LINKED", uid(1)), row("CREATED", uid(2), "codex"), row("MENTION", uid(3)))
        both = results(hit(uid(1)), hit(uid(2), "agent_native"))
        self.search(both, both)
        p = self.pull()
        self.assertEqual((p["verdict"], p["required"], p["found"], p["not_required"]), ("found", PLAIN2, {"url": PLAIN2, "body": PLAIN2}, 1))
        self.assertEqual(self.run_cmd("--require-accepted")[0], 0)

    def test_a_session_only_one_search_finds_is_missing(self):
        self.baseline(row("LINKED", uid(1)))
        for url, body, missed in ((results(hit(uid(1))), results(), ["body"]), (results(), results(hit(uid(1))), ["url"])):
            self.search(url, body)
            p = self.pull()
            self.assertEqual(p["verdict"], "missing")
            self.assertEqual([m["missed_by"] for m in p["missing"]], [missed])
            self.assertEqual(self.run_cmd("--require-accepted")[0], 1)
            self.assertEqual(self.run_cmd()[0], 0)

    def test_an_unsearched_pull_request_is_not_accepted_even_without_candidates(self):
        self.baseline(row("MENTION", uid(1)))
        self.search(results(), None)
        p = self.pull()
        self.assertEqual((p["verdict"], p["found"]), ("not-searched", {"url": plain(0), "body": None}))
        self.assertEqual(self.run_cmd("--require-accepted")[0], 1)

    def test_a_triage_creator_or_closer_must_be_found_and_is_counted_apart(self):
        self.baseline(row("LINKED", uid(1)), row("LINKED+TRIAGE", uid(2)), row("CREATED+TRIAGE", uid(3)))
        self.search(results(hit(uid(1)), hit(uid(2)), hit(uid(3))), results(hit(uid(1)), hit(uid(3))))
        p = self.pull()
        self.assertEqual((p["verdict"], p["required"]), ("missing", {"plain": 1, "triage": 2}))
        self.assertEqual(p["found"], {"url": {"plain": 1, "triage": 2}, "body": {"plain": 1, "triage": 1}})
        self.assertEqual([(m["session"], m["rank"]) for m in p["missing"]], [(uid(2), "LINKED+TRIAGE")])
        self.assertIn("\t1/1\t2/2\t1/1\t1/2\t0\tmissing\n", self.run_cmd()[1])
        self.explain((URL, uid(2), "host offline"))
        self.assertEqual(self.pull()["verdict"], "explained")

    def test_mentions_and_active_sessions_need_not_be_found(self):
        self.baseline(*(row(r, uid(i)) for i, r in enumerate(("MENTION", "ACTIVE", "MENTION+TRIAGE", "ACTIVE+TRIAGE"))))
        self.search(results(), results())
        p = self.pull()
        self.assertEqual((p["verdict"], p["required"], p["not_required"], p["missing"]), ("no-candidate", plain(0), 4, []))
        self.assertEqual(self.run_cmd("--require-accepted")[0], 0)

    def test_explained_only_when_every_missing_session_is(self):
        self.baseline(row("LINKED", uid(1)), row("LINKED", uid(2)))
        self.search(results(), results())
        self.explain((URL, uid(1), "host offline"))
        self.assertEqual(self.pull()["verdict"], "missing")
        self.explain((URL, uid(1), "host offline"), (URL, uid(2).upper(), "excluded as empty"))
        p = self.pull()
        self.assertEqual((p["verdict"], [m["reason"] for m in p["missing"]]), ("explained", ["host offline", "excluded as empty"]))
        self.assertEqual(self.run_cmd("--require-accepted")[0], 0)

    def test_an_explanation_of_a_found_session_is_listed_as_unused(self):
        self.baseline(row("LINKED", uid(1)))
        self.search(results(hit(uid(1))), results(hit(uid(1))))
        self.explain((URL, uid(1), "stale"))
        self.assertEqual(self.result()["unused_explanations"], [{"url": URL, "session": uid(1), "reason": "stale"}])

    def test_an_incomplete_search_is_marked_and_does_not_change_the_verdict(self):
        self.baseline(row("LINKED", uid(1)))
        full = {"q": URL, "agent": None, "limit": 2, "server": "hub"}
        for doc in (
            results(truncated=True),
            results(unserved=[{"part": "x", "needs": "words", "reason": "r"}]),
            results(hit(uid(7)), hit(uid(8)), request=full),
        ):
            with self.subTest(doc):
                self.search(doc, results(hit(uid(1))))
                p = self.pull()
                self.assertEqual((p["verdict"], p["incomplete_search"]), ("missing", ["url"]))
        self.search(results(hit(uid(7)), request=full), results(hit(uid(1))))
        self.assertEqual(self.pull()["incomplete_search"], [])

    def test_a_search_with_sessions_waiting_to_be_indexed_fails_the_run(self):
        self.baseline(row("LINKED", uid(1)))
        for url, body in ((3, 0), (0, 3)):
            self.search(results(hit(uid(1)), index_pending=url), results(hit(uid(1)), index_pending=body))
            code, out, err = self.run_cmd()
            self.assertEqual(code, 1)
            self.assertIn("incomplete (index_pending: 3)\n", out)
            self.assertTrue(out.endswith("NOT ACCEPTED\n"))
            self.assertIn("search again", err)

    def test_unknown_completeness_is_not_accepted_without_the_flag(self):
        self.baseline(row("LINKED", uid(1)))
        doc = results(hit(uid(1)))
        del doc["index_pending"]
        self.search(doc, results(hit(uid(1))))
        warning = "WARNING: 1 results files have no index_pending: whether the index was complete is unknown"
        code, out, _ = self.run_cmd("--require-accepted")
        self.assertEqual(code, 1)
        self.assertIn(warning + "\n", out)
        self.assertIn("\tfound\n", out)
        self.assertTrue(out.endswith("\nNOT ACCEPTED\n"))
        self.assertNotIn("--allow-unknown-completeness", out)
        self.assertEqual(self.run_cmd()[0], 0)
        code, out, err = self.run_cmd("--json", "--require-accepted")
        doc = json.loads(out)
        self.assertEqual((code, doc["completeness_unknown"], doc["unknown_completeness_allowed"], doc["accepted"]), (1, 1, False, False))
        self.assertIn(warning, err)
        # The flag accepts it, and the output keeps the warning and says that the flag was used.
        code, out, _ = self.run_cmd("--require-accepted", "--allow-unknown-completeness")
        self.assertEqual(code, 0)
        self.assertIn(warning + "\nunknown completeness allowed by --allow-unknown-completeness\n", out)
        self.assertTrue(out.endswith("\nACCEPTED\n"))
        code, out, err = self.run_cmd("--json", "--require-accepted", "--allow-unknown-completeness")
        doc = json.loads(out)
        self.assertEqual((code, doc["unknown_completeness_allowed"], doc["accepted"]), (0, True, True))
        self.assertIn(warning, err)
        self.search(results(hit(uid(1))), None)
        self.assertNotIn("WARNING", self.run_cmd()[1])

    def test_the_flag_is_reported_and_excuses_nothing_else(self):
        self.baseline(row("LINKED", uid(1)))
        flags = ("--require-accepted", "--allow-unknown-completeness")
        both = results(hit(uid(1)))
        self.search(both, both)
        code, out, _ = self.run_cmd(*flags)
        self.assertEqual(code, 0)
        self.assertIn("\nunknown completeness allowed by --allow-unknown-completeness\n", out)
        for url, body in ((results(hit(uid(1)), index_pending=3), both), (results(), both), (None, both)):
            with self.subTest(url):
                self.search(url, body)
                if url is None:
                    os.remove(os.path.join(self.dir, f"url/{STEM}.json"))
                code, out, _ = self.run_cmd(*flags)
                self.assertEqual(code, 1)
                self.assertTrue(out.endswith("\nNOT ACCEPTED\n"))


class SessionKeys(Case):
    def found(self, baseline_row, native_id):
        self.baseline(baseline_row)
        self.search(results(hit(native_id)), results(hit(native_id)))
        p = self.pull()
        self.assertEqual(p["required"], plain(1))
        return p["verdict"] == "found"

    def test_a_sub_agent_is_its_own_session_not_its_parent(self):
        sub = row("LINKED", f"{uid(1)}/agent-0a1b", file=f"/srv/store/{uid(1)}/subagents/agent-0a1b.jsonl")
        self.assertTrue(self.found(sub, "agent-0a1b"))
        self.assertFalse(self.found(sub, uid(1)))

    def test_a_windows_sub_agent_has_the_same_key(self):
        path = f"C:\\store\\{uid(1)}\\subagents\\agent-0a1b.jsonl"
        self.assertTrue(self.found(row("LINKED", "agent-0a1b", file=path), "agent-0a1b"))

    def test_a_codex_rollout_name_and_an_empty_session_give_the_thread_id(self):
        rollout = f"rollout-2026-01-02T03-04-05-{uid(5)}"
        self.assertTrue(self.found(row("CREATED", rollout, "codex"), uid(5)))
        self.assertTrue(self.found(row("CREATED", "-", "codex", file=f"/srv/{uid(4)}/{rollout}.jsonl"), uid(5)))

    def test_an_agy_row_takes_the_conversation_id_from_its_session_or_path(self):
        self.assertTrue(self.found(row("CREATED", f"conversations/{uid(6)}.db", "agy"), uid(6)))
        self.assertTrue(self.found(row("CREATED", "logs/transcript.jsonl", "agy", file=f"/srv/brain/{uid(6)}/logs/transcript.jsonl"), uid(6)))

    def test_ids_match_in_any_case(self):
        self.assertTrue(self.found(row("LINKED", uid(0xABC).upper()), uid(0xABC)))
        self.assertTrue(self.found(row("LINKED", uid(0xABC)), uid(0xABC).upper()))

    def test_the_servers_own_id_does_not_stand_for_an_imported_session(self):
        self.assertFalse(self.found(row("LINKED", "server-side-id"), uid(1)))

    def test_a_chat_hit_finds_nothing(self):
        self.baseline(row("LINKED", uid(1)))
        self.search(*[results({"session_kind": "chat", "session_id": uid(1)})] * 2)
        self.assertEqual(self.pull()["verdict"], "missing")

    def test_copies_on_two_hosts_are_one_session(self):
        self.baseline(row("LINKED", uid(1), host="host-b"), row("MENTION", uid(1), host="host-a"))
        self.search(results(), results())
        p = self.pull()
        self.assertEqual((p["required"], p["not_required"]), (plain(1), 0))
        self.assertEqual([(m["hosts"], m["rank"]) for m in p["missing"]], [(["host-a", "host-b"], "LINKED")])


class Reruns(Case):
    def test_a_rerun_beside_the_main_file_changes_nothing(self):
        self.baseline(row("LINKED", uid(1)), row("CREATED", uid(2), host="host-m"))
        self.search(results(), results(hit(uid(1))))
        before = [self.run_cmd(), self.run_cmd("--json")]
        long_name = "host-m.example"
        self.baseline(row("CREATED", uid(2).upper(), host=long_name), name=f"{STEM}.host-m")
        self.assertEqual([self.run_cmd(), self.run_cmd("--json")], before)
        self.assertIn(uid(2), before[1][1])

    def test_a_rerun_row_that_was_not_merged_is_refused(self):
        self.baseline(row("MENTION", uid(1)))
        self.search(results(), results())
        self.assertEqual(self.pull()["verdict"], "no-candidate")
        for rank, key, reason in (
            ("LINKED", uid(3), f"holds session '{uid(3)}', which '{STEM}.tsv' lacks"),
            ("MENTION", uid(3), f"holds session '{uid(3)}', which '{STEM}.tsv' lacks"),
            ("LINKED", uid(1), f"ranks session '{uid(1)}' LINKED, which '{STEM}.tsv' does not"),
            ("MENTION+TRIAGE", uid(1), f"ranks session '{uid(1)}' MENTION+TRIAGE, which '{STEM}.tsv' does not"),
        ):
            with self.subTest(rank=rank, key=key):
                self.baseline(row("MENTION", uid(1), host="host-m.example"), row(rank, key, host="host-m.example"), name=f"{STEM}.host-m")
                self.refused(f"{STEM}.host-m.tsv: {reason}")

    def test_every_rerun_of_every_pull_request_is_checked(self):
        self.sample(URL, URL2)
        for stem in (STEM, STEM2):
            self.baseline(row("LINKED", uid(1)), name=stem)
            self.search(*[results(hit(uid(1)))] * 2, stem=stem)
        for stem in (STEM, STEM2):
            for host in ("host-m", "host-n"):
                with self.subTest(stem=stem, host=host):
                    self.baseline(row("LINKED", uid(1)), row("LINKED", uid(9)), name=f"{stem}.{host}")
                    self.refused(f"{stem}.{host}.tsv: holds session '{uid(9)}'")
                    self.baseline(row("LINKED", uid(1)), name=f"{stem}.{host}")
                    self.assertEqual(self.run_cmd("--require-accepted")[0], 0)

    def test_a_malformed_rerun_is_refused(self):
        self.baseline(row("LINKED", uid(1)))
        self.search(results(hit(uid(1))), results(hit(uid(1))))
        self.write(f"baseline/{STEM}.host-m.tsv", "")
        self.refused(f"{STEM}.host-m.tsv: header is not 'rank host agent session")

    def test_the_rank_shown_is_the_one_that_made_the_session_required(self):
        self.search(results(), results())
        for ranks, shown in ((("CREATED", "LINKED+TRIAGE"), "CREATED"), (("MENTION", "CREATED+TRIAGE"), "CREATED+TRIAGE")):
            self.baseline(*(row(r, uid(1)) for r in ranks))
            self.assertEqual([m["rank"] for m in self.pull()["missing"]], [shown])

    def test_a_dot_in_a_repository_name_is_not_a_rerun(self):
        self.sample(URL2)
        self.baseline(row("LINKED", uid(1)), name=STEM2)
        self.baseline(row("LINKED", uid(1)), name=f"{STEM2}.host-m")
        self.search(results(), results(), stem=STEM2)
        self.assertEqual(self.pull()["required"], plain(1))


class Hosts(Case):
    """Which hosts the baseline covers (spec: "Hosts that did not answer")."""

    LIMIT = "LIMIT: {} did not answer for {} of {} pull requests: sessions only it holds are not in the baseline"
    ALLOWED = "unanswered host allowed by --allow-unanswered-host: {}"
    UNKNOWN = "LIMIT: which hosts answered is unknown for {} of {} pull requests (no usable .err file)"

    def setUp(self):
        super().setUp()
        self.baseline(row("LINKED", uid(1)))
        self.search(*[results(hit(uid(1)))] * 2)

    def unanswered(self):
        return self.pull()["unanswered_hosts"]

    def tail(self, accepted, *allowed):
        """The lines between the verdict totals and the final line, which agrees with the exit status."""
        flags = [arg for host in allowed for arg in ("--allow-unanswered-host", host)]
        self.assertEqual(self.run_cmd(*flags)[0], 0)
        code, out, err = self.run_cmd("--require-accepted", *flags)
        self.assertEqual((code, err), (0 if accepted else 1, ""))
        lines = out.splitlines()
        self.assertEqual(lines[-1], "ACCEPTED" if accepted else "NOT ACCEPTED")
        doc = json.loads(self.run_cmd("--json", *flags)[1])
        self.assertEqual((doc["accepted"], doc["allowed_unanswered_hosts"]), (accepted, sorted(set(allowed))))
        self.assertEqual([p["verdict"] for p in doc["pull_requests"]], ["found"] * len(doc["pull_requests"]))
        totals = next(i for i, line in enumerate(lines) if line.startswith("found "))
        return lines[totals + 1 : -1]

    def test_a_host_that_did_not_answer_is_not_accepted_unless_it_is_named(self):
        self.err("host-z", "host-y")
        self.assertEqual(self.unanswered(), ["host-y", "host-z"])
        limits = [self.LIMIT.format("host-y", 1, 1), self.LIMIT.format("host-z", 1, 1)]
        self.assertEqual(self.tail(False), limits)
        for one in ("host-y", "host-z"):
            self.assertEqual(self.tail(False, one), [*limits, self.ALLOWED.format(one)])
        for wrong in ("host", "HOST-Z", "*", "host-y,host-z", ""):
            with self.subTest(wrong):
                self.assertEqual(self.tail(False, "host-y", wrong)[:2], limits)
        both = [self.ALLOWED.format("host-y"), self.ALLOWED.format("host-z")]
        self.assertEqual(self.tail(True, "host-z", "host-y", "host-z"), limits + both)
        self.assertEqual(self.result()["limits"], {"unanswered_hosts": {"host-y": 1, "host-z": 1}, "hosts_unknown": 0})

    def test_every_host_answered(self):
        self.err()
        self.assertEqual((self.unanswered(), self.tail(True)), ([], []))
        self.assertEqual(self.tail(True, "host-z"), [self.ALLOWED.format("host-z")])
        self.assertEqual(self.result()["limits"], {"unanswered_hosts": {}, "hosts_unknown": 0})

    def test_an_absent_or_cut_off_err_file_is_unknown_and_nothing_allows_it(self):
        head = "state=OPEN head=topic created=- closed=-"
        for text in (None, "", "# host-z: unreachable\n", f"# {URL2} {head}\n", f"# {URL}0 {head}\n", f"# {URL} state=OPEN"):
            with self.subTest(text):
                if text is None:
                    os.remove(os.path.join(self.dir, f"baseline/{STEM}.err"))
                else:
                    self.write(f"baseline/{STEM}.err", text)
                self.assertIsNone(self.unanswered())
                self.assertEqual(self.tail(False), [self.UNKNOWN.format(1, 1)])
                self.assertEqual(self.tail(False, "host-z"), [self.UNKNOWN.format(1, 1), self.ALLOWED.format("host-z")])
                code = self.run_cmd("--require-accepted", "--allow-unknown-completeness")[0]
                self.assertEqual(code, 1)
                self.assertEqual(self.result()["limits"], {"unanswered_hosts": {}, "hosts_unknown": 1})

    def test_a_rerun_that_answered_clears_its_own_host_only(self):
        self.err("host-m", "host-z")
        self.baseline(row("LINKED", uid(1), host="host-m.example"), name=f"{STEM}.host-m")
        self.assertEqual(self.unanswered(), ["host-z"])
        self.baseline(name=f"{STEM}.host-m")
        self.err(name=f"{STEM}.host-m")
        self.assertEqual(self.unanswered(), ["host-z"])

    def test_a_rerun_that_does_not_show_an_answer_clears_nothing(self):
        self.err("host-m")
        self.baseline(name=f"{STEM}.host-m")
        self.assertEqual(self.unanswered(), ["host-m"])
        self.write(f"baseline/{STEM}.host-m.err", "")
        self.assertEqual(self.unanswered(), ["host-m"])
        self.err("host-m", name=f"{STEM}.host-m")
        self.assertEqual(self.unanswered(), ["host-m"])

    def test_an_err_file_alone_is_not_a_rerun(self):
        self.err("host-m")
        self.err(name=f"{STEM}.host-m")
        self.assertEqual(self.unanswered(), ["host-m"])

    def test_the_limits_count_pull_requests(self):
        self.sample(URL, URL2)
        self.baseline(row("LINKED", uid(1)), name=STEM2)
        self.search(*[results(hit(uid(1)))] * 2, stem=STEM2)
        self.err("host-z")
        os.remove(os.path.join(self.dir, f"baseline/{STEM2}.err"))
        self.assertEqual(self.tail(False), [self.LIMIT.format("host-z", 1, 2), self.UNKNOWN.format(1, 2)])
        self.err("host-z", name=STEM2, url=URL2)
        self.assertEqual(self.result()["limits"], {"unanswered_hosts": {"host-z": 2}, "hosts_unknown": 0})
        self.assertEqual(self.tail(True, "host-z"), [self.LIMIT.format("host-z", 2, 2), self.ALLOWED.format("host-z")])
        self.err("host-y", name=STEM2, url=URL2)
        self.assertEqual(self.tail(False, "host-z")[:2], [self.LIMIT.format("host-y", 1, 2), self.LIMIT.format("host-z", 1, 2)])

    def test_a_search_without_the_head_branch_is_refused(self):
        reason = "shows that the pull request was searched without its head branch (head=?)"
        self.err(head="?")
        self.refused(f"{STEM}.err: {reason}")
        # A rerun is checked too, whatever the first search says and whether or not its host needed one.
        for first in (lambda: self.err("host-m"), self.err, lambda: os.remove(os.path.join(self.dir, f"baseline/{STEM}.err"))):
            first()
            self.baseline(row("LINKED", uid(1)), name=f"{STEM}.host-m")
            self.err(name=f"{STEM}.host-m", head="?")
            self.refused(f"{STEM}.host-m.err: {reason}")
            os.remove(os.path.join(self.dir, f"baseline/{STEM}.host-m.err"))
        # A rerun that knew the branch does not excuse the first search.
        self.err("host-m", head="?")
        self.err(name=f"{STEM}.host-m")
        self.refused(f"{STEM}.err: {reason}")

    def test_an_empty_head_branch_is_refused_in_a_first_search(self):
        self.err(head="")
        self.refused(f"{STEM}.err: shows that the pull request was searched without its head branch (head=)")

    def test_an_empty_head_branch_is_refused_in_a_rerun(self):
        self.err("host-m")
        self.baseline(row("LINKED", uid(1)), name=f"{STEM}.host-m")
        self.err(name=f"{STEM}.host-m", head="")
        self.refused(f"{STEM}.host-m.err: shows that the pull request was searched without its head branch (head=)")

    def test_only_the_pull_requests_own_line_tells_its_head_branch(self):
        self.err()
        with open(os.path.join(self.dir, f"baseline/{STEM}.err"), "a", encoding="utf-8") as f:
            f.write(f"# {URL2} state=OPEN head=? created=- closed=-\n# note: head=?\n")
        self.assertEqual(self.tail(True), [])
        self.err(head="what-head=?")
        self.assertEqual(self.tail(True), [])


class Output(Case):
    def test_the_table_names_the_verdicts_and_no_path(self):
        self.sample(URL, URL2)
        self.baseline(row("LINKED", uid(1), file="/srv/secret-path/x.jsonl"), row("LINKED", "agent-0a1b2c3d4e"))
        self.baseline(row("LINKED", uid(2)), name=STEM2)
        self.search(results(), results(hit(uid(1))))
        self.search(results(hit(uid(2))), results(hit(uid(2))), stem=STEM2)
        self.err("host-z")
        os.remove(os.path.join(self.dir, f"baseline/{STEM2}.err"))
        code, out, err = self.run_cmd()
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(
            out.splitlines(),
            [
                "pull request\turl\turl+triage\tbody\tbody+triage\tother\tverdict",
                "example-org/ledger#42\t0/2\t0/0\t1/2\t0/0\t0\tmissing",
                "  missing\thost-a:00000001\tclaude\tLINKED\tnot found by url\tUNEXPLAINED",
                "  missing\thost-a:agent-0a1b2c3d4e\tclaude\tLINKED\tnot found by url or body\tUNEXPLAINED",
                "example-org/site.docs#7\t1/1\t0/0\t1/1\t0/0\t0\tfound",
                "found 1, explained 0, no-candidate 0, missing 1, incomplete 0, not-searched 0",
                "LIMIT: host-z did not answer for 1 of 2 pull requests: sessions only it holds are not in the baseline",
                "LIMIT: which hosts answered is unknown for 1 of 2 pull requests (no usable .err file)",
                "NOT ACCEPTED",
            ],
        )
        self.assertNotIn("secret-path", self.run_cmd("--json")[1])


class Refusals(Case):
    def setUp(self):
        super().setUp()
        self.baseline(row("LINKED", uid(1)))
        self.search(results(hit(uid(1))), results(hit(uid(1))))

    def test_the_unchanged_fixture_is_accepted(self):
        self.assertEqual(self.run_cmd("--require-accepted")[0], 0)

    def test_sample(self):
        self.write("sample.tsv", "url\n" + URL + "\n")
        self.refused("header is not 'source state url created closed'")
        self.sample("https://github.com/example-org/ledger/issues/42")
        self.refused("is not a GitHub pull request URL")
        self.sample(URL, URL)
        self.refused(f"a second pull request is named '{STEM}'")
        self.sample()
        self.refused("names no pull request")

    def test_a_baseline_file_missing_or_of_no_sampled_pull_request(self):
        self.sample(URL, URL2)
        self.refused(f"has no '{STEM2}.tsv'")
        self.sample(URL)
        self.baseline(name="example-org-other-1")
        self.refused("example-org-other-1.tsv: belongs to no pull request of the sample")

    def test_a_rerun_without_its_first_run(self):
        os.rename(os.path.join(self.dir, f"baseline/{STEM}.tsv"), os.path.join(self.dir, f"baseline/{STEM}.host-m.tsv"))
        self.refused(f"has no '{STEM}.tsv'")

    def test_baseline_rows(self):
        self.baseline(row("OPENED", uid(1)))
        self.refused("line 2: unknown rank 'OPENED'")
        self.baseline(row("LINKED", uid(1))[:-1])
        self.refused("line 2: has 9 columns, not 10")
        self.baseline(row("LINKED", "-"))
        self.refused("line 2: names no session")
        self.write(f"baseline/{STEM}.tsv", "")
        self.refused("header is not 'rank host agent session")

    def test_a_row_of_another_agent_without_a_uuid(self):
        # The hits hold the very text of the row, so only a refusal keeps it from counting as found.
        self.search(*[results(hit(uid(1)), hit("logs/notes.jsonl"), hit("-"))] * 2)
        for agent in ("codex", "agy", "opencode"):
            for rank in ("LINKED", "MENTION"):
                for session in ("logs/notes.jsonl", "-"):
                    with self.subTest(agent=agent, rank=rank, session=session):
                        bad = row(rank, session, agent)
                        self.baseline(row("LINKED", uid(1)), bad)
                        self.refused(f"{STEM}.tsv line 3: the '{agent}' row has no UUID in its session or file")
                        self.baseline(row("LINKED", uid(1)))
                        self.baseline(bad, name=f"{STEM}.host-m")
                        self.refused(f"{STEM}.host-m.tsv line 2: the '{agent}' row has no UUID in its session or file")
                        os.remove(os.path.join(self.dir, f"baseline/{STEM}.host-m.tsv"))

    def test_results(self):
        for doc, reason in (
            ({"schema_version": 1, "query": "x", "errors": []}, "is an error document"),
            (results(schema_version=2), "schema_version is not 1"),
            (results(schema_version=True), "schema_version is not 1"),
            (results(hits=None), "'hits' is not a list"),
            (results(truncated=0), "'truncated' is not a boolean"),
            (results(index_pending=-1), "'index_pending' is not a count"),
            (results(index_pending=None), "'index_pending' is not a count"),
            (results(unserved=None), "'unserved' is not a list"),
            (results(request=None), "'request' is not a JSON object"),
            (results(request={"q": " ", "limit": 100}), "'request.q' is not a query"),
            (results(request={"q": URL, "limit": 0}), "'request.limit' is not a positive integer"),
            (results(request={"q": URL2, "limit": 100}), f"searched for '{URL2}', not for '{URL}'"),
            (results({"session_kind": "other", "session_id": "x"}), "unknown session_kind 'other'"),
            (results({"session_kind": "agent_native"}), "hits[0]: names no session"),
            ([], "is not a JSON object"),
        ):
            with self.subTest(reason):
                self.search(doc, results())
                self.refused(reason)
        self.search(results(), results(request={"q": f"see {URL}", "limit": 100}))
        self.refused("searched for the pull request's URL, not for a sentence of its body")
        self.write(f"url/{STEM}.json", "{")
        self.refused("is not JSON")

    def test_explanations(self):
        for rows, reason in (
            ([(URL2, uid(1), "r")], "names a pull request that is not in the sample"),
            ([(URL, uid(1), " ")], "gives no reason"),
            ([(URL, "", "r")], "names no session"),
            ([(URL, uid(1), "r"), (URL, uid(1), "s")], "explains the same session twice"),
        ):
            with self.subTest(reason):
                self.explain(*rows)
                self.refused(reason)

    def test_an_absent_directory(self):
        os.rename(os.path.join(self.dir, "url"), os.path.join(self.dir, "elsewhere"))
        self.refused("cannot be listed")


if __name__ == "__main__":
    unittest.main()
