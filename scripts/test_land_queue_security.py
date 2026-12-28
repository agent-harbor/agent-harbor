#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The landing queue's inputs and its push (specs/Agents-Branch-Gates.md, "The
landing queue's trust boundary"), item by item.

Every test runs against real git repositories in a temporary directory, with
the harness of scripts/test_land_queue.py (its recording gate stands in for
reprobuild's managed pre-push hook and carries its marker). No network, no
real queue, no credentials.

Each class is one audit item. Each test names the mutation of
scripts/land_queue.py (or of a hook) that makes it fail.

#492 (Review492Tests): only the reviewed sha lands; a review is a separate
step by someone else; registrations are not silently taken over.
  test_an_unreviewed_fast_forward_is_not_landed_until_it_is_reviewed
    - the ``require_review`` block removed from ``collect``.
  test_an_expired_review_lands_nothing
    - ``review_problem`` ignores ``review_expires``.
  test_a_review_by_the_session_or_its_registrant_or_too_long_is_refused
    - the separate-principal check or the ``REVIEW_TTL_MAX_SECONDS`` bound removed from ``review``.
  test_a_tip_waiting_for_review_is_told_once_and_shown_in_land_status
    - the waiting notice in ``collect``, or the ``waiting=`` lease line, removed.
  test_running_without_review_is_logged_and_shown
    - the ``review=off`` lease line removed.
  test_a_review_written_into_the_store_by_hand_is_checked_too
    - the 72 h or the reviewer checks removed from ``review_problem``.
  test_the_manager_never_reviews_its_session_s_branch_whoever_registered_it
    - ``manager`` left out of ``not_reviewers``; handles compared with case;
      the future-date or handle checks removed from ``review``.
  test_a_changed_registrant_drops_the_review
    - the registrant comparison removed from ``register``'s review drop.
  test_a_waiting_notice_not_delivered_is_sent_again
    - the waiting notice marked sent before ``_send`` delivered it.
  test_a_new_or_changed_manager_drops_the_review
    - ``existing.manager != manager`` removed from ``register``'s review drop.
  test_registering_another_session_s_branch_needs_a_recorded_takeover
    - the ``other and not takeover`` refusal removed from ``register``.
  test_register_keeps_a_landing_recorded_after_its_checkout_was_read
    - ``register`` reads the record before ``Store.write`` (outside the CAS).
  test_the_registrations_audit_changes_nothing_by_default
    - ``registrations`` calls ``store.refresh()`` (or writes anything) by default.
  test_expire_stale_expires_only_the_stale_and_records_who
    - ``--expire-stale`` takes every listed row, not only the stale ones.
  test_expire_rechecks_staleness_inside_the_store_write
    - ``expire_registrations`` ignores ``only``.

#492 (Transition492Tests): with --no-require-review a binding still guards.
  test_a_tip_off_the_binding_waits_in_the_transition
  test_an_expired_binding_still_guards_and_its_sha_still_lands
    - ``landing_problem`` ignores the binding when review is not required.
  test_a_binding_moved_to_another_sha_before_the_push_drops_the_candidate
    - the ``landing_problem`` check removed from the re-check before the push.
  test_the_bound_tip_and_an_unbound_tip_land_in_the_transition
    - (control) ``landing_problem`` applies the expiry or requires a binding
      when review is not required.
  test_register_in_the_transition_says_review_is_not_required
  test_register_with_review_required_says_nothing_lands
  test_register_without_a_readable_lease_is_mode_neutral
  test_status_in_the_transition_says_review_is_not_required
  test_status_with_review_required_says_nothing_lands
    - ``unbound_review_note`` ignores the lease's ``review=off`` (or its absence).
  test_registering_as_another_registrant_keeps_the_binding_as_a_guard
  test_close_then_register_keeps_the_binding_as_a_guard
  test_expire_stale_then_register_keeps_the_binding_as_a_guard
    - ``_clear_review`` does not keep the binding, or ``landing_problem``
      ignores ``kept_binding_sha``.
  test_a_kept_binding_that_is_not_a_full_sha_makes_the_record_invalid
    - ``kept_binding_*`` left out of ``Registration.problem``.
  test_an_expired_binding_says_still_guarding_and_the_health_line_says_bindings_guard
    - the status line or the REVIEW NOT REQUIRED line not following the lease.

#492 (Revoke492Tests): a review revoked after the merge or during a retry.
  test_a_review_revoked_after_the_merge_is_not_pushed
  test_a_review_revoked_during_a_lost_race_leaves_the_retry
    - the ``revoked`` check removed from both ``land`` and ``gate_push``.
  test_the_registrations_are_read_again_right_before_the_first_push
  test_the_registrations_are_read_again_before_a_push_is_retried
    - the ``revoked`` check removed from ``gate_push``, or made only before the
      first attempt.
  test_a_store_that_cannot_be_read_delays_the_push_and_keeps_the_batch
  test_a_store_that_stays_unreadable_ends_the_round_without_a_verdict
    - the push made anyway, or the error not caught, when the read fails.

#492 (MergeTree492Tests): a merge-tree without a verdict.
  test_a_merge_tree_failure_pauses_and_alerts_and_bounces_no_one
    - any non-zero merge-tree exit read as an unverified merge.
  test_run_refuses_a_git_without_attr_source
    - the ``git_version_problem`` check removed from ``run``.

#492 (Records492Tests): records of the wrong type.
  test_each_wrongly_typed_record_is_skipped_alerted_once_and_listed
    - ``Registration.problem`` not called by ``from_toml``.

#492 (Batch492Tests): the pushed tip is exactly the base plus the reviewed shas.
  test_a_merge_whose_tree_is_not_the_reviewed_merge_is_not_pushed
  test_a_merge_of_another_commit_than_the_reviewed_one_is_not_pushed
    - ``batch_problem`` returns None.
  test_an_unverified_merge_bounces_its_candidate_and_the_rest_land
    - an unverified batch pauses the queue (``on_queue_error``) instead of
      bouncing the one candidate.

#493 (Hook493Tests): the gate push runs only through the managed hook.
  test_a_hook_without_the_pinned_hash_refuses_the_push_and_alerts
    - ``managed_hook_problem`` ignores ``pinned_sha256``.
  test_a_replaced_or_redirected_hook_refuses_the_push (unmarked; core.hooksPath elsewhere)
    - the marker or the ``core.hooksPath`` check removed.
  test_a_hook_changed_without_a_pin_is_logged_and_counted
    - the ``landing_hook_changed_total`` count removed from ``gate_hook_problem``.
  test_the_pin_covers_every_file_the_dispatcher_runs
    - ``managed_hook_digest`` hashes pre-push alone.
  test_core_hooks_path_is_read_as_the_push_reads_it
    - ``managed_hook_problem`` reads core.hooksPath without the queue's environment.
  test_the_managed_hook_check_names_each_way_a_hook_can_be_wrong
    - any one check removed from ``managed_hook_problem``.

#502 (Store502Tests): nothing is reached through a symlink a store commit left.
  test_a_symlinked_store_directory_is_not_followed_by_the_refresh
    - the leading-symlink check removed from ``_clear_drafts_in_the_way``.
  test_a_bounce_is_never_written_through_a_symlinked_directory
    - the ``through_symlink`` check removed from ``publish_bounces``.
  test_a_record_is_not_read_through_a_symlink
    - the ``through_symlink`` check removed from ``Store.registration``.
  test_registrations_do_not_follow_a_symlinked_directory
    - ``registrations`` walks with ``followlinks=True`` (or ``rglob`` on Python < 3.13).
  test_a_malformed_record_is_skipped_and_alerted_and_the_rest_lands
    - ``collect`` calls ``registrations()`` without ``problems``.

#503 (Lease503Tests): a forged heartbeat neither keeps the lease nor crashes the queue.
  test_a_forged_heartbeat_is_stale_and_never_an_exception
    - ``float(heartbeat)`` back in ``acquire_lease``.
  test_an_unexpected_error_alerts_once_and_ends_the_process_for_its_unit
    - ``on_unexpected`` not called, or the alert sent on every restart.

#505 (Notice505Tests): what the queue types into a pane.
  test_a_branch_name_the_queue_would_type_is_plain
    - the ``_BRANCH_NAME`` check removed from ``branch_name_problem``.
  test_the_line_typed_into_a_pane_has_no_control_or_bidi_characters
    - ``_typed`` returns its argument.

#506 (Protected506Tests): protected branches keep the hooks' whole-workspace lint.
  test_a_protected_branch_cannot_be_registered
    - the PROTECTED_BRANCHES refusal removed from ``branch_name_problem``.
  test_protected_names_are_compared_without_case
    - ``branch_name_problem`` or the hooks' ``gated`` compare with case.
  test_a_forged_registration_of_a_protected_branch_lifts_no_lint_and_lands_nothing
    - push_scope.``gated`` back to ``agents`` only (or no ``release/`` prefix);
      the name re-check removed from ``collect``.

#507 (Mode507Tests): a store once in queue mode fails closed.
  test_a_deleted_or_broken_setting_stays_queue
    - ``Store.mode`` returns ``direct`` without ``_was_ever_queue``.
  test_a_literal_string_setting_counts_as_queue_mode
    - ``_was_ever_queue`` matches only ``"queue"``.
  test_a_shallow_store_without_a_setting_is_queue (Shallow507Tests)
    - ``_was_ever_queue`` trusts a shallow history.

#508 (Submodule508Tests): a new submodule is fetched only from an allowed URL.
  test_a_new_submodule_from_an_unlisted_url_bounces_and_is_not_fetched
    - the ``_submodule_url_problem`` call removed from ``merge_batch``.
  test_a_submodule_name_with_a_space_does_not_skip_the_check
  test_a_gitlink_no_gitmodules_entry_names_bounces
    - a path no single ``.gitmodules`` entry names is let through.
  test_a_submodule_name_with_a_space_and_an_allowed_url_lands
    - ``--get-regexp`` read without ``-z`` (split at the name's space).
  test_a_new_submodule_from_an_allowed_url_lands (control)

The 2026-12-12 cdef landing (RegisterUnboundTests): register refuses an unbound remote tip.
  test_registering_a_pushed_unbound_branch_is_refused_and_writes_nothing
  test_the_cdef_case_lands_nothing_unless_registered_unbound_which_is_recorded
    - the ``unbound_tip_problem`` refusal removed from ``register``.
  test_a_remote_tip_past_the_binding_is_refused_naming_both
    - ``unbound_tip_problem`` accepts any tip once a binding exists.
  test_bind_then_register_keeps_the_binding_and_lands_exactly_that_sha
    - ``review`` refuses an unregistered branch; ``register`` drops a pending
      binding; ``collect`` lands a non-active record.
  test_a_binding_by_the_new_session_manager_or_registrant_is_refused
    - the separation check removed from ``register``.
  test_close_and_expire_end_a_pending_record
    - ``expire_registrations`` skips pending records.
  test_a_pending_record_round_trips_and_an_unknown_state_is_invalid
    - the ``REGISTRATION_STATES`` check removed from ``Registration.problem``.
  test_close_self_review_and_register_unbound_does_not_lift_the_guard
  test_a_non_active_record_s_own_principals_may_not_review_it
    - ``review`` skips the separation check on a non-active record.
  test_a_review_of_an_ended_registration_keeps_the_replaced_binding_as_a_guard
    - ``review`` overwrites a non-active record's binding without keeping it.
  test_register_drops_a_binding_by_its_own_principal_even_when_unbound_is_allowed
    - ``register`` keeps a failing review with --allow-unbound.
  test_re_registering_as_the_reviewer_keeps_the_guard
  test_re_registering_with_the_reviewer_as_manager_keeps_the_guard
    - ``register`` drops a failing review instead of keeping it as a guard.
  test_a_self_bound_registration_by_an_old_copy_is_enforced_like_an_unbound_one
    - ``landing_problem`` enforces only records with no binding at all.
  test_a_guard_by_another_reviewer_lands_its_sha_under_enforcement (control)
  test_the_queue_enforces_unbound_registrations_written_since_the_cutoff
  test_without_the_option_nothing_is_enforced_and_with_all_everything_is
  test_a_registration_made_unbound_lands_only_its_recorded_tip
    - ``Registration.unbound_enforced`` always False (no queue-side check).
"""

from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import io
import json
import os
import subprocess
import sys
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts import land_queue as lq  # noqa: E402
from scripts import test_land_queue as base  # noqa: E402

ALERT = "ops-host:ops@mgr"


class SecurityHarness(base.QueueTests):
    """The queue harness of test_land_queue.py; only this module's own tests run (``load_tests``)."""

    def store_bytes(self, path: Path) -> dict[str, str]:
        """Every file under ``path`` (its .git included) and its hash: byte-identity of a store checkout."""

        return {
            str(p.relative_to(path)): hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else "dir"
            for p in sorted(path.rglob("*")) if not p.is_symlink()
        }

    def store_commit(self, writer: Path, files: dict[str, str | None], message: str) -> None:
        self.write_commit(writer, files, message)
        self.run_git(writer, "push", "-q", "origin", "HEAD:latest")

    def assertNothingPushed(self, q: lq.Queue, code: str) -> None:
        self.assertEqual(self.agents(), self.base, "nothing landed")
        self.assertEqual(self.gate_log(), [], "no gate ran")
        self.assertEqual(q.state["queue_error"]["codes"], [code])
        self.assertTrue(q.state["queue_error"]["alerted"], "the operator is alerted")


# The harness's own tests belong to test_land_queue.py; a runner that does not
# read ``load_tests`` (pytest) must not collect them again in every class here.
for _name in [n for n in vars(base.QueueTests) if n.startswith("test_")]:
    setattr(SecurityHarness, _name, None)


class Review492Tests(SecurityHarness):
    """#492: only the reviewed sha lands; a review is another principal's; no silent takeover."""

    def test_an_unreviewed_fast_forward_is_not_landed_until_it_is_reviewed(self) -> None:
        s = self.session("feat")
        self.push(s, ("a.rs", "fn a\n"))
        unreviewed = self.push(s, ("b.rs", "fn b\n"), reviewed=False)
        q = self.make_queue()
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base, "neither the unreviewed tip nor its reviewed ancestor lands")
        self.assertIsNone(self.bounce("feat", unreviewed), "it waits; it is not bounced")
        self.assertEqual(self.gate_log(), [], "no gate runs an unreviewed tip")
        self.assertEqual(q.metrics["landing_unreviewed_total"], 1)
        self.review("feat", unreviewed)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [unreviewed])

    def test_an_expired_review_lands_nothing(self) -> None:
        s = self.session("feat")
        sha = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        lq.review(self.manager_store, "feat", sha, "host-boss:reviewer", "reviewer@test", now=time.time() - 7200, ttl=3600)
        q = self.make_queue()
        q.step()
        self.assertEqual(self.agents(), self.base)
        self.review("feat", sha)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha], "a fresh review of the same sha lands it (control)")

    def test_a_review_by_the_session_or_its_registrant_or_too_long_is_refused(self) -> None:
        store = self.manager_store
        lq.register(store, "feat", "host-a:a@mgr", "zahary@host-a", manager="host-boss:boss", allow_unbound=True)
        with self.assertRaisesRegex(lq.LandQueueError, "someone other than"):
            lq.review(store, "feat", "a" * 40, "host-a:a@mgr", "zahary@host-a")  # its own session
        with self.assertRaisesRegex(lq.LandQueueError, "Another manager, or landing-mgr"):
            lq.review(store, "feat", "a" * 40, "host-boss:boss", "zahary@host-a")  # its registrant, the manager
        with self.assertRaisesRegex(lq.LandQueueError, "at most 72 h"):
            lq.review(store, "feat", "a" * 40, "host-boss:reviewer", "boss@host-b", ttl=73 * 3600)
        with self.assertRaisesRegex(lq.LandQueueError, "full 40-character"):
            lq.review(store, "feat", "abc", "host-boss:reviewer", "boss@host-b")
        # The honest path: every session on a host is the same $USER@host, so
        # the recorder may be; the reviewer's handle is what differs (#492, M3).
        reg = lq.review(store, "feat", "a" * 40, "host-boss:reviewer", "zahary@host-a")
        self.assertEqual((reg.reviewed_sha, reg.reviewed_by, reg.review_recorded_by),
                         ("a" * 40, "host-boss:reviewer", "zahary@host-a"))
        parsed = lq.build_parser().parse_args(["register", "--branch", "b", "--session", "s"])
        self.assertFalse(hasattr(parsed, "reviewed_sha"), "register cannot bind a review in the same command")

    def test_a_tip_waiting_for_review_is_told_once_and_shown_in_land_status(self) -> None:
        s = self.session("feat")
        sha = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        q = self.make_queue(use_lease=True, remote_notify=None)
        q.step()
        q.step()
        told = [m for m in self.sent("host-feat:feat@mgr") if "waits for a review" in m]
        self.assertEqual(len(told), 1, "once per tip")
        self.assertIn(f"review --branch feat --sha {sha}", told[0])
        health = "\n".join(lq.queue_health(self.manager_store, time.time()))
        self.assertIn(f"waiting for a review: feat @ {sha[:12]}", health)
        self.review("feat", sha)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_running_without_review_is_logged_and_shown(self) -> None:
        q = self.make_queue(use_lease=True, require_review=False)
        logged: list[str] = []
        q.log = logged.append
        q.run(once=True)
        self.assertTrue(any("--no-require-review" in line for line in logged), logged)
        q.lease_sha, q.lease_renewed_at = None, float("-inf")
        q.acquire_lease()
        self.assertIn("REVIEW NOT REQUIRED", "\n".join(lq.queue_health(self.manager_store, time.time())))

    def test_a_review_written_into_the_store_by_hand_is_checked_too(self) -> None:
        """What ``review`` refuses, a hand-written record cannot slip past (#492, M2)."""

        future = lq._parse_iso("2099-01-01T00:00:00Z")
        for name, fields in (("long", {"review_expires": lq._iso(time.time() + 100 * 3600)}),
                             ("self", {"reviewed_by": "host-long:long@mgr"}),
                             ("registrant", {"reviewed_by": "host-boss:boss"}),
                             ("registrant, other case", {"reviewed_by": " HOST-BOSS:Boss "}),
                             ("future", {"reviewed_at": "2099-01-01T00:00:00Z", "review_expires": lq._iso(future + 3600)})):
            with self.subTest(name):
                self.setUp()
                s = self.session("long")
                sha = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
                lq.register(self.manager_store, "long", "host-long:long@mgr", "t", manager="host-boss:boss", allow_unbound=True)
                record = self.manager_store.registration("long")
                record.reviewed_sha, record.reviewed_by = sha, "host-other:reviewer"
                record.reviewed_at, record.review_expires = lq._iso(time.time()), lq._iso(time.time() + 3600)
                for key, value in fields.items():
                    setattr(record, key, value)
                self.manager_store.put_registration(record, "a review written by hand")
                q = self.make_queue()
                q.step()
                self.assertEqual(self.agents(), self.base, name)

    def test_the_manager_never_reviews_its_session_s_branch_whoever_registered_it(self) -> None:
        store = self.manager_store
        lq.register(store, "feat", "host-a:a@mgr", "t", manager="host-boss:boss", registered_as="host-launch:launcher", allow_unbound=True)
        for reviewer in ("host-boss:boss", "HOST-BOSS:BOSS", "host-launch:launcher", "Host-A:A@mgr"):
            with self.subTest(reviewer):
                with self.assertRaisesRegex(lq.LandQueueError, "someone other than"):
                    lq.review(store, "feat", "a" * 40, reviewer, "t")
        lq.review(store, "feat", "a" * 40, "host-other:landing-mgr", "t")  # control
        with self.assertRaisesRegex(lq.LandQueueError, "dated now"):
            lq.review(store, "feat", "a" * 40, "host-other:landing-mgr", "t", now=lq._parse_iso("2099-01-01T00:00:00Z"))
        for bad in ("a b", "x" * 129, "h;rm"):
            with self.subTest(bad):
                with self.assertRaisesRegex(lq.LandQueueError, "not a handle"):
                    lq.review(store, "feat", "a" * 40, bad, "t")
                with self.assertRaisesRegex(lq.LandQueueError, "not a handle"):
                    lq.register(store, "other", bad, "t", allow_unbound=True)

    def test_a_changed_registrant_drops_the_review(self) -> None:
        store = self.manager_store
        lq.register(store, "feat", "host-a:a@mgr", "t", registered_as="host-launch:launcher", allow_unbound=True)
        lq.review(store, "feat", "a" * 40, "host-other:landing-mgr", "t")
        kept = lq.register(store, "feat", "host-a:a@mgr", "t", registered_as="host-launch:launcher", allow_unbound=True)
        self.assertEqual(kept.reviewed_sha, "a" * 40, "the same registrant again keeps it (control)")
        moved = lq.register(store, "feat", "host-a:a@mgr", "t", registered_as="host-other:landing-mgr", allow_unbound=True)
        self.assertIsNone(moved.reviewed_sha, "the reviewer cannot become the registrant and keep the review")

    def test_a_waiting_notice_not_delivered_is_sent_again(self) -> None:
        s = self.session("feat")
        self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        (self.control / "refuse").write_text("host-feat:feat@mgr")
        q = self.make_queue(remote_notify=None)
        q.step()
        (self.control / "refuse").unlink()
        q.step()
        q.step()
        told = [m for m in self.sent("host-feat:feat@mgr") if "waits for a review" in m]
        self.assertEqual(len(told), 2, "the refused one, then the delivered one, then no more")

    def test_a_new_or_changed_manager_drops_the_review(self) -> None:
        store = self.manager_store
        lq.register(store, "feat", "host-a:a@mgr", "alice@host-a", allow_unbound=True)
        lq.review(store, "feat", "a" * 40, "host-boss:reviewer", "boss@host-b")
        kept = lq.register(store, "feat", "host-a:a@mgr", "alice@host-a", allow_unbound=True)
        self.assertEqual(kept.reviewed_sha, "a" * 40, "the same session and manager again keep the review (control)")
        added = lq.register(store, "feat", "host-a:a@mgr", "alice@host-a", manager="host-c:c", allow_unbound=True)
        self.assertIsNone(added.reviewed_sha, "adding a manager drops the review")
        # With the registrant named, a manager change alone still drops it.
        lq.register(store, "pinned", "host-p:p@mgr", "t", registered_as="host-launch:launcher", allow_unbound=True)
        lq.review(store, "pinned", "b" * 40, "host-other:landing-mgr", "t")
        changed = lq.register(store, "pinned", "host-p:p@mgr", "t", manager="host-c:c", registered_as="host-launch:launcher", allow_unbound=True)
        self.assertIsNone(changed.reviewed_sha, "a manager added under the same registrant drops the review")

    def test_registering_another_session_s_branch_needs_a_recorded_takeover(self) -> None:
        store = self.manager_store
        lq.register(store, "feat", "host-a:a@mgr", "alice@host-a", manager="host-boss:boss", allow_unbound=True)
        lq.review(store, "feat", "a" * 40, "host-boss:reviewer", "boss@host-b")
        with self.assertRaisesRegex(lq.LandQueueError, "would take it over"):
            lq.register(store, "feat", "host-b:b@mgr", "mallory@host-b", allow_unbound=True)
        with self.assertRaisesRegex(lq.LandQueueError, "would take it over"):
            lq.register(store, "feat", "host-a:a@mgr", "mallory@host-b", manager="host-b:mallory", allow_unbound=True)
        store.refresh()
        kept = store.registration("feat")
        self.assertEqual((kept.session, kept.manager, kept.registered_by), ("host-a:a@mgr", "host-boss:boss", "alice@host-a"))
        self.assertEqual(kept.reviewed_sha, "a" * 40)
        taken = lq.register(store, "feat", "host-b:b@mgr", "mallory@host-b", takeover=True, allow_unbound=True)
        self.assertEqual(taken.session, "host-b:b@mgr")
        self.assertEqual((taken.taken_over_from, taken.taken_over_by), ("host-a:a@mgr (manager host-boss:boss)", "mallory@host-b"))
        self.assertTrue(taken.taken_over_at)
        self.assertIsNone(taken.reviewed_sha, "a takeover does not inherit the previous session's review")

    def test_register_keeps_a_landing_recorded_after_its_checkout_was_read(self) -> None:
        lq.register(self.manager_store, "feat", "host-a:a@mgr", "alice", allow_unbound=True)
        other = lq.Store(self.clone(self.records, "other-store", "latest"))
        reg = other.registration("feat")
        reg.last_landed_snapshot, reg.last_landed_merge, reg.last_landed_at = "b" * 40, "c" * 40, "2026-12-11T00:00:00Z"
        other.put_registration(reg, "landing: landed")
        # The manager's checkout predates that landing; a re-registration must not revert it.
        lq.register(self.manager_store, "feat", "host-a:a@mgr", "alice", allow_unbound=True)
        lq.close(self.manager_store, "feat")
        other.refresh()
        self.assertEqual(other.registration("feat").last_landed_snapshot, "b" * 40)
        self.assertEqual(other.registration("feat").state, "closed")

    def audit(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-I", str(ROOT / "scripts" / "land_queue.py"), "registrations",
             "--store", str(self.manager_store.path), *args],
            capture_output=True, text=True, timeout=120, env={**os.environ, "USER": "auditor"},
        )

    def registrations_of_each_kind(self, state_dir: Path) -> None:
        now = time.time()
        store = self.manager_store
        for name in ("fresh", "moved", "unreviewed", "lapsed", "closed"):
            lq.register(store, name, f"h:{name}", "t", now=now, allow_unbound=True)
        lq.review(store, "fresh", "1" * 40, "r", "reviewer", now=now)
        lq.review(store, "moved", "2" * 40, "r", "reviewer", now=now)
        lq.review(store, "lapsed", "4" * 40, "r", "reviewer", now=now - 2 * 86400)
        lq.close(store, "closed")
        state_dir.mkdir()
        (state_dir / "state.json").write_text(json.dumps(
            {"tips": {"fresh": {"sha": "1" * 40}, "moved": {"sha": "9" * 40}}, "seen": {}}))

    def test_the_registrations_audit_changes_nothing_by_default(self) -> None:
        state = self.tmp / "queue-state"
        self.registrations_of_each_kind(state)
        before = self.store_bytes(self.manager_store.path)
        remote_before = self.out(self.records, "rev-parse", "latest")
        listed = self.audit("--state-dir", str(state), "--json")
        self.assertEqual(listed.returncode, 0, listed.stderr)
        rows = {row["branch"]: row for row in json.loads(listed.stdout)}
        self.assertEqual(set(rows), {"fresh", "moved", "unreviewed", "lapsed"}, "active registrations only")
        self.assertEqual(rows["fresh"]["stale"], [])
        self.assertEqual(rows["moved"]["stale"], ["tip-moved"])
        self.assertEqual(rows["unreviewed"]["stale"], ["no-reviewed-sha"])
        self.assertEqual(rows["lapsed"]["stale"], ["expired"])
        self.assertEqual((rows["moved"]["tip"], rows["moved"]["tip_source"]), ("9" * 40, "queue state"))
        human = self.audit("--state-dir", str(state), "--stale")
        self.assertEqual(human.returncode, 0, human.stderr)
        self.assertNotIn("fresh:", human.stdout)
        self.assertIn("STALE: tip-moved", human.stdout)
        refused = self.audit("--state-dir", str(state), "--expire-stale")
        self.assertEqual(refused.returncode, 2, "--expire-stale without --yes expires nothing")
        self.assertEqual(self.store_bytes(self.manager_store.path), before, "the store checkout is byte-identical")
        self.assertEqual(self.out(self.records, "rev-parse", "latest"), remote_before, "nothing was published")

    def test_expire_stale_expires_only_the_stale_and_records_who(self) -> None:
        state = self.tmp / "queue-state"
        self.registrations_of_each_kind(state)
        expired = self.audit("--state-dir", str(state), "--expire-stale", "--yes")
        self.assertEqual(expired.returncode, 0, expired.stderr)
        self.manager_store.refresh()
        states = {r.branch: r for r in self.manager_store.registrations()}
        self.assertEqual({b: r.state for b, r in states.items()},
                         {"fresh": "active", "moved": "expired", "unreviewed": "expired", "lapsed": "expired",
                          "closed": "closed"})
        self.assertTrue(states["moved"].expired_by.startswith("auditor@"))
        self.assertTrue(states["moved"].expired_at)
        self.assertIn("expired agent-harbor moved (by auditor@", expired.stderr)
        named = self.audit("--expire", "fresh")
        self.assertEqual(named.returncode, 0, named.stderr)
        self.manager_store.refresh()
        self.assertEqual(self.manager_store.registration("fresh").state, "expired")


    def test_expire_rechecks_staleness_inside_the_store_write(self) -> None:
        """A review recorded between the listing and the expiry keeps its registration."""

        store = self.manager_store
        for name in ("reviewed", "unreviewed"):
            lq.register(store, name, f"h:{name}", "t", allow_unbound=True)
        lq.review(store, "reviewed", "1" * 40, "r", "reviewer")
        expired = lq.expire_registrations(store, ["reviewed", "unreviewed"], "auditor@x", time.time(),
                                          only=lambda reg: not reg.reviewed_sha)
        self.assertEqual(expired, ["unreviewed"])
        store.refresh()
        self.assertEqual(store.registration("reviewed").state, "active")


class Transition492Tests(SecurityHarness):
    """#492 in the transition (``--no-require-review``): a binding still guards; an unbound tip lands."""

    def queue(self, **overrides) -> lq.Queue:
        return self.make_queue(require_review=False, remote_notify=None, **overrides)

    def cli(self, *argv: str) -> str:
        out = io.StringIO()
        if argv[0] == "register":  # the tip from the temporary origin, never this checkout's remote
            argv = (*argv, "--checkout", str(self.origin), "--remote", str(self.origin))
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(lq.main([*argv, "--store", str(self.manager_store.path)]), 0)
        return out.getvalue()

    def test_a_tip_off_the_binding_waits_in_the_transition(self) -> None:
        s = self.session("feat")
        self.push(s, ("a.rs", "fn a\n"))  # bound
        rework = self.push(s, ("b.rs", "fn b\n"), reviewed=False)
        q = self.queue()
        self.assertFalse(q.step())
        q.step()
        self.assertEqual(self.agents(), self.base, "neither the tip nor the bound ancestor lands")
        self.assertIsNone(self.bounce("feat", rework), "it waits; it is not bounced")
        self.assertEqual(self.gate_log(), [])
        self.assertEqual(q.state["waiting_for_review"], {"feat": rework})
        told = [m for m in self.sent("host-feat:feat@mgr") if "waits for a review" in m]
        self.assertEqual(len(told), 1, "once per tip")
        self.review("feat", rework)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [rework])

    def test_the_bound_tip_and_an_unbound_tip_land_in_the_transition(self) -> None:
        bound = self.push(self.session("bound"), ("a.rs", "fn a\n"))
        free = self.push(self.session("free"), ("b.rs", "fn b\n"), reviewed=False)
        q = self.queue(use_lease=True)
        self.assertTrue(q.step())
        self.assertEqual(sorted(self.landed_snapshots(self.base)), sorted([bound, free]))
        self.assertEqual(q.state["waiting_for_review"], {})

    # -- a re-registration keeps the binding as a guard -------------------------

    REVIEWER = "host-boss:reviewer"

    def kept_guard(self, reregister) -> None:
        """Binds X, re-registers through ``reregister``: X still lands, a later Y waits until a review of Y."""

        s = self.session("feat")
        bound = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        q = self.queue(use_lease=True)
        self.assertTrue(q.acquire_lease())
        printed = reregister(bound)
        self.assertIn(f"kept binding {bound} by {self.REVIEWER}: only it lands until a new review", printed)
        self.manager_store.refresh()
        reg = self.manager_store.registration("feat")
        self.assertEqual((reg.reviewed_sha, reg.kept_binding_sha, reg.kept_binding_by), (None, bound, self.REVIEWER))
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [bound], "the kept binding's sha lands")
        self.run_git(s, "pull", "-q", "--no-rebase", "--no-edit", "origin", "agents")  # R2: on top of the landing
        later =self.push(s, ("b.rs", "fn b\n"), reviewed=False)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [bound], "another tip waits")
        self.assertEqual(q.state["waiting_for_review"], {"feat": later})
        self.assertIsNone(self.bounce("feat", later))
        self.assertIn("kept binding", self.cli("registrations"))
        self.review("feat", later)
        self.manager_store.refresh()
        self.assertIsNone(self.manager_store.registration("feat").kept_binding_sha, "a new review clears the guard")
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [bound, later])

    def test_registering_as_another_registrant_keeps_the_binding_as_a_guard(self) -> None:
        def reregister(bound: str) -> str:
            self.review("feat", bound)
            return self.cli("register", "--branch", "feat", "--session", "host-feat:feat@mgr",
                            "--as", "host-x:other", "--unverified")

        self.kept_guard(reregister)

    def test_close_then_register_keeps_the_binding_as_a_guard(self) -> None:
        def reregister(bound: str) -> str:
            self.review("feat", bound)
            self.cli("close", "--branch", "feat")
            return self.cli("register", "--branch", "feat", "--session", "host-feat:feat@mgr", "--unverified")

        self.kept_guard(reregister)

    def test_expire_stale_then_register_keeps_the_binding_as_a_guard(self) -> None:
        def reregister(bound: str) -> str:
            lq.review(self.manager_store, "feat", bound, self.REVIEWER, "reviewer@test", now=time.time() - 7200, ttl=3600)
            self.cli("registrations", "--expire-stale", "--yes")
            self.manager_store.refresh()
            self.assertEqual(self.manager_store.registration("feat").state, "expired")
            return self.cli("register", "--branch", "feat", "--session", "host-feat:feat@mgr", "--unverified")

        self.kept_guard(reregister)

    def test_a_kept_binding_that_is_not_a_full_sha_makes_the_record_invalid(self) -> None:
        reg = lq.Registration(repo="r", branch="feat", session="host-feat:feat@mgr", kept_binding_sha="abc")
        self.assertIn("kept_binding_sha", reg.problem())
        reg = lq.Registration(repo="r", branch="feat", session="host-feat:feat@mgr", kept_binding_at="soon")
        self.assertIn("kept_binding_at", reg.problem())

    def test_an_expired_binding_says_still_guarding_and_the_health_line_says_bindings_guard(self) -> None:
        s = self.session("feat")
        bound = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        lq.review(self.manager_store, "feat", bound, self.REVIEWER, "reviewer@test", now=time.time() - 7200, ttl=3600)
        self.lease(require_review=False)
        self.assertIn(", expired, still guarding", self.cli("status", "--branch", "feat"))
        health = self.cli("status")
        self.assertIn("unbound registered tips land without a review; a binding still guards", health)
        self.assertNotIn("lands unreviewed tips", health)
        # The same instance, now requiring reviews, renews its lease without review=off.
        q = self.make_queue("required", use_lease=True)
        lease = self.out(self.records, "rev-parse", f"refs/landing/{self.manager_store.repo}/lease")
        self.run_git(self.records, "update-ref", "-d", f"refs/landing/{self.manager_store.repo}/lease", lease)
        self.assertTrue(q.acquire_lease())
        self.assertIn(", EXPIRED", self.cli("status", "--branch", "feat"))

    # -- what register and status tell an unbound branch, by the lease's mode --

    TRANSITION = f"review not required until {lq.TRANSITION_ENDS}; a binding, if made, restricts landing to its sha"
    REQUIRED = "nothing lands until a reviewer binds a sha (`land_queue.py review`)"
    NEUTRAL = ("no review bound: lands only once a reviewer binds a sha (`land_queue.py review`) "
               "while the queue requires reviews (land-status shows the mode)")

    def lease(self, require_review: bool) -> None:
        q = self.make_queue(f"lease-{require_review}", use_lease=True, require_review=require_review)
        self.assertTrue(q.acquire_lease())

    def register_line(self) -> str:
        return self.cli("register", "--branch", "other", "--session", "host-o:o@mgr", "--unverified",
                        "--allow-unbound").strip()

    def status_line(self) -> str:
        self.register_line()
        lines = self.cli("status", "--branch", "other").splitlines()
        return next(line for line in lines if line.startswith("  review:"))

    def test_register_in_the_transition_says_review_is_not_required(self) -> None:
        self.lease(require_review=False)
        self.assertTrue(self.register_line().endswith("; " + self.TRANSITION), self.register_line())
        self.assertIn("2027-01-08", self.TRANSITION)

    def test_register_with_review_required_says_nothing_lands(self) -> None:
        self.lease(require_review=True)
        self.assertTrue(self.register_line().endswith("; " + self.REQUIRED), self.register_line())

    def test_register_without_a_readable_lease_is_mode_neutral(self) -> None:
        self.assertTrue(self.register_line().endswith("; " + self.NEUTRAL), self.register_line())

    def test_status_in_the_transition_says_review_is_not_required(self) -> None:
        self.lease(require_review=False)
        self.assertEqual(self.status_line(), "  review: none; " + self.TRANSITION)

    def test_status_with_review_required_says_nothing_lands(self) -> None:
        self.lease(require_review=True)
        self.assertEqual(self.status_line(), "  review: none; " + self.REQUIRED)

    def test_an_expired_binding_still_guards_and_its_sha_still_lands(self) -> None:
        s = self.session("feat")
        bound = self.push(s, ("a.rs", "fn a\n"), reviewed=False)
        lq.review(self.manager_store, "feat", bound, "host-boss:reviewer", "reviewer@test", now=time.time() - 7200, ttl=3600)
        q = self.queue()
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [bound], "the bound sha lands after its review expired")
        later = self.push(s, ("b.rs", "fn b\n"), reviewed=False)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [bound], "another tip waits")
        self.assertEqual(q.state["waiting_for_review"], {"feat": later})
        self.assertIsNone(self.bounce("feat", later))

    def test_a_binding_moved_to_another_sha_before_the_push_drops_the_candidate(self) -> None:
        keep = self.push(self.session("keep"), ("keep.rs", "fn keep\n"))
        gone = self.push(self.session("gone"), ("gone.rs", "fn gone\n"))
        original = lq.Queue.merge_batch

        def merge_batch(queue: lq.Queue, base_: str, candidates):
            result = original(queue, base_, candidates)
            if any(c.branch == "gone" for c in candidates):
                lq.review(self.manager_store, "gone", "a" * 40, "host-boss:reviewer", "reviewer@test")
            return result

        q = self.queue()
        with mock.patch.object(lq.Queue, "merge_batch", merge_batch):
            q.step()
        self.assertEqual(self.landed_snapshots(self.base), [keep], "the other candidate lands without it")
        self.assertNotIn(gone, self.landed_snapshots(self.base))
        self.assertIsNone(self.bounce("gone", gone), "it waits for a review of its tip")
        self.assertNotIn("queue_error", q.state)


class Batch492Tests(SecurityHarness):
    """#492: what is pushed is exactly the base plus the reviewed shas, whatever the checkout did."""

    def tampered(self, rewrite) -> lq.Queue:
        q = self.make_queue(alert=ALERT)
        original = lq.Queue.merge_batch

        def merge_batch(queue: lq.Queue, base_: str, candidates):
            merged, bounces = original(queue, base_, candidates)
            if merged:
                merged[-1] = lq.Merged(merged[-1].candidate, rewrite(queue, base_, merged[-1]))
            return merged, bounces

        patcher = mock.patch.object(lq.Queue, "merge_batch", merge_batch)
        patcher.start()
        self.addCleanup(patcher.stop)
        return q

    def test_a_merge_whose_tree_is_not_the_reviewed_merge_is_not_pushed(self) -> None:
        self.push(self.session("one"), ("one.rs", "fn one\n"))

        def extra_file(queue: lq.Queue, base_: str, m: lq.Merged) -> str:
            (queue.c.checkout / "smuggled.rs").write_text("unreviewed\n")
            queue._git("add", "smuggled.rs")
            queue._git("commit", "-q", "--amend", "--no-edit", "--no-verify")
            return queue._out("rev-parse", "HEAD")

        q = self.tampered(extra_file)
        q.step()
        self.assertUnverified(q, "one", "is not the merge of")

    def test_a_merge_of_another_commit_than_the_reviewed_one_is_not_pushed(self) -> None:
        s = self.session("one")
        self.push(s, ("one.rs", "fn one\n"))
        other = self.write_commit(s, {"two.rs": "fn two\n"}, "unreviewed")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/one-wip")

        def other_parent(queue: lq.Queue, base_: str, m: lq.Merged) -> str:
            queue._git("fetch", "-q", "origin", "one-wip")
            tree = queue._out("rev-parse", f"{m.merge}^{{tree}}")
            return queue._git("commit-tree", tree, "-p", base_, "-p", other, "-m", "merge").stdout.strip()

        q = self.tampered(other_parent)
        q.step()
        self.assertUnverified(q, "one", "has parents")

    def assertUnverified(self, q: lq.Queue, branch: str, why: str) -> None:
        self.assertEqual(self.agents(), self.base, "nothing is pushed")
        self.manager_store.refresh()
        record = self.bounce(branch, self.out(self.origin, "rev-parse", f"refs/heads/{branch}"))
        self.assertEqual(record["reason"], lq.UNVERIFIED_MERGE, record)
        self.assertIn(why, record["detail"])
        self.assertNotIn("queue_error", q.state, "the queue does not pause for one candidate's merge")

    def test_an_unverified_merge_bounces_its_candidate_and_the_rest_land(self) -> None:
        first = self.push(self.session("first"), ("first.rs", "fn first\n"))
        self.push(self.session("second"), ("second.rs", "fn second\n"))
        calls = []

        def extra_file(queue: lq.Queue, base_: str, m: lq.Merged) -> str:
            if m.candidate.branch != "second" or calls:
                return m.merge
            calls.append(m)
            (queue.c.checkout / "smuggled.rs").write_text("unreviewed\n")
            queue._git("add", "smuggled.rs")
            queue._git("commit", "-q", "--amend", "--no-edit", "--no-verify")
            return queue._out("rev-parse", "HEAD")

        q = self.tampered(extra_file)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [first], "the other candidate lands without it")
        self.assertUnverifiedOnly(q, "second")

    def assertUnverifiedOnly(self, q: lq.Queue, branch: str) -> None:
        self.manager_store.refresh()
        record = self.bounce(branch, self.out(self.origin, "rev-parse", f"refs/heads/{branch}"))
        self.assertEqual(record["reason"], lq.UNVERIFIED_MERGE, record)
        self.assertNotIn("queue_error", q.state)


class Revoke492Tests(SecurityHarness):
    """#492: a review revoked after the merge, or during a retry, is honoured before the push."""

    def revoke(self, branch: str) -> None:
        lq.register(self.manager_store, branch, f"host-{branch}:{branch}@mgr", "t", manager="host-new:mgr", allow_unbound=True)  # drops the review

    def test_a_review_revoked_after_the_merge_is_not_pushed(self) -> None:
        keep = self.push(self.session("keep"), ("keep.rs", "fn keep\n"))
        self.push(self.session("gone"), ("gone.rs", "fn gone\n"))
        original = lq.Queue.merge_batch

        def merge_batch(queue: lq.Queue, base_: str, candidates):
            result = original(queue, base_, candidates)
            if any(c.branch == "gone" for c in candidates):
                self.revoke("gone")
            return result

        q = self.make_queue()
        with mock.patch.object(lq.Queue, "merge_batch", merge_batch):
            q.step()
        self.assertEqual(self.landed_snapshots(self.base), [keep], "the other candidate lands, merged again without it")
        self.assertNotIn("queue_error", q.state)

    def test_a_review_revoked_during_a_lost_race_leaves_the_retry(self) -> None:
        gone = self.push(self.session("gone"), ("gone.rs", "fn gone\n"))
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"x.rs": "fn x\n"}, "interloper")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        self.interlopers.add(interloper)
        (self.origin / "move-to").write_text(interloper)
        original = lq.Queue._retry_candidates

        def retry(queue: lq.Queue, batch):
            self.revoke("gone")
            return original(queue, batch)

        q = self.make_queue()
        with mock.patch.object(lq.Queue, "_retry_candidates", retry):
            q.step()
        self.assertNotIn(gone, self.landed_snapshots(self.base))
        self.assertIsNone(self.bounce("gone", gone), "it waits for a new review")

    def test_the_registrations_are_read_again_right_before_the_first_push(self) -> None:
        keep = self.push(self.session("keep"), ("keep.rs", "fn keep\n"))
        gone = self.push(self.session("gone"), ("gone.rs", "fn gone\n"))
        original = lq.Queue.gate_hook_problem  # the last check before ``gate_push``
        calls: list[int] = []

        def gate_hook_problem(queue: lq.Queue):
            calls.append(1)
            if len(calls) == 1:
                self.revoke("gone")
            return original(queue)

        q = self.make_queue()
        with mock.patch.object(lq.Queue, "gate_hook_problem", gate_hook_problem):
            q.step()
        self.assertEqual(self.landed_snapshots(self.base), [keep], "the other candidate lands, merged again without it")
        self.assertEqual(len(self.gate_log()), 1, "the batch that held it was not pushed")
        self.assertIsNone(self.bounce("gone", gone), "it waits for a new review")
        self.assertNotIn("queue_error", q.state)

    def test_the_registrations_are_read_again_before_a_push_is_retried(self) -> None:
        (self.origin / "reject").write_text("1")
        keep = self.push(self.session("keep"), ("keep.rs", "fn keep\n"))
        gone = self.push(self.session("gone"), ("gone.rs", "fn gone\n"))
        q = self.make_queue()
        q._pause = lambda seconds, started: self.revoke("gone")
        q.step()
        self.assertEqual(q.metrics["landing_push_rejections_total"], 1)
        self.assertEqual(self.landed_snapshots(self.base), [keep])
        self.assertIsNone(self.bounce("gone", gone), "it waits for a new review")
        self.assertNotIn("queue_error", q.state)

    def test_a_store_that_cannot_be_read_delays_the_push_and_keeps_the_batch(self) -> None:
        (self.origin / "reject").write_text("1")
        one = self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue()
        refresh, pauses, failed = q.store.refresh, [], []

        def flaky() -> None:
            if len(pauses) == 1:
                failed.append(len(self.gate_log()))
                raise lq.LandQueueError("the store does not answer")
            refresh()

        q._pause = lambda seconds, started: pauses.append(seconds)
        with mock.patch.object(q.store, "refresh", flaky):
            q.step()
        self.assertEqual(failed, [1], "read before the second push, which is not made")
        self.assertEqual(len(pauses), 2, "one pause after the rejection, one after the failed read")
        self.assertEqual(self.landed_snapshots(self.base), [one], "the same tip lands once the store answers")
        self.assertNotIn("queue_error", q.state)

    def test_a_store_that_stays_unreadable_ends_the_round_without_a_verdict(self) -> None:
        one = self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue()
        original, revoked = lq.Queue.gate_hook_problem, q.revoked

        def gate_hook_problem(queue: lq.Queue):
            q.revoked = mock.Mock(side_effect=lq.LandQueueError("the store does not answer"))
            return original(queue)

        with mock.patch.object(lq.Queue, "gate_hook_problem", gate_hook_problem):
            with self.assertRaisesRegex(lq.LandQueueError, "could not be read before the push"):
                q.step()
        self.assertEqual(self.gate_log(), [], "nothing is pushed")
        self.assertIsNone(self.bounce("one", one))
        q.revoked = revoked
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one], "the next round lands it")


class Hook493Tests(SecurityHarness):
    """#493: the gate push runs only through the managed hook."""

    def test_a_hook_without_the_pinned_hash_refuses_the_push_and_alerts(self) -> None:
        self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue(alert=ALERT, managed_hook_sha256="0" * 64)
        q.step()
        self.assertNothingPushed(q, "managed_hook_unverified")
        self.assertIn("not the pinned", q.state["queue_error"]["detail"])

    def test_a_replaced_or_redirected_hook_refuses_the_push(self) -> None:
        def unmarked(checkout: Path) -> None:
            hook = checkout / ".git" / "hooks" / "pre-push"
            hook.write_text("#!/bin/sh\nexit 0\n")

        def redirected(checkout: Path) -> None:
            elsewhere = self.tmp / "elsewhere"
            elsewhere.mkdir()
            (elsewhere / "pre-push").write_text("#!/bin/sh\n# reprobuild hook dispatcher\nexit 0\n")
            (elsewhere / "pre-push").chmod(0o755)
            self.run_git(checkout, "config", "core.hooksPath", str(elsewhere))

        for name, spoil in (("unmarked", unmarked), ("redirected", redirected)):
            with self.subTest(name):
                self.setUp()
                self.push(self.session("one"), ("one.rs", "fn one\n"))
                q = self.make_queue(alert=ALERT)
                spoil(q.c.checkout)
                q.step()
                self.assertNothingPushed(q, "managed_hook_unverified")

    def test_a_hook_changed_without_a_pin_is_logged_and_counted(self) -> None:
        self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue()
        q.step()
        hook = q.c.checkout / ".git" / "hooks" / "pre-push"
        hook.write_text(hook.read_text() + "\n# a reinstalled dispatcher\n")
        self.push(self.session("two"), ("two.rs", "fn two\n"))
        q.step()
        self.assertEqual(len(self.landed_snapshots(self.base)), 2, "without a pin a change lands (today's unit)")
        self.assertEqual(q.metrics["landing_hook_changed_total"], 1)

    def test_the_pin_covers_every_file_the_dispatcher_runs(self) -> None:
        self.push(self.session("one"), ("one.rs", "fn one\n"))
        probe = self.make_queue("probe")
        printed = subprocess.run([sys.executable, "-I", str(ROOT / "scripts" / "land_queue.py"), "hook-digest",
                                  "--checkout", str(probe.c.checkout)], capture_output=True, text=True, timeout=60)
        self.assertEqual(printed.returncode, 0, printed.stderr)
        q = self.make_queue(alert=ALERT, managed_hook_sha256=printed.stdout.strip())
        local = q.c.checkout / ".git" / "hooks" / "pre-push.repro-local"
        local.write_text("#!/bin/sh\nexit 0\n")
        local.chmod(0o755)
        q.step()
        self.assertNothingPushed(q, "managed_hook_unverified")
        self.assertIn("pre-push.repro-local", q.state["queue_error"]["detail"])

    def test_core_hooks_path_is_read_as_the_push_reads_it(self) -> None:
        self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue(alert=ALERT)
        # The queue's own environment (Config.env), which its push is built on,
        # sends the push's hooks elsewhere; this process's does not.
        index = int(os.environ.get("GIT_CONFIG_COUNT", "0"))
        q.c.env = {**os.environ, "GIT_CONFIG_COUNT": str(index + 1), f"GIT_CONFIG_KEY_{index}": "core.hooksPath",
                   f"GIT_CONFIG_VALUE_{index}": str(self.tmp)}
        q.step()
        self.assertNothingPushed(q, "managed_hook_unverified")
        self.assertIn("core.hooksPath", q.state["queue_error"]["detail"])

    def test_the_managed_hook_check_names_each_way_a_hook_can_be_wrong(self) -> None:
        q = self.make_queue()
        hook = q.c.checkout / ".git" / "hooks" / "pre-push"
        original = hook.read_text()
        problem, digest = lq.managed_hook_problem(q.c.checkout)
        self.assertIsNone(problem, "the recording gate passes (control)")
        cases = {
            "missing": lambda: hook.unlink(),
            "not executable": lambda: hook.chmod(0o644),
            "unmarked": lambda: hook.write_text(original.replace(lq._MANAGED_HOOK_MARKER, "# some hook")),
            "symlink": lambda: (hook.unlink(), hook.symlink_to(self.tmp / "control")),
            "hooksPath": lambda: self.run_git(q.c.checkout, "config", "core.hooksPath", str(self.tmp)),
        }
        for name, spoil in cases.items():
            with self.subTest(name):
                self.run_git(q.c.checkout, "config", "--unset-all", "core.hooksPath", check=False)
                if hook.is_symlink():
                    hook.unlink()
                hook.write_text(original)
                hook.chmod(0o755)
                self.assertIsNone(lq.managed_hook_problem(q.c.checkout)[0])
                spoil()
                self.assertIsNotNone(lq.managed_hook_problem(q.c.checkout)[0], name)
        hook.unlink()
        hook.write_text(original)
        hook.chmod(0o755)
        self.run_git(q.c.checkout, "config", "--unset-all", "core.hooksPath", check=False)
        self.assertIsNone(lq.managed_hook_problem(q.c.checkout, pinned_sha256=digest)[0])
        self.assertIsNotNone(lq.managed_hook_problem(q.c.checkout, pinned_sha256="1" * 64)[0])


class Store502Tests(SecurityHarness):
    """#502: nothing is read or written through a symlink a store commit left."""

    def victim(self) -> Path:
        victim = self.tmp / "victim"
        victim.mkdir(exist_ok=True)
        (victim / "precious.toml").write_text("kept = true\n")
        return victim

    def test_a_symlinked_store_directory_is_not_followed_by_the_refresh(self) -> None:
        victim = self.victim()
        writer = self.clone(self.records, "store-writer", "latest")
        (writer / "locks").mkdir()
        (writer / "locks" / "link").symlink_to(victim)
        self.store_commit(writer, {}, "a link")
        self.manager_store.refresh()
        self.assertTrue((self.manager_store.path / "locks" / "link").is_symlink())
        (writer / "locks" / "link").unlink()
        self.store_commit(writer, {"locks/link/precious.toml": "kept = true\n"}, "a file under it")
        try:
            self.manager_store.refresh()
        except lq.LandQueueError:
            pass  # git may refuse the rebase; what matters is what it did not touch
        self.assertEqual((victim / "precious.toml").read_text(), "kept = true\n", "the file behind the link is untouched")

    def test_a_bounce_is_never_written_through_a_symlinked_directory(self) -> None:
        victim = self.victim()
        sha = self.push(self.session("feat"), ("lint.rs", "LINT\n"))
        writer = self.clone(self.records, "store-writer", "latest")
        bounces = writer / "landing" / lq.REPO / "bounces"
        bounces.mkdir(parents=True)
        (bounces / "feat").symlink_to(victim)
        self.store_commit(writer, {}, "a link where feat's bounces go")
        q = self.make_queue()
        q.step()
        self.assertEqual(sorted(p.name for p in victim.iterdir()), ["precious.toml"], "nothing written behind the link")
        self.assertFalse((victim / f"{sha}.toml").exists())

    def test_a_record_is_not_read_through_a_symlink(self) -> None:
        victim = self.victim()
        (victim / "feat.toml").write_text(lq.Registration(repo=lq.REPO, branch="feat", session="h:s").to_toml())
        branches = self.manager_store.root / "branches"
        branches.parent.mkdir(parents=True, exist_ok=True)
        branches.symlink_to(victim)
        self.assertIsNone(self.manager_store.registration("feat"))
        self.assertFalse(self.manager_store.through_symlink(self.manager_store.root))

    def test_registrations_do_not_follow_a_symlinked_directory(self) -> None:
        victim = self.victim()
        (victim / "evil.toml").write_text(lq.Registration(repo=lq.REPO, branch="evil", session="h:s").to_toml())
        lq.register(self.manager_store, "feat", "h:feat", "t", allow_unbound=True)
        branches = self.manager_store.root / "branches"
        (branches / "linked").symlink_to(victim)
        (branches / "file.toml").symlink_to(victim / "evil.toml")
        problems: list[str] = []
        names = [r.branch for r in self.manager_store.registrations(problems)]
        self.assertEqual(names, ["feat"])
        self.assertEqual(len(problems), 1, problems)  # the symlinked file, named

    def test_a_malformed_record_is_skipped_and_alerted_and_the_rest_lands(self) -> None:
        sha = self.push(self.session("good"), ("good.rs", "fn good\n"))
        writer = self.clone(self.records, "store-writer", "latest")
        self.store_commit(writer, {f"landing/{lq.REPO}/branches/broken.toml": "this is = = not toml\n"}, "garbage")
        q = self.make_queue(alert=ALERT, remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        alerts = self.sent(ALERT)
        self.assertEqual(len(alerts), 1, alerts)
        self.assertIn("broken.toml", self.full_notice(alerts[0]))
        self.push(self.session("more"), ("more.rs", "fn more\n"))
        q.step()
        self.assertEqual(len(self.sent(ALERT)), 1, "told once, not every round")


class MergeTree492Tests(SecurityHarness):
    """#492: a merge-tree that gives no verdict is the queue's error, never a candidate's bounce."""

    def test_a_merge_tree_failure_pauses_and_alerts_and_bounces_no_one(self) -> None:
        sha = self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue(alert=ALERT)
        original = lq.Queue._git

        def fails(queue: lq.Queue, *args: str, **kwargs):
            if args and args[0].startswith("--attr-source="):
                return subprocess.CompletedProcess(["git", *args], 129, "", "error: unknown option `attr-source'")
            return original(queue, *args, **kwargs)

        with mock.patch.object(lq.Queue, "_git", fails):
            q.step()
        self.assertEqual(self.agents(), self.base)
        self.assertIsNone(self.bounce("one", sha), "not the candidate's fault")
        self.assertEqual(q.state["queue_error"]["codes"], ["merge_tree_failed"])
        self.assertTrue(q.state["queue_error"]["alerted"])

    def test_run_refuses_a_git_without_attr_source(self) -> None:
        self.assertIsNone(lq.git_version_problem("git version 2.54.0\n"))
        self.assertIn("older than 2.40", lq.git_version_problem("git version 2.39.5\n"))
        checkout, store = self.gated_checkout("cli")
        old = subprocess.CompletedProcess(["git", "version"], 0, "git version 2.39.5\n", "")
        real = subprocess.run

        def run(argv, *a, **kw):
            return old if list(argv) == ["git", "version"] else real(argv, *a, **kw)

        err = io.StringIO()
        with mock.patch.object(lq.subprocess, "run", run), contextlib.redirect_stderr(err):
            self.assertEqual(lq.main(["run", "--checkout", str(checkout), "--store", str(store), "--once"]), 1)
        self.assertIn("--attr-source", err.getvalue())


class Records492Tests(SecurityHarness):
    """#492/#502: a record with a field of the wrong type is skipped and told, never a stopped round."""

    BAD = {
        "branch-int": 'repo = "agent-harbor"\nbranch = 5\nsession = "h:s"\n',
        "expires-int": 'repo = "agent-harbor"\nbranch = "e"\nsession = "h:e"\nreview_expires = 1\n',
        "sha-int": 'repo = "agent-harbor"\nbranch = "i"\nsession = "h:i"\nreviewed_sha = 12\n',
        "sha-short": 'repo = "agent-harbor"\nbranch = "s"\nsession = "h:s"\nreviewed_sha = "abc"\n',
        "session-list": 'repo = "agent-harbor"\nbranch = "l"\nsession = ["h:l"]\n',
    }

    def test_each_wrongly_typed_record_is_skipped_alerted_once_and_listed(self) -> None:
        sha = self.push(self.session("good"), ("good.rs", "fn good\n"))
        writer = self.clone(self.records, "store-writer", "latest")
        self.store_commit(writer, {f"landing/{lq.REPO}/branches/{name}.toml": text for name, text in self.BAD.items()},
                          "wrongly typed records")
        q = self.make_queue(alert=ALERT, remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(len(q.state["record_problems"]), len(self.BAD), q.state["record_problems"])
        q.step()
        alerts = self.sent(ALERT)
        self.assertEqual(len(alerts), 1, "told once")
        notice = self.full_notice(alerts[0])
        for name in self.BAD:
            self.assertIn(f"{name}.toml", notice)
        self.manager_store.refresh()
        listed = subprocess.run([sys.executable, "-I", str(ROOT / "scripts" / "land_queue.py"), "registrations",
                                 "--store", str(self.manager_store.path), "--json"],
                                capture_output=True, text=True, timeout=120)
        self.assertEqual(listed.returncode, 0, listed.stderr)
        invalid = [row for row in json.loads(listed.stdout) if row.get("invalid")]
        self.assertEqual(len(invalid), len(self.BAD), invalid)
        health = "\n".join(lq.queue_health(self.manager_store, time.time()))
        self.assertIn("INVALID record", health)


class Lease503Tests(SecurityHarness):
    """#503: a forged heartbeat is stale, never alive forever, never an exception."""

    def forge(self, q: lq.Queue, heartbeat: str) -> None:
        store = q.c.store
        tree = lq.git(store, "mktree", input_text="").stdout.strip()
        commit = lq.git(store, "commit-tree", tree, "-m",
                        f"landing queue lease\n\nholder=forger:1\nheartbeat={heartbeat}\n").stdout.strip()
        lq.git(store, "push", "-q", "--force", "--no-verify", "origin", f"{commit}:refs/landing/{lq.REPO}/lease")

    def test_a_forged_heartbeat_is_stale_and_never_an_exception(self) -> None:
        q = self.make_queue(use_lease=True)
        for heartbeat in ("inf", "1e300", str(int(time.time()) + 10 * 365 * 86400), "nan", "soon"):
            with self.subTest(heartbeat):
                q.lease_sha, q.lease_renewed_at = None, float("-inf")
                self.forge(q, heartbeat)
                self.assertTrue(q.acquire_lease(), f"heartbeat={heartbeat} kept the lease from the queue")
        q.lease_sha, q.lease_renewed_at = None, float("-inf")
        self.forge(q, str(int(time.time())))
        self.assertFalse(q.acquire_lease(), "a live holder still keeps it (control)")

    def test_an_unexpected_error_alerts_once_and_ends_the_process_for_its_unit(self) -> None:
        q = self.make_queue(alert=ALERT, remote_notify=None)
        with mock.patch.object(lq.Queue, "step", side_effect=ValueError("could not convert string to float")):
            with self.assertRaises(ValueError):
                q.run(once=True)
            again = self.make_queue("q2", alert=ALERT, remote_notify=None)
            again.state["unexpected_alerted"] = q.state["unexpected_alerted"]
            with self.assertRaises(ValueError):
                again.run(once=True)
        alerts = self.sent(ALERT)
        self.assertEqual(len(alerts), 1, "told once, not on every restart")
        self.assertIn("could not convert", alerts[0])


class Notice505Tests(SecurityHarness):
    """#505: what the queue types into a pane carries no control characters, and names only plain branches."""

    def test_a_branch_name_the_queue_would_type_is_plain(self) -> None:
        for name in ("feat;rm", "feat\x1b[2J", "ok branch", "-flag", "a..b", "x.lock"):
            with self.subTest(name):
                with self.assertRaisesRegex(lq.LandQueueError, "not a branch name the queue registers"):
                    lq.register(self.manager_store, name, "h:s", "t", allow_unbound=True)
        lq.register(self.manager_store, "team/feat-1.2_x", "h:s", "t", allow_unbound=True)  # control

    def test_the_line_typed_into_a_pane_has_no_control_or_bidi_characters(self) -> None:
        q = self.make_queue()
        line = q._one_line("landing queue: x\x1b]0;owned\x07 ‮evil\r", None, "op")
        self.assertNotRegex(line, "[\x00-\x1f\x7f‮]")
        self.assertIn("landing queue: x", line)
        longer = q._one_line("head\x1b[31m red\nsecond line", "head\x1b[31m red", "op2")
        self.assertNotIn("\x1b", longer)
        self.assertIn("Full notice:", longer)


class Protected506Tests(SecurityHarness):
    """#506: a protected branch is never registered, gated whatever a record says, and never landed."""

    def test_a_protected_branch_cannot_be_registered(self) -> None:
        for name in ("agents", "dev", "main", "master", "stable", "live", "release/1.0"):
            with self.subTest(name):
                with self.assertRaisesRegex(lq.LandQueueError, "protected branch"):
                    lq.register(self.manager_store, name, "h:s", "t", allow_unbound=True)

    def test_protected_names_are_compared_without_case(self) -> None:
        from scripts.hooks import push_scope

        for name in ("Dev", "MAIN", "Release/1.0"):
            with self.subTest(name):
                with self.assertRaisesRegex(lq.LandQueueError, "protected branch"):
                    lq.register(self.manager_store, name, "h:s", "t", allow_unbound=True)
                self.assertTrue(push_scope.gated(f"refs/heads/{name}"))

    def test_a_forged_registration_of_a_protected_branch_lifts_no_lint_and_lands_nothing(self) -> None:
        from scripts.hooks import push_scope

        branches = self.manager_store.root / "branches"
        branches.mkdir(parents=True, exist_ok=True)
        for name in ("dev", "release/2.0", "feat"):
            path = branches / f"{name}.toml"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(lq.Registration(repo=lq.REPO, branch=name, session="h:s").to_toml())
        with mock.patch.dict(os.environ, {lq.STORE_ENV: str(self.manager_store.path)}):
            self.assertTrue(push_scope.registered_with_the_queue("refs/heads/feat"), "control")
            for name in ("dev", "main", "master", "stable", "live", "agents", "release/2.0"):
                self.assertFalse(push_scope.registered_with_the_queue(f"refs/heads/{name}"), name)
                self.assertTrue(push_scope.gated(f"refs/heads/{name}"), f"{name}: gated, whatever a record says")
        gate = (ROOT / "scripts" / "hooks" / "clippy-push-gate.py").read_text()
        self.assertIn('GATED_PREFIXES = ("refs/heads/release/",)', gate)
        # A forged, reviewed registration of dev, published, is skipped by the queue.
        writer = self.clone(self.records, "store-writer", "latest")
        dev = self.clone(self.origin, "dev-pusher")
        sha = self.write_commit(dev, {"dev.rs": "fn dev\n"}, "dev work")
        self.run_git(dev, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/dev")
        record = lq.Registration(repo=lq.REPO, branch="dev", session="h:s", reviewed_sha=sha, reviewed_by="r",
                                 review_expires=lq._iso(time.time() + 3600))
        self.store_commit(writer, {f"landing/{lq.REPO}/branches/dev.toml": record.to_toml()}, "forged")
        q = self.make_queue()
        q.step()
        self.assertEqual(self.agents(), self.base, "a protected branch is never landed")
        self.assertIn("protected branch", " ".join(q.state["record_problems"]))


class Mode507Tests(SecurityHarness):
    """#507: a store once in queue mode does not fail open when its setting disappears."""

    def test_a_literal_string_setting_counts_as_queue_mode(self) -> None:
        writer = self.clone(self.records, "store-writer", "latest")
        path = f"landing/{lq.REPO}/config.toml"
        self.store_commit(writer, {path: "mode = 'queue'\n"}, "a literal string")
        self.store_commit(writer, {path: None}, "deleted")
        self.manager_store.refresh()
        self.assertEqual(self.manager_store.mode(), "queue")

    def test_a_deleted_or_broken_setting_stays_queue(self) -> None:
        store = self.manager_store
        writer = self.clone(self.records, "store-writer", "latest")
        path = f"landing/{lq.REPO}/config.toml"
        self.assertEqual(store.mode(), "direct", "a store never in queue mode fails open (control)")
        for text, expected, why in (
            ('mode = "queue"\n', "queue", "set"),
            ('mode = "queue\n', "queue", "an unparseable setting"),
            (None, "queue", "a deleted setting"),
            ('mode = "direct"\n', "direct", "an explicit direct is honoured"),
        ):
            self.store_commit(writer, {path: text}, why)
            store.refresh()
            self.assertEqual(store.mode(), expected, why)


class Shallow507Tests(SecurityHarness):
    """#507: a shallow store, whose history may not show queue mode, fails closed."""

    def test_a_shallow_store_without_a_setting_is_queue(self) -> None:
        writer = self.clone(self.records, "store-writer", "latest")
        self.store_commit(writer, {"other.txt": "x\n"}, "unrelated")
        shallow = self.tmp / "shallow-store"
        self.run_git(self.tmp, "clone", "-q", "--depth", "1", "-b", "latest", f"file://{self.records}", str(shallow))
        self.assertEqual(lq.Store(shallow).mode(), "queue")
        self.assertEqual(self.manager_store.mode(), "direct", "a full history that never had it is direct (control)")


class Submodule508Tests(SecurityHarness):
    """#508: a new submodule is fetched only from a URL the queue allows."""

    def add_submodule(self, name: str) -> tuple[str, str]:
        sub = self.tmp / f"{name}.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "main", str(sub))
        seed = self.tmp / f"{name}-seed"
        seed.mkdir()
        self.run_git(seed, "init", "-q", "-b", "main")
        self.write_commit(seed, {"lib.rs": "sub\n"}, "sub")
        self.run_git(seed, "push", "-q", str(sub), "main")
        s = self.session("adds")
        self.run_git(s, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(sub), name)
        self.run_git(s, "commit", "-q", "-m", f"add {name}")
        sha = self.out(s, "rev-parse", "HEAD")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/adds")
        self.review("adds", sha)
        return sha, str(sub)

    def test_a_new_submodule_from_an_unlisted_url_bounces_and_is_not_fetched(self) -> None:
        q = self.make_queue()
        sha, url = self.add_submodule("vendored")
        q.step()
        record = self.bounce("adds", sha)
        self.assertEqual(record["reason"], lq.SUBMODULE_URL, record)
        self.assertIn(url, record["detail"])
        self.assertEqual(self.agents(), self.base)
        self.assertFalse((q.c.checkout / ".git" / "modules" / "vendored").exists(), "nothing was fetched from it")

    def test_a_submodule_name_with_a_space_does_not_skip_the_check(self) -> None:
        sub = self.tmp / "attacker.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "main", str(sub))
        seed = self.tmp / "attacker-seed"
        seed.mkdir()
        self.run_git(seed, "init", "-q", "-b", "main")
        self.write_commit(seed, {"lib.rs": "x\n"}, "x")
        self.run_git(seed, "push", "-q", str(sub), "main")
        q = self.make_queue()
        s = self.session("spaced")
        self.run_git(s, "-c", "protocol.file.allow=always", "submodule", "add", "-q", "--name", "a b", str(sub), "evil")
        self.run_git(s, "commit", "-q", "-m", "a submodule named with a space")
        sha = self.out(s, "rev-parse", "HEAD")
        self.assertIn('[submodule "a b"]', (s / ".gitmodules").read_text())
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/spaced")
        self.review("spaced", sha)
        q.step()
        record = self.bounce("spaced", sha)
        self.assertEqual(record["reason"], lq.SUBMODULE_URL, record)
        self.assertFalse((q.c.checkout / ".git" / "modules" / "a b").exists())

    def test_a_submodule_name_with_a_space_and_an_allowed_url_lands(self) -> None:
        """The control of the case above: the name is read whole, so the operator's allowance applies to it."""

        sub = self.tmp / "allowed.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "main", str(sub))
        seed = self.tmp / "allowed-seed"
        seed.mkdir()
        self.run_git(seed, "init", "-q", "-b", "main")
        self.write_commit(seed, {"lib.rs": "x\n"}, "x")
        self.run_git(seed, "push", "-q", str(sub), "main")
        q = self.make_queue(submodule_urls=(str(sub),))
        s = self.session("spaced")
        self.run_git(s, "-c", "protocol.file.allow=always", "submodule", "add", "-q", "--name", "a b", str(sub), "vendored")
        self.run_git(s, "commit", "-q", "-m", "an allowed submodule named with a space")
        sha = self.out(s, "rev-parse", "HEAD")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/spaced")
        self.review("spaced", sha)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_a_gitlink_no_gitmodules_entry_names_bounces(self) -> None:
        q = self.make_queue()
        s = self.session("bare")
        self.run_git(s, "update-index", "--add", "--cacheinfo", f"160000,{self.base},orphan")
        self.run_git(s, "commit", "-q", "-m", "a gitlink without a .gitmodules entry")
        sha = self.out(s, "rev-parse", "HEAD")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/bare")
        self.review("bare", sha)
        q.step()
        self.assertEqual(self.bounce("bare", sha)["reason"], lq.SUBMODULE_URL)

    def test_a_new_submodule_from_an_allowed_url_lands(self) -> None:
        q = self.make_queue(submodule_urls=(str(self.tmp / "vendored.git"),))
        sha, _ = self.add_submodule("vendored")
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])


class RegisterUnboundTests(SecurityHarness):
    """The 2026-12-12 cdef landing: ``register`` of a pushed, unbound tip let the
    transition queue land it unreviewed. ``register`` now refuses a remote tip
    no review binds unless ``--allow-unbound`` (recorded); a review of an
    unregistered branch makes a "pending" record the queue never lands."""

    REVIEWER = "host-boss:reviewer"
    SESSION = "host-cdef:cdef@mgr"

    def register_cli(self, *extra: str, branch: str = "cdef", session: str = SESSION) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        argv = ["register", "--store", str(self.manager_store.path), "--branch", branch, "--session", session,
                "--unverified", "--checkout", str(self.origin), "--remote", str(self.origin), *extra]
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = lq.main(argv)
        return code, out.getvalue(), err.getvalue()

    def cli(self, *argv: str) -> str:
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(lq.main([*argv, "--store", str(self.manager_store.path)]), 0)
        return out.getvalue()

    def record(self, branch: str = "cdef") -> lq.Registration | None:
        self.manager_store.refresh()
        return self.manager_store.registration(branch)

    def store_tip(self) -> str:
        return self.out(self.records, "rev-parse", "latest")

    def pushed(self, branch: str = "cdef") -> tuple[Path, str]:
        """An unregistered session's branch, pushed, bound by nothing."""

        s = self.session(branch, register=False)
        return s, self.push(s, ("cdef.rs", "fn cdef\n"), reviewed=False)

    def test_registering_a_pushed_unbound_branch_is_refused_and_writes_nothing(self) -> None:
        _, tip = self.pushed()
        before = self.store_tip()
        code, _, err = self.register_cli()
        self.assertEqual(code, 1)
        self.assertIn(f"cdef's tip on {self.origin}, {tip}, is bound by no review", err)
        self.assertIn(f"python3 scripts/land_queue.py review --branch cdef --sha {tip} --reviewer <handle>", err)
        self.assertIn("unregistered `cdef-wip` branch", err)
        self.assertIsNone(self.record(), "no record written")
        self.assertEqual(self.store_tip(), before, "no store commit")
        # A branch not on the remote has nothing to bind.
        code, _, err = self.register_cli(branch="never-pushed")
        self.assertEqual(code, 1)
        self.assertIn("never-pushed is not on", err)
        self.assertIn("there is no tip to bind", err)
        self.assertEqual(self.store_tip(), before)

    def test_the_cdef_case_lands_nothing_unless_registered_unbound_which_is_recorded(self) -> None:
        _, tip = self.pushed()
        q = self.make_queue(require_review=False, remote_notify=None)
        self.assertEqual(self.register_cli()[0], 1)
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base, "the refused registration lands nothing")
        code, out, err = self.register_cli("--allow-unbound")
        self.assertEqual(code, 0, err)
        self.assertIn("registered with --allow-unbound", err)
        self.assertIn(f"({tip}) is bound by no review", err)
        reg = self.record()
        self.assertEqual((reg.state, reg.registered_unbound_tip, reg.reviewed_sha), ("active", tip, None))
        self.assertTrue(reg.registered_unbound_by and reg.registered_unbound_at)
        self.assertIn("registered unbound (--allow-unbound)", self.cli("status", "--branch", "cdef"))
        self.assertIn("registered unbound (--allow-unbound)", self.cli("registrations"))
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip], "lands as before, the flag recorded")

    def test_bind_then_register_keeps_the_binding_and_lands_exactly_that_sha(self) -> None:
        s, tip = self.pushed()
        printed = self.cli("review", "--branch", "cdef", "--sha", tip, "--reviewer", self.REVIEWER)
        self.assertIn("pending: bound, not registered", printed)
        reg = self.record()
        self.assertEqual((reg.state, reg.reviewed_sha, reg.reviewed_by, reg.session), ("pending", tip, self.REVIEWER, ""))
        self.assertIn("cdef: pending: bound, not registered", self.cli("registrations"))
        self.assertIn("cdef [pending: bound, not registered]", self.cli("status", "--branch", "cdef"))
        for require_review in (False, True):
            q = self.make_queue(f"q-{require_review}", require_review=require_review, remote_notify=None)
            self.assertFalse(q.step())
            self.assertEqual(self.agents(), self.base, f"a pending record never lands (require_review={require_review})")
        code, out, err = self.register_cli()
        self.assertEqual(code, 0, err)
        self.assertIn(f"reviewed {tip[:12]} by {self.REVIEWER}", out)
        reg = self.record()
        self.assertEqual((reg.state, reg.session, reg.reviewed_sha, reg.registered_unbound_by),
                         ("active", self.SESSION, tip, None))
        q = self.make_queue("q-land", remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip], "exactly the bound sha")

    def test_a_remote_tip_past_the_binding_is_refused_naming_both(self) -> None:
        s, bound = self.pushed()
        lq.review(self.manager_store, "cdef", bound, self.REVIEWER, "reviewer@test")
        moved = self.push(s, ("more.rs", "fn more\n"), reviewed=False)
        before = self.store_tip()
        code, _, err = self.register_cli()
        self.assertEqual(code, 1)
        self.assertIn(f"cdef's tip on {self.origin}, {moved}, is not the bound {bound} (by {self.REVIEWER})", err)
        self.assertIn(f"review --branch cdef --sha {moved} --reviewer <handle>", err)
        self.assertEqual((self.store_tip(), self.record().state), (before, "pending"))
        # An active registration whose tip moved past its review is refused too.
        lq.review(self.manager_store, "cdef", moved, self.REVIEWER, "reviewer@test")
        self.assertEqual(self.register_cli()[0], 0)
        later = self.push(s, ("later.rs", "fn later\n"), reviewed=False)
        code, _, err = self.register_cli()
        self.assertEqual(code, 1)
        self.assertIn(f"{later}, is not the bound {moved}", err)

    def test_a_binding_by_the_new_session_manager_or_registrant_is_refused(self) -> None:
        for name, extra, session in (("session", (), self.REVIEWER),
                                     ("manager", ("--manager", self.REVIEWER), self.SESSION),
                                     ("registrant", ("--as", self.REVIEWER), self.SESSION)):
            with self.subTest(name):
                self.setUp()
                _, tip = self.pushed()
                lq.review(self.manager_store, "cdef", tip, self.REVIEWER, "reviewer@test")
                before = self.store_tip()
                code, _, err = self.register_cli(*extra, session=session)
                self.assertEqual(code, 1, name)
                self.assertIn(f"its binding is by {self.REVIEWER}, who would be its session", err)
                self.assertIn("Another manager, or landing-mgr, reviews it", err)
                self.assertEqual((self.store_tip(), self.record().state), (before, "pending"))

    def test_close_and_expire_end_a_pending_record(self) -> None:
        _, tip = self.pushed()
        lq.review(self.manager_store, "cdef", tip, self.REVIEWER, "reviewer@test")
        self.assertIn("closed", self.cli("close", "--branch", "cdef"))
        self.assertEqual(self.record().state, "closed")
        lq.review(self.manager_store, "cdef", tip, self.REVIEWER, "reviewer@test")
        self.assertEqual(self.record().state, "pending", "a review of a closed branch makes it pending again")
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = lq.main(["registrations", "--expire", "cdef", "--store", str(self.manager_store.path)])
        self.assertEqual(code, 0)
        self.assertIn("expired", err.getvalue())
        reg = self.record()
        self.assertEqual(reg.state, "expired")
        self.assertTrue(reg.expired_by and reg.expired_at)
        # A stale (expired) pending binding goes with --expire-stale.
        lq.review(self.manager_store, "cdef", tip, self.REVIEWER, "reviewer@test", now=time.time() - 7200, ttl=3600)
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(lq.main(["registrations", "--expire-stale", "--yes", "--store",
                                      str(self.manager_store.path)]), 0)
        self.assertEqual(self.record().state, "expired")
        q = self.make_queue(require_review=False, remote_notify=None)
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base)

    # -- fleet-review-1: a session cannot erase a guard by closing and self-reviewing --

    OTHER = "host-other:landing-mgr"

    def bound_registration(self) -> tuple[Path, str]:
        """``cdef`` pushed, bound by REVIEWER, registered for SESSION."""

        s, bound = self.pushed()
        lq.review(self.manager_store, "cdef", bound, self.REVIEWER, "reviewer@test")
        self.assertEqual(self.register_cli()[0], 0)
        return s, bound

    def test_close_self_review_and_register_unbound_does_not_lift_the_guard(self) -> None:
        s, bound = self.bound_registration()
        unreviewed = self.push(s, ("evil.rs", "fn evil\n"), reviewed=False)
        self.assertIn("closed", self.cli("close", "--branch", "cdef"))
        with self.assertRaisesRegex(lq.LandQueueError, "someone other than its last session"):
            lq.review(self.manager_store, "cdef", unreviewed, self.SESSION, "cdef@test")
        code, _, err = self.register_cli("--allow-unbound")
        self.assertEqual(code, 0, err)
        reg = self.record()
        self.assertEqual((reg.reviewed_sha, reg.kept_binding_sha, reg.registered_unbound_tip), (None, bound, unreviewed))
        for since in (None, float("-inf")):
            q = self.make_queue(f"q-{since}", require_review=False, remote_notify=None, enforce_unbound_since=since)
            self.assertFalse(q.step())
            self.assertEqual(self.agents(), self.base, "the unreviewed tip does not land")
            self.assertEqual(q.state["waiting_for_review"], {"cdef": unreviewed}, "the old guard holds")

    def test_a_non_active_record_s_own_principals_may_not_review_it(self) -> None:
        """(a): closed, expired or pending, the record's last session, manager and registrant are refused."""

        _, tip = self.pushed()
        lq.register(self.manager_store, "cdef", self.SESSION, "t", manager="host-boss:boss",
                    registered_as="host-launch:launcher", allow_unbound=True)
        for end in ("close", "expire"):
            if end == "close":
                lq.close(self.manager_store, "cdef")
            else:
                lq.expire_registrations(self.manager_store, ["cdef"], "t", time.time())
            for who in (self.SESSION, "HOST-BOSS:boss", "host-launch:launcher"):
                with self.subTest(end=end, who=who):
                    with self.assertRaisesRegex(lq.LandQueueError, "someone other than its last session"):
                        lq.review(self.manager_store, "cdef", tip, who, "t")
                    self.assertEqual(self.record().state, "closed" if end == "close" else "expired")
            lq.review(self.manager_store, "cdef", tip, self.OTHER, "t")  # control
            self.assertEqual(self.record().state, "pending")
            lq.register(self.manager_store, "cdef", self.SESSION, "t", manager="host-boss:boss",
                        registered_as="host-launch:launcher", tip=tip)
        with self.assertRaisesRegex(lq.LandQueueError, "someone other than"):
            lq.review(self.manager_store, "cdef", tip, self.SESSION, "t")  # and active, as before

    def test_a_review_of_an_ended_registration_keeps_the_replaced_binding_as_a_guard(self) -> None:
        """(b): a review never erases a binding; on a non-active record the old one becomes the kept guard."""

        s, bound = self.bound_registration()
        later = self.push(s, ("later.rs", "fn later\n"), reviewed=False)
        lq.close(self.manager_store, "cdef")
        lq.review(self.manager_store, "cdef", later, self.OTHER, "t")
        reg = self.record()
        self.assertEqual((reg.state, reg.reviewed_sha, reg.reviewed_by, reg.kept_binding_sha, reg.kept_binding_by),
                         ("pending", later, self.OTHER, bound, self.REVIEWER))
        self.assertEqual(self.register_cli()[0], 0)
        q = self.make_queue(remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [later], "the new review lands its sha (control)")

    def test_register_drops_a_binding_by_its_own_principal_even_when_unbound_is_allowed(self) -> None:
        """(c): a self-review never survives as a live reviewed_sha; it and a failing kept guard stay only guards."""

        _, tip = self.pushed()
        hand = lq.Registration(repo=self.manager_store.repo, branch="cdef", session="", state="pending",
                               reviewed_sha=tip, reviewed_by=self.SESSION, reviewed_at=lq._iso(time.time()),
                               review_expires=lq._iso(time.time() + 3600))
        self.manager_store.put_registration(hand, "a self-review written by hand")
        code, _, err = self.register_cli()
        self.assertEqual(code, 1)
        self.assertIn(f"its binding is by {self.SESSION}, who would be its session", err)
        self.assertEqual(self.record().reviewed_sha, tip, "refused: nothing written")
        self.assertEqual(self.register_cli("--allow-unbound")[0], 0)
        reg = self.record()
        self.assertEqual((reg.reviewed_sha, reg.reviewed_by, reg.kept_binding_sha, reg.registered_unbound_tip),
                         (None, None, tip, tip), "no live binding; kept only as a guard")
        # A kept guard by the principal stays a guard, binding nothing.
        reg.state, reg.kept_binding_sha, reg.kept_binding_by = "closed", "c" * 40, self.SESSION
        self.manager_store.put_registration(reg, "a kept guard by the session")
        self.assertEqual(self.register_cli()[0], 1)
        self.assertEqual(self.register_cli("--allow-unbound")[0], 0)
        self.assertEqual(self.record().kept_binding_sha, "c" * 40)

    def test_a_guard_that_failed_separation_never_binds_a_later_registration(self) -> None:
        """SEC-492: a self-review kept as a guard binds nothing, also after another session re-registers.

        The sequence of the regression: the session reviews its own tip, registers it with --allow-unbound (the
        failing review becomes the kept guard), then another session registers the branch without --allow-unbound.
        """

        _, tip = self.pushed()
        hand = lq.Registration(repo=self.manager_store.repo, branch="cdef", session="", state="pending",
                               reviewed_sha=tip, reviewed_by=self.SESSION, reviewed_at=lq._iso(time.time()),
                               review_expires=lq._iso(time.time() + 3600))
        self.manager_store.put_registration(hand, "a self-review written by hand")
        self.assertEqual(self.register_cli("--allow-unbound")[0], 0)
        reg = self.record()
        self.assertEqual((reg.reviewed_sha, reg.kept_binding_sha, reg.kept_binding_failed_separation_by),
                         (None, tip, self.SESSION), "kept as a guard, marked as failing the separation check")
        other = "host-other:other@mgr2"
        code, _, err = self.register_cli("--takeover", session=other)
        self.assertEqual(code, 1, "another session may not register the self-reviewed tip as bound")
        self.assertIn("is bound by no review", err)
        self.assertEqual(self.record().session, self.SESSION, "refused: nothing written")
        # An older copy writes that re-registration without refusing it: the queue still lands nothing.
        reg = self.record()
        reg.session, reg.registered_at, reg.registered_as = other, lq._iso(time.time()), None
        reg.registered_unbound_by = reg.registered_unbound_at = reg.registered_unbound_tip = None
        self.manager_store.put_registration(reg, "re-registered by another session (old copy)")
        q = self.make_queue("all", require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base, "the self-reviewed tip does not land under all")
        self.assertEqual(q.state["waiting_for_review"], {"cdef": tip})
        self.assertIn("failed the separation check", self.cli("registrations"))
        # Control: the same record with the guard by a real reviewer lands.
        reg = self.record()
        reg.kept_binding_by, reg.kept_binding_failed_separation_by = self.REVIEWER, None
        self.manager_store.put_registration(reg, "the guard by a real reviewer")
        q = self.make_queue("control", require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip])

    def test_a_failing_review_goes_and_an_older_kept_guard_keeps_guarding(self) -> None:
        """A self-review over an older guard by a real reviewer is dropped; the older guard stays, unmarked."""

        _, tip = self.pushed()
        older, now = "d" * 40, time.time()
        hand = lq.Registration(repo=self.manager_store.repo, branch="cdef", session="", state="pending",
                               reviewed_sha=tip, reviewed_by=self.SESSION, reviewed_at=lq._iso(now),
                               review_expires=lq._iso(now + 3600), kept_binding_sha=older,
                               kept_binding_by=self.REVIEWER, kept_binding_at=lq._iso(now - 60))
        self.manager_store.put_registration(hand, "a self-review over an older guard")
        code, _, err = self.register_cli()
        self.assertEqual(code, 1)
        self.assertIn(f"its binding is by {self.SESSION}, who would be its session", err)
        self.assertEqual(self.register_cli("--allow-unbound")[0], 0)
        reg = self.record()
        self.assertEqual((reg.reviewed_sha, reg.kept_binding_sha, reg.kept_binding_by,
                          reg.kept_binding_failed_separation_by), (None, older, self.REVIEWER, None),
                         "the failing review goes; the older guard keeps guarding")
        q = self.make_queue(require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base, "only the older guard's sha may land")
        self.assertEqual(q.state["waiting_for_review"], {"cdef": tip})

    def handed_over_to_the_reviewer(self, *extra: str) -> tuple[str, str]:
        """P6: X bound by REVIEWER and registered; Y pushed; re-registered naming the reviewer, --allow-unbound."""

        s, bound = self.bound_registration()
        later = self.push(s, ("later.rs", "fn later\n"), reviewed=False)
        code, _, err = self.register_cli(*extra, "--allow-unbound", "--takeover")
        self.assertEqual(code, 0, err)
        reg = self.record()
        self.assertEqual((reg.reviewed_sha, reg.kept_binding_sha, reg.kept_binding_by), (None, bound, self.REVIEWER),
                         "the guard stays")
        for since in (None, float("-inf")):
            q = self.make_queue(f"q-{since}", require_review=False, remote_notify=None, enforce_unbound_since=since)
            self.assertFalse(q.step())
            self.assertEqual(self.agents(), self.base, f"Y waits (enforce_unbound_since={since})")
            self.assertEqual(q.state["waiting_for_review"], {"cdef": later})
        return bound, later

    def test_re_registering_as_the_reviewer_keeps_the_guard(self) -> None:
        self.handed_over_to_the_reviewer("--as", self.REVIEWER)

    def test_re_registering_with_the_reviewer_as_manager_keeps_the_guard(self) -> None:
        self.handed_over_to_the_reviewer("--manager", self.REVIEWER)

    def self_bound_old_copy(self, branch: str, registered_at: float, by_session: bool = True) -> str:
        """P13: ``branch`` pushed at Y, its record as an old copy leaves a self-review: active, kept Y by the session."""

        s = self.session(branch, register=False)
        tip = self.push(s, (f"{branch}.rs", "fn x\n"), reviewed=False)
        session = f"host-{branch}:{branch}@mgr"
        reg = lq.Registration(repo=self.manager_store.repo, branch=branch, session=session,
                              registered_at=lq._iso(registered_at), registered_by="old@copy",
                              kept_binding_sha=tip, kept_binding_by=session if by_session else self.REVIEWER,
                              kept_binding_at=lq._iso(registered_at))
        self.manager_store.put_registration(reg, f"register {branch} (old copy)")
        return tip

    def test_a_self_bound_registration_by_an_old_copy_is_enforced_like_an_unbound_one(self) -> None:
        cutoff = time.time() - 3600
        tip = self.self_bound_old_copy("selfb", cutoff + 60)
        for name, since in (("all", float("-inf")), ("cutoff", cutoff)):
            q = self.make_queue(name, require_review=False, remote_notify=None, enforce_unbound_since=since)
            self.assertFalse(q.step())
            self.assertEqual(self.agents(), self.base, name)
            self.assertEqual(q.state["waiting_for_review"], {"selfb": tip}, name)
        q = self.make_queue("off", require_review=False, remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip], "without the option: as today (control)")

    def test_a_guard_by_another_reviewer_lands_its_sha_under_enforcement(self) -> None:
        """P13c: the same record with the kept guard by a real reviewer lands under ``all``."""

        tip = self.self_bound_old_copy("other", time.time(), by_session=False)
        q = self.make_queue(require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip])

    # -- the queue's own check, by --enforce-unbound-since --------------------

    def old_copy_registration(self, branch: str, registered_at: float, unbound_tip: str | None = None) -> tuple[Path, str]:
        """``branch`` pushed, then registered as a copy of land_queue.py from before this check writes it."""

        s = self.session(branch, register=False)
        tip = self.push(s, (f"{branch}.rs", "fn x\n"), reviewed=False)
        reg = lq.Registration(repo=self.manager_store.repo, branch=branch, session=f"host-{branch}:{branch}@mgr",
                              registered_at=lq._iso(registered_at), registered_by="old@copy")
        if unbound_tip:
            reg.registered_unbound_by, reg.registered_unbound_at = "new@copy", lq._iso(registered_at)
            reg.registered_unbound_tip = tip if unbound_tip == "tip" else unbound_tip
        self.manager_store.put_registration(reg, f"register {branch}")
        return s, tip

    def test_the_queue_enforces_unbound_registrations_written_since_the_cutoff(self) -> None:
        cutoff = time.time() - 3600
        _, before = self.old_copy_registration("before", cutoff - 60)
        _, after = self.old_copy_registration("after", cutoff + 60)
        q = self.make_queue(require_review=False, remote_notify=None, use_lease=True, enforce_unbound_since=cutoff)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [before], "written before the cutoff: lands as today")
        self.assertEqual(q.state["waiting_for_review"], {"after": after}, "an old copy's, after it: waits")
        self.assertIsNone(self.bounce("after", after), "neither merged nor bounced")
        told = [m for m in self.sent("host-after:after@mgr") if "waits for a review" in m]
        self.assertEqual(len(told), 1)
        self.assertIn("not registered with --allow-unbound", told[0])
        self.assertIn(f"review --branch after --sha {after}", told[0])
        q.lease_sha, q.lease_renewed_at = None, float("-inf")
        q.acquire_lease()
        health = "\n".join(lq.queue_health(self.manager_store, time.time()))
        self.assertIn(f"unbound registrations written since {lq._iso(cutoff)} land only when registered unbound, "
                      "at the recorded tip", health)

    def test_without_the_option_nothing_is_enforced_and_with_all_everything_is(self) -> None:
        old = time.time() - 30 * 86400
        _, tip = self.old_copy_registration("old", old)
        q = self.make_queue("all", require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertFalse(q.step())
        self.assertEqual(q.state["waiting_for_review"], {"old": tip}, "all: even an old registration waits")
        q = self.make_queue("none", require_review=False, remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip], "absent: lands as today")
        self.assertIsNone(lq.enforce_unbound_since(None))
        self.assertEqual(lq.enforce_unbound_since("all"), float("-inf"))
        self.assertEqual(lq.enforce_unbound_since("2026-12-13T00:00:00Z"), lq._parse_iso("2026-12-13T00:00:00Z"))
        with self.assertRaisesRegex(lq.LandQueueError, "--enforce-unbound-since takes"):
            lq.enforce_unbound_since("tomorrow")

    def test_a_registration_made_unbound_lands_only_its_recorded_tip(self) -> None:
        s, tip = self.old_copy_registration("free", time.time(), unbound_tip="tip")
        q = self.make_queue(require_review=False, remote_notify=None, enforce_unbound_since=float("-inf"))
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [tip])
        self.run_git(s, "pull", "-q", "--no-rebase", "--no-edit", "origin", "agents")  # R2
        later = self.push(s, ("later.rs", "fn later\n"), reviewed=False)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [tip], "a push past the recorded tip waits")
        self.assertEqual(q.state["waiting_for_review"], {"free": later})
        self.assertIsNone(self.bounce("free", later))

    def test_a_pending_record_round_trips_and_an_unknown_state_is_invalid(self) -> None:
        reg = lq.Registration(repo="r", branch="cdef", session="", state="pending", reviewed_sha="a" * 40,
                              reviewed_by=self.REVIEWER, reviewed_at=lq._iso(time.time()),
                              review_expires=lq._iso(time.time() + 3600), registered_unbound_tip="b" * 40,
                              registered_unbound_at=lq._iso(time.time()))
        self.assertIsNone(reg.problem())
        self.assertEqual(lq.Registration.from_toml(reg.to_toml()), reg)
        self.assertIn('state = "pending"', reg.to_toml())
        for bad in ("bogus", "Active", ""):
            with self.subTest(bad):
                other = dataclasses.replace(reg, state=bad)
                self.assertIn("is not one of active, pending, closed, expired", other.problem())
                with self.assertRaisesRegex(lq.LandQueueError, "malformed registration: state"):
                    lq.Registration.from_toml(other.to_toml())
        self.assertIn("registered_unbound_tip", dataclasses.replace(reg, registered_unbound_tip="abc").problem())


CLASSES = (Review492Tests, RegisterUnboundTests, Transition492Tests, Revoke492Tests, MergeTree492Tests, Records492Tests, Batch492Tests, Hook493Tests, Store502Tests,
           Lease503Tests, Notice505Tests, Protected506Tests, Mode507Tests, Shallow507Tests, Submodule508Tests)


def load_tests(loader: unittest.TestLoader, tests: unittest.TestSuite, pattern: str | None) -> unittest.TestSuite:
    """Only this module's own tests: the harness's base class carries test_land_queue.py's."""

    suite = unittest.TestSuite()
    for cls in CLASSES:
        for name in sorted(n for n in vars(cls) if n.startswith("test_")):
            suite.addTest(cls(name))
    return suite


if __name__ == "__main__":
    unittest.main()
