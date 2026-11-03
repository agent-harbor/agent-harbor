# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The stability and difference rules of transcripts.py, on transcripts
like the ones gpu-server-002's faster-whisper wrote for the bench's `say`
questions (2026-11-03). Pure functions: no doubles."""

from transcripts import DIFFERS, EXTENDS, SAME, change, normalize, stable, words

# Partials of "Which branch is the platform repo on?" every 0.5 s on m4, in order.
BRANCH = ["Which branch is the plant?", "Which branch is the platform?", "Which branch is the platform repo on?"]


def test_normalize_drops_case_punctuation_apostrophes_and_fillers():
    assert normalize("Um, Which branch is the platform-repo's on?") == "which branch is the platform repos on"
    assert words("uh hmm") == []
    assert normalize("AH, which repo?") == "ah which repo"  # "AH" is Agent Harbor, not a filler


def test_a_revised_partial_is_not_stable_and_growth_is():
    assert not stable(BRANCH[:1])  # one partial: nothing to agree with
    assert not stable(BRANCH[:2])  # "plant" was revised to "platform"
    assert stable(BRANCH)  # the last only added words
    assert stable(["Which branch is the platform?", "which branch is the platform"])  # equal counts as growth


def test_stability_needs_enough_words_and_agree_partials():
    assert not stable(["Which", "Which branch"])  # two words
    assert stable(["Which", "Which branch"], min_words=2)
    texts = ["Which branch", "Which branch is the", "Which branch is the platform repo on"]
    assert stable(texts, agree=3)
    assert not stable(["Which branch is", "What branch is the", "What branch is the platform"], agree=3)
    assert not stable(["", "", ""])
    assert not stable(BRANCH, agree=0)


def test_same_ignores_normalization_and_split_words():
    assert change("Which branch is the platform repo on?", "which branch is the platform repo on") == SAME
    assert change("Which branch is the platform repo on?", "Um, which branch is the plat-form repo on") == SAME


def test_extends_when_the_user_went_on():
    assert change("Which branch is the platform repo", "Which branch is the platform repo on right now?") == EXTENDS


def test_any_changed_word_differs():
    assert change("Which branch is the platform repo on?", "Which branch is the infra repo on?") == DIFFERS
    assert change("Which branch is the platform repo on?", "Which branch is the platform repos on?") == DIFFERS
    # A final shorter than the partial: the partial had words that were not said.
    assert change("Which branch is the platform repo on now", "Which branch is the platform repo on") == DIFFERS
    assert change("", "Which branch?") == DIFFERS
