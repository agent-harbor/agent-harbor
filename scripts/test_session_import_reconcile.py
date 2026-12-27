#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests of scripts/session_import_reconcile.py (Fleet-Session-Archive.md §3, "The backfill's reconciliation").

No mocks: every case writes real JSON files in a temporary directory and runs the
command's entry point (``main``) or the library functions on them. The fixtures
are shaped from the two documented schemas (``ah.server-import-census.v1`` in
Fleet-Session-Archive.md §3, ``ah.session-import-count.v1`` in specs/CLI/session.md),
not from live server data. Every refusal asserts its own reason text, and that
nothing reaches stdout.
"""

from __future__ import annotations

import copy
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import session_import_reconcile as sir  # noqa: E402

ORG = "org-1"
SERVER = "http://hub.example:39030"


def census(*rows):
    """A census object from (org_id, origin_node, origin_host, agent, sessions, native_bytes) tuples."""
    out = [
        {"org_id": o, "origin_node": n, "origin_host": h, "agent": a, "sessions": s, "native_bytes": b}
        for (o, n, h, a, s, b) in rows
    ]
    return {
        "schema": sir.CENSUS_SCHEMA,
        "rows": out,
        "total": {"sessions": sum(r["sessions"] for r in out), "native_bytes": sum(r["native_bytes"] for r in out)},
    }


def counts(held_current=0, held_older=0, growing=0, upload_unfinished=0, missing=0):
    c = {
        "held_current": held_current,
        "held_older": held_older,
        "growing": growing,
        "upload_unfinished": upload_unfinished,
        "missing": missing,
    }
    c["local"] = sum(c.values())
    return c


def report(host, node, agents, markers=(0, 0, 0), server=SERVER):
    """A count report; ``agents`` maps an agent name to a counts() object; totals are their sums."""
    totals = {k: sum(a[k] for a in agents.values()) for k in ("local",) + sir.CATEGORIES}
    return {
        "schema": sir.COUNT_SCHEMA,
        "server": server,
        "host": host,
        "origin_node": node,
        "totals": totals,
        "agents": agents,
        "markers": dict(zip(sir.MARKERS, markers)),
        "missing_sample": [],
        "missing_sample_limit": 20,
        "requests": 1,
    }


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.n = 0

    def write(self, obj, raw=None):
        """Write one fresh input file (a fresh path per input) and return its path."""
        self.n += 1
        path = os.path.join(self.tmp.name, f"in-{self.n}.json")
        with open(path, "w", encoding="utf-8") as f:
            f.write(raw if raw is not None else json.dumps(obj))
        return path

    def run_main(self, census_obj, reports, *extra, census_raw=None):
        args = ["--census", self.write(census_obj, census_raw)]
        for r in reports:
            args += ["--count", self.write(r)]
        out, err = io.StringIO(), io.StringIO()
        rc = sir.main(args + list(extra), stdout=out, stderr=err)
        return rc, out.getvalue(), err.getvalue()

    def run_json(self, census_obj, reports, *extra):
        rc, out, err = self.run_main(census_obj, reports, "--json", *extra)
        self.assertEqual(err, "")
        return rc, json.loads(out)

    def refused(self, census_obj, reports, reason, *extra, census_raw=None):
        rc, out, err = self.run_main(census_obj, reports, *extra, census_raw=census_raw)
        self.assertEqual(rc, sir.EXIT_BAD_INPUT, err)
        self.assertEqual(out, "", "a refused input must print nothing on stdout")
        self.assertIn(reason, err)


class Verdicts(Case):
    def test_a_host_whose_sessions_the_server_all_holds_is_reconciled(self):
        rc, res = self.run_json(
            census((ORG, "node-a", "a", "claude-code", 3, 300)), [report("a", "node-a", {"claude-code": counts(held_current=3)})]
        )
        self.assertEqual(rc, 0)
        row = res["hosts"][0]["rows"][0]
        self.assertEqual((row["sessions"], row["registered"], row["server_only"], row["status"]), (3, 3, 0, "reconciled"))
        self.assertTrue(res["hosts"][0]["reconciled"])
        self.assertTrue(res["reconciled"])

    def test_missing_sessions_leave_the_row_pending_and_require_reconciled_exits_1(self):
        c = census((ORG, "node-a", "a", "codex", 2, 20))
        r = [report("a", "node-a", {"codex": counts(held_current=2, missing=1)})]
        rc, res = self.run_json(c, r)
        self.assertEqual(rc, 0, "without --require-reconciled the exit is 0 whatever the counts")
        self.assertEqual(res["hosts"][0]["rows"][0]["status"], "pending")
        self.assertFalse(res["reconciled"])
        rc, _ = self.run_json(c, r, "--require-reconciled")
        self.assertEqual(rc, sir.EXIT_NOT_RECONCILED)

    def test_held_older_and_upload_unfinished_are_pending_growing_is_held(self):
        cases = {
            "held_older": (counts(held_older=1), "pending"),
            "upload_unfinished": (counts(upload_unfinished=1), "pending"),
            "growing": (counts(growing=1), "reconciled"),
        }
        for name, (cnt, want) in cases.items():
            with self.subTest(category=name):
                _, res = self.run_json(census((ORG, "node-a", "a", "goose", 1, 9)), [report("a", "node-a", {"goose": cnt})])
                row = res["hosts"][0]["rows"][0]
                self.assertEqual((row["registered"], row["server_only"], row["status"]), (1, 0, want))

    def test_more_registered_sessions_than_server_rows_is_inconsistent(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "claude-code", 1, 10)), [report("a", "node-a", {"claude-code": counts(held_current=2)})]
        )
        row = res["hosts"][0]["rows"][0]
        self.assertEqual((row["server_only"], row["status"]), (-1, "inconsistent"))
        self.assertFalse(res["hosts"][0]["reconciled"])

    def test_server_rows_the_host_no_longer_reports_are_server_only_and_still_reconciled(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "claude-code", 5, 50)), [report("a", "node-a", {"claude-code": counts(held_current=3)})]
        )
        row = res["hosts"][0]["rows"][0]
        self.assertEqual((row["server_only"], row["status"]), (2, "reconciled"))

    def test_an_agent_only_the_census_names_gets_a_row_with_no_local_sessions(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "claude-code", 1, 1), (ORG, "node-a", "a", "cursor", 4, 40)),
            [report("a", "node-a", {"claude-code": counts(held_current=1)})],
        )
        rows = {r["agent"]: r for r in res["hosts"][0]["rows"]}
        self.assertEqual(sorted(rows), ["claude-code", "cursor"])
        self.assertEqual((rows["cursor"]["local"], rows["cursor"]["server_only"], rows["cursor"]["status"]), (0, 4, "reconciled"))

    def test_census_rows_are_summed_over_origin_host(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "codex", 2, 20), (ORG, "node-a", "", "codex", 1, 5)),
            [report("a", "node-a", {"codex": counts(held_current=3)})],
        )
        row = res["hosts"][0]["rows"][0]
        self.assertEqual((row["sessions"], row["native_bytes"], row["status"]), (3, 25, "reconciled"))

    def test_census_origins_no_report_names_are_unreported_and_do_not_make_it_pending(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "codex", 1, 1), (ORG, "node-z", "laptop", "codex", 7, 70)),
            [report("a", "node-a", {"codex": counts(held_current=1)})],
        )
        self.assertEqual(
            res["unreported"], [{"origin_node": "node-z", "origin_hosts": ["laptop"], "agent": "codex", "sessions": 7, "native_bytes": 70}]
        )
        self.assertTrue(res["reconciled"])

    def test_a_host_with_no_census_rows_is_all_missing_and_pending(self):
        _, res = self.run_json(census(), [report("b", "node-b", {"qwen": counts(missing=2)})])
        row = res["hosts"][0]["rows"][0]
        self.assertEqual((row["sessions"], row["server_only"], row["status"]), (0, 0, "pending"))
        self.assertEqual(res["org_id"], "")

    def test_the_tenant_is_chosen_with_org_when_the_census_names_several(self):
        c = census((ORG, "node-a", "a", "codex", 1, 1), ("org-2", "node-a", "a", "codex", 9, 9))
        r = [report("a", "node-a", {"codex": counts(held_current=1)})]
        self.refused(c, r, "names 2 org_ids (org-1, org-2); choose one with --org")
        _, res = self.run_json(c, r, "--org", ORG)
        self.assertEqual((res["org_id"], res["hosts"][0]["rows"][0]["sessions"]), (ORG, 1))
        self.refused(c, r, "has no rows for org_id 'org-3'", "--org", "org-3")


class Output(Case):
    def test_the_json_object_carries_the_spec_members_and_markers(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "codex", 2, 20)),
            [report("a", "node-a", {"codex": counts(held_current=2)}, markers=(1, 2, 30))],
        )
        self.assertEqual(list(res), ["schema", "org_id", "server", "hosts", "unreported", "totals", "reconciled"])
        self.assertEqual(res["schema"], "ah.session-import-reconcile.v1")
        self.assertEqual(res["server"], SERVER)
        self.assertEqual(list(res["hosts"][0]), ["host", "origin_node", "rows", "totals", "markers", "reconciled"])
        self.assertEqual(res["hosts"][0]["markers"], {"retry": 1, "unconvertible": 2, "excluded": 30})
        self.assertEqual(res["totals"]["sessions"], 2)

    def test_hosts_are_ordered_by_name_and_totals_add_up(self):
        _, res = self.run_json(
            census((ORG, "node-a", "a", "codex", 2, 20), (ORG, "node-b", "b", "codex", 1, 10)),
            [report("b", "node-b", {"codex": counts(held_current=1)}), report("a", "node-a", {"codex": counts(held_current=1, missing=1)})],
        )
        self.assertEqual([h["host"] for h in res["hosts"]], ["a", "b"])
        self.assertEqual((res["totals"]["sessions"], res["totals"]["local"], res["totals"]["missing"]), (3, 3, 1))

    def test_the_table_names_each_row_each_host_verdict_and_the_overall_verdict(self):
        rc, out, err = self.run_main(
            census((ORG, "node-a", "a", "codex", 1, 1), (ORG, "node-z", "", "codex", 3, 3)),
            [report("a", "node-a", {"codex": counts(held_current=1, missing=1)}, markers=(0, 0, 4))],
        )
        self.assertEqual((rc, err), (0, ""))
        lines = out.splitlines()
        self.assertEqual(lines[1].split("\t"), list(sir.TABLE_COLUMNS))
        self.assertEqual(lines[2].split("\t"), ["a", "codex", "1", "1", "2", "1", "0", "0", "0", "1", "0", "pending"])
        self.assertIn("a\t(total)", out)
        self.assertIn("NOT reconciled", out)
        self.assertIn("a\tmarkers: retry 0, unconvertible 0, excluded 4", out)
        self.assertIn("unreported\tnode-z (-)\tcodex\t3\t3", out)
        self.assertEqual(lines[-1], "NOT RECONCILED")


class Refusals(Case):
    def ok_census(self):
        return census((ORG, "node-a", "a", "codex", 1, 1))

    def ok_report(self, **kw):
        return report(kw.get("host", "a"), kw.get("node", "node-a"), {"codex": counts(held_current=1)}, server=kw.get("server", SERVER))

    def test_a_wrong_census_schema_is_refused(self):
        c = self.ok_census()
        c["schema"] = "ah.server-import-census.v2"
        self.refused(c, [self.ok_report()], "schema is not ah.server-import-census.v1")

    def test_a_wrong_count_schema_is_refused(self):
        r = self.ok_report()
        r["schema"] = "ah.session-import-count.v0"
        self.refused(self.ok_census(), [r], "schema is not ah.session-import-count.v1")

    def test_a_census_total_that_is_not_the_sum_of_its_rows_is_refused(self):
        c = self.ok_census()
        c["total"]["sessions"] = 2
        self.refused(c, [self.ok_report()], "total sessions is not the sum of the rows")

    def test_a_local_that_is_not_the_sum_of_the_five_categories_is_refused(self):
        r = self.ok_report()
        r["agents"]["codex"]["local"] = 5   # the totals stay consistent, so the agent's own check is the one that fires
        self.refused(self.ok_census(), [r], "agents[codex]: 'local' is not the sum of the five categories")

    def test_totals_that_are_not_the_sum_of_the_agents_are_refused(self):
        r = self.ok_report()
        r["totals"] = counts(held_current=2)
        self.refused(self.ok_census(), [r], "totals: 'local' is not the sum of the agents' 'local'")

    def test_a_negative_or_boolean_or_missing_count_is_refused(self):
        for mutate, reason in (
            (lambda r: r["agents"]["codex"].update(missing=-1), "'missing' is negative"),
            (lambda r: r["markers"].update(retry=True), "'retry' is not an integer"),
            (lambda r: r["agents"]["codex"].pop("growing"), "has no 'growing'"),
        ):
            with self.subTest(reason=reason):
                r = copy.deepcopy(self.ok_report())
                mutate(r)
                self.refused(self.ok_census(), [r], reason)

    def test_an_empty_census_agent_is_refused(self):
        c = self.ok_census()
        c["rows"][0]["agent"] = ""
        self.refused(c, [self.ok_report()], "rows[0]: 'agent' is empty")

    def test_two_reports_for_one_host_or_one_origin_node_are_refused(self):
        self.refused(self.ok_census(), [self.ok_report(), self.ok_report(node="node-b")], "two reports for one host: a")
        self.refused(self.ok_census(), [self.ok_report(), self.ok_report(host="b")], "two reports for one origin_node: node-a")

    def test_reports_against_different_servers_are_refused(self):
        self.refused(
            self.ok_census(),
            [self.ok_report(), self.ok_report(host="b", node="node-b", server="http://other:1")],
            "name different servers",
        )

    def test_a_file_that_is_not_json_or_cannot_be_read_is_refused(self):
        self.refused(None, [self.ok_report()], "is not JSON", census_raw="{not json")
        out, err = io.StringIO(), io.StringIO()
        missing = os.path.join(self.tmp.name, "absent.json")
        rc = sir.main(["--census", missing, "--count", self.write(self.ok_report())], stdout=out, stderr=err)
        self.assertEqual((rc, out.getvalue()), (sir.EXIT_BAD_INPUT, ""))
        self.assertIn("absent.json: cannot be read", err.getvalue())


if __name__ == "__main__":
    unittest.main()
