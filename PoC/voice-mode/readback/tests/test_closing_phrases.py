# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The closing-phrase detector (closing_phrases.py): each rule of
Voice-Read-Back.md § Closing phrases, the precedence, the trailing
"it"/"this", phrases inside dictated text, and the configuration check.

No doubles: the detector is pure. Each test builds a dictation the way an
ideal STT and VAD would report it (`utter`): timed words, 0.3 s per word,
and the speech spans between the scripted pauses, so the expected outcome
follows from the spec's rules alone.

The rule tests run at pause 400 ms and hold 800 ms (RULE_TIMING), the
values they were written for before VUC-R6 moved the defaults to 200 /
1200: the rules do not depend on the values, and these keep every case
(a 900 ms gap past the hold, a 550 ms one that is a hold but not a pause)
meaningful. The defaults themselves, and their pause and hold edges, are
tested on Config() directly.
"""

import pytest

import closing_phrases as C

WORD = 0.3  # seconds per word in the synthetic dictations
RULE_TIMING = {"end_command_pause_ms": 400, "end_command_hold_ms": 800}


def utter(*parts):
    """Words and speech spans from ("text", pause_after_ms, "text", ...):
    each text is spoken continuously, each number is a silence."""
    words, spans, t = [], [], 0.0
    for p in parts:
        if isinstance(p, (int, float)):
            t += p / 1000
            continue
        start = t
        for w in p.split():
            words.append(C.Word(w, t, t + WORD))
            t += WORD
        spans.append((start, t))
    return words, spans


def decide(*parts, **cfg):
    """The decision on a scripted dictation, at RULE_TIMING unless `cfg` says otherwise."""
    words, spans = utter(*parts)
    return C.decide_spans(words, spans, C.Config(**{**RULE_TIMING, **cfg}))


def decide_default(*parts):
    """The decision with the default configuration (no timing given)."""
    words, spans = utter(*parts)
    return C.decide_spans(words, spans, C.Config())


# -- normalization and the configuration check on load --

def test_normalize(testlog):
    assert C.normalize("That's it.") == ["that's", "it"]
    assert C.normalize("Go ahead, right-away!") == ["go", "ahead", "right", "away"]
    assert C.normalize("That’s IT") == ["that's", "it"]
    testlog("ok")


def test_defaults_are_the_spec_configuration(testlog):
    cfg = C.Config()
    assert cfg.end_command_pause_ms == 200 and cfg.end_command_hold_ms == 1200 and cfg.override_phrases
    assert cfg.end_commands == ("go", "go ahead", "done", "that's it")
    assert len(cfg.immediate_phrases) == 5 and len(cfg.review_phrases) == 5
    assert len(cfg.table) == 14
    testlog(cfg)


def test_a_phrase_in_two_lists_is_refused_on_load(testlog):
    with pytest.raises(C.ConfigError, match="two lists") as e:
        C.Config(immediate_phrases=C.DEFAULT_IMMEDIATE_PHRASES + ("Go ahead.",))
    testlog(e.value)
    with pytest.raises(C.ConfigError, match="two lists"):
        C.Config.load({"review_phrases": ["done"]})


def test_a_phrase_that_starts_another_is_allowed(testlog):
    cfg = C.Config.load({"end_commands": ["go", "go ahead"], "immediate_phrases": ["go ahead right away"]})
    assert cfg.match(["go"])[0] == "end" and cfg.match(["go", "ahead", "right", "away"])[0] == "go_ahead_now"
    testlog(cfg.table)


@pytest.mark.parametrize("bad", [{"end_command_pause_ms": 0}, {"end_command_hold_ms": -5},
                                 {"end_command_hold_ms": 0.8}, {"end_command_pause_ms": True},
                                 {"end_commands": "go"}, {"end_commands": ["go", ""]}, {"review_phrases": [3]}])
def test_bad_configuration_is_refused(bad, testlog):
    with pytest.raises(C.ConfigError) as e:
        C.Config.load(bad)
    testlog(bad, e.value)


def test_load_ignores_other_readback_keys(testlog):
    cfg = C.Config.load({"spoken": "auto", "end_silence_ms": 1500, "end_command_pause_ms": 300})
    assert cfg.end_command_pause_ms == 300 and cfg.end_command_hold_ms == 1200
    testlog(cfg.end_command_pause_ms)


# -- each kind, and what the decision carries --

@pytest.mark.parametrize("phrase,kind", [
    ("go", "end"), ("go ahead", "end"), ("done", "end"), ("that's it", "end"),
    ("go ahead right away", "go_ahead_now"), ("go ahead without confirmation", "go_ahead_now"),
    ("go ahead without confirming", "go_ahead_now"), ("do it right away", "go_ahead_now"),
    ("no need to confirm", "go_ahead_now"),
    ("ask for confirmation before sending", "confirm_first"), ("ask for confirmation before executing", "confirm_first"),
    ("ask for confirmation first", "confirm_first"), ("ask me before sending", "confirm_first"),
    ("confirm with me first", "confirm_first")])
def test_each_default_phrase_ends_with_its_kind(phrase, kind, testlog):
    d = decide("fix the retry loop in the fetcher", 600, phrase)
    testlog(phrase, d)
    assert d.kind == kind and d.phrase == phrase
    assert d.text == "fix the retry loop in the fetcher"


def test_decision_time_is_the_phrase_end_plus_the_hold(testlog):
    d = decide("rename the helper", 500, "done")
    phrase_end = 3 * WORD + 0.5 + WORD
    testlog(d)
    assert d.phrase_end == pytest.approx(phrase_end)
    assert d.decision_time == pytest.approx(phrase_end + 0.8)
    assert d.phrase_start == pytest.approx(3 * WORD + 0.5)


def test_override_phrases_false_makes_them_plain_ends(testlog):
    d = decide("ship it", 600, "ask me before sending", override_phrases=False)
    e = decide("ship it", 600, "go ahead right away", override_phrases=False)
    testlog(d, e)
    assert d.kind == "end" and d.phrase == "ask me before sending"
    assert e.kind == "end" and e.phrase == "go ahead right away"


# -- rule 1: alone at the end --

@pytest.mark.parametrize("tail", ["go ahead now", "please go ahead", "go ahead with option B", "done already",
                                  "that's it for the parser", "ask me before sending them", "do it right away please"])
def test_extra_words_make_the_words_text(tail, testlog):
    d = decide("the retry loop is wrong", 600, tail)
    testlog(tail, d)
    assert d.kind == C.NONE
    assert d.text.endswith(tail)


def test_a_phrase_inside_a_sentence_is_text(testlog):
    d = decide("let's go ahead with option B and then rename the helper")
    testlog(d)
    assert d.kind == C.NONE


# -- rule 2: after a pause of at least pause_ms --

@pytest.mark.parametrize("gap,kind", [(0, C.NONE), (150, C.NONE), (399, C.NONE), (400, "end"), (650, "end")])
def test_the_pause_before_the_phrase(gap, kind, testlog):
    d = decide("rename the helper", gap, "go ahead")
    testlog(gap, d)
    assert d.kind == kind


@pytest.mark.parametrize("gap,kind", [(150, C.NONE), (199, C.NONE), (200, "end"), (650, "end")])
def test_the_default_pause_is_200_ms(gap, kind, testlog):
    d = decide_default("rename the helper", gap, "go ahead")
    testlog(gap, d)
    assert d.kind == kind


def test_the_pause_value_is_configurable(testlog):
    assert decide("rename the helper", 250, "done", end_command_pause_ms=200).kind == "end"
    assert decide("rename the helper", 250, "done", end_command_pause_ms=300).kind == C.NONE
    testlog("ok")


def test_the_start_of_the_dictation_counts_as_a_pause(testlog):
    d = decide("done")
    testlog(d)
    assert d.kind == "end" and d.text == ""


# -- rule 3: no speech for hold_ms --

@pytest.mark.parametrize("gap,kind", [(300, C.NONE), (799, C.NONE), (800, "end"), (1500, "end")])
def test_the_hold_after_the_phrase(gap, kind, testlog):
    d = decide("rename the helper", 600, "done", gap, "and also log the error")
    testlog(gap, d)
    assert d.kind == kind
    if kind == "end":
        assert d.text == "rename the helper"  # the speech after the end is not part of the dictation


@pytest.mark.parametrize("gap,kind", [(800, C.NONE), (1199, C.NONE), (1200, "end"), (1500, "end")])
def test_the_default_hold_is_1200_ms(gap, kind, testlog):
    d = decide_default("rename the helper", 600, "done", gap, "and also log the error")
    testlog(gap, d)
    assert d.kind == kind
    if kind == "end":
        assert d.decision_time == pytest.approx(d.phrase_end + 1.2)


def test_a_passed_hold_makes_earlier_words_text(testlog):
    # "go" then a hold-long silence, then "ahead": "go" alone ends at its hold; the
    # tail of a later hold never reaches back across a hold already passed.
    d = decide("rename the helper", 600, "go", 900, "ahead")
    assert d.kind == "end" and d.closing_words == "go"
    # "the parser" then a hold, then "done" after a short pause: "done" has no pause of
    # its own, but the hold's silence before it is one.
    e = decide("rename the parser", 1000, "done")
    assert e.kind == "end" and e.text == "rename the parser"
    testlog(d, e)


def test_a_hold_that_is_not_a_pause_does_not_start_a_phrase(testlog):
    # pause 600 > hold 500: a 550 ms silence is a hold but not a pause.
    d = decide("rename the helper", 550, "done", end_command_pause_ms=600, end_command_hold_ms=500)
    testlog(d)
    assert d.kind == C.NONE


# -- precedence: longest match, nothing decided before the hold --

@pytest.mark.parametrize("gap", [0, 300, 700])
def test_go_ahead_then_right_away_within_the_hold_is_go_ahead_now(gap, testlog):
    d = decide("deploy the fix", 600, "go ahead", gap, "right away")
    testlog(gap, d)
    assert d.kind == "go_ahead_now" and d.phrase == "go ahead right away"
    assert d.text == "deploy the fix"
    assert d.decision_time == pytest.approx(d.phrase_end + 0.8)


@pytest.mark.parametrize("gap", [800, 1500])
def test_go_ahead_then_right_away_after_the_hold_is_the_plain_end(gap, testlog):
    d = decide("deploy the fix", 600, "go ahead", gap, "right away")
    testlog(gap, d)
    assert d.kind == "end" and d.phrase == "go ahead"
    assert d.phrase_end == pytest.approx(3 * WORD + 0.6 + 2 * WORD)


def test_go_ahead_without_confirmation_over_go_ahead(testlog):
    d = decide("deploy the fix", 600, "go ahead", 350, "without confirmation")
    testlog(d)
    assert d.kind == "go_ahead_now" and d.phrase == "go ahead without confirmation"


def test_go_then_ahead_within_the_hold_is_go_ahead(testlog):
    d = decide("deploy the fix", 600, "go", 450, "ahead")
    testlog(d)
    assert d.phrase == "go ahead" and d.closing_words == "go ahead"


def test_the_shorter_tail_wins_when_the_longer_is_not_a_phrase(testlog):
    # "done" after a pause, at the end of a run that started with text: the tail
    # "the parser done" is not a phrase, "done" is.
    d = decide("rename", 600, "the parser", 450, "done")
    testlog(d)
    assert d.kind == "end" and d.text == "rename the parser"


# -- the trailing "it" or "this" --

@pytest.mark.parametrize("said,phrase,kind", [
    ("ask me before sending it", "ask me before sending", "confirm_first"),
    ("ask for confirmation before sending this", "ask for confirmation before sending", "confirm_first"),
    ("go ahead without confirming it", "go ahead without confirming", "go_ahead_now"),
    ("go ahead it", "go ahead", "end"),
    ("that's it this", "that's it", "end")])
def test_a_trailing_it_or_this(said, phrase, kind, testlog):
    d = decide("merge the branch", 600, said)
    testlog(said, d)
    assert d.kind == kind and d.phrase == phrase and d.closing_words == said


@pytest.mark.parametrize("said", ["ask me before sending it it", "ask me before sending these", "it go ahead",
                                  "go ahead that"])
def test_only_one_trailing_it_or_this(said, testlog):
    d = decide("merge the branch", 600, said)
    testlog(said, d)
    assert d.kind == C.NONE


# -- in-text phrases --

@pytest.mark.parametrize("parts", [
    ("we can", 500, "go ahead with option B", 900, "and keep the writer single threaded"),
    ("ask for confirmation before sending the invoices is a rule we have",),
    ("the migration is", 450, "done", 300, "but the tests still fail"),
    ("tell them to", 600, "go ahead", 500, "and merge it once CI is green"),
    ("we should do it right away if possible", 1200, "and update the changelog"),
    ("no need to confirm the small ones", 1000, "only the invoices"),
])
def test_phrase_words_inside_dictated_text(parts, testlog):
    d = decide(*parts)
    testlog(parts, d)
    assert d.kind == C.NONE


# -- the stream form: a newer transcript at each hold --

def test_decide_stream_uses_each_holds_words(testlog):
    words, spans = utter("rename the helper", 900, "done")
    cfg = C.Config(**RULE_TIMING)
    pauses = C.spans_to_silences(spans, cfg.pause_secs)
    holds = C.spans_to_silences(spans, cfg.hold_secs)
    seen = []

    def words_for(i):
        seen.append(i)
        # the first hold's transcript does not reach "done" yet
        return [w for w in words if w.start < holds[i].start + 0.01]

    d = C.decide_stream(holds, pauses, words_for, cfg)
    testlog(seen, d)
    assert seen == [0, 1] and d.kind == "end" and d.hold_index == 1


def test_spans_to_silences(testlog):
    s = C.spans_to_silences([(0, 1), (1.3, 2), (3, 4)], 0.3, stream_end=4.2)
    assert s == [C.Silence(1, 1.3), C.Silence(2, 3)]
    assert C.spans_to_silences([(0, 1)], 0.3)[-1] == C.Silence(1, None)
    testlog(s)


def test_no_phrase_keeps_every_word(testlog):
    d = decide("rename the helper", 900, "and log the error")
    testlog(d)
    assert d.kind == C.NONE and d.text == "rename the helper and log the error" and d.decision_time is None


def test_whisper_style_timestamps_give_the_silence_to_the_next_word(testlog):
    # Whisper starts each word where the previous one ended, so a word after a silence
    # spans it ("Go" 1.74-2.96 s for speech at 2.76-3.34 s); placement by the word's end
    # still puts it after the silence.
    words, spans = utter("restart the failed import job", 1000, "go ahead", 650, "right away")
    lopsided = [C.Word(w.text, words[i - 1].end if i else 0.0, w.end) for i, w in enumerate(words)]
    d = C.decide_spans(lopsided, spans, C.Config(end_command_pause_ms=200, end_command_hold_ms=500))
    e = C.decide_spans(lopsided, spans, C.Config(end_command_pause_ms=200, end_command_hold_ms=800))
    testlog(d, e)
    assert d.kind == "end" and d.closing_words == "go ahead" and d.text == "restart the failed import job"
    assert e.kind == "go_ahead_now" and e.closing_words == "go ahead right away"
