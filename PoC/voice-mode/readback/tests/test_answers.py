# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The answer-pattern parser (answers.py): every form of Voice-Read-Back.md
§ Answering a Read-Back, near misses, ambiguity, and apply().

No doubles: the parser is pure, and every test feeds it a transcript and a
ReadBack built here.
"""

import pytest

import answers as A

TASK = A.ReadBack("t", "Add a BM25 fallback to the ACP bridge and store vectors in sqlite-vec.",
                  (A.Correction("bee and 25", "BM25", 0.82), A.Correction("a seep bridge", "ACP bridge"),
                   A.Correction("sequel light vec", "sqlite-vec", 0.71)), "", (), "task")
REVIEW = A.ReadBack("r", "The retry loop never ends. Rename the helper. Log the error.", (), "3 items",
                    (A.Anchor(0, "src/fetch.rs:40"), A.Anchor(1, "src/fetch.rs:72"), A.Anchor(2, "src/fetch.rs:118")),
                    "session_input")
ONE_ITEM = A.ReadBack("o", "Use waitForReadBack here.", (A.Correction("wait for read back", "waitForReadBack"),), "",
                      (A.Anchor(0, "a.ts:3"),), "session_input")
PLAIN = A.ReadBack("p", "the cat sat on the mat", (), "", (), "task")


def parse(t, rb=TASK, **cfg):
    return A.parse(t, rb, A.Config(**cfg) if cfg else A.Config())


# -- OK and its synonyms --

@pytest.mark.parametrize("t", ["OK", "OK.", "okay", "Okay!", "O.K.", "yes", "Yes.", "correct", "Go ahead.",
                               "Yes, go ahead.", "OK go ahead please", "Correct, thanks.", "Okay, thank you.",
                               "yes yes", "  ok  "])
def test_confirm(t, testlog):
    r = parse(t)
    testlog(t, r)
    assert isinstance(r, A.Confirm)


@pytest.mark.parametrize("t", ["yeah", "sounds good", "please", "thanks", "OK, and add a test", "yes and no",
                               "okay cool", "send", "send it to Bob", "Send it.", "go",
                               "go ahead and add a test"])
def test_confirm_near_misses_never_commit(t, testlog):
    r = parse(t)
    testlog(t, r)
    assert not isinstance(r, A.Confirm)


def test_configured_synonyms(testlog):
    assert isinstance(parse("go ahead", confirm_words=("ok", "go ahead")), A.Confirm)
    assert not isinstance(parse("yes", confirm_words=("ok", "go ahead")), A.Confirm)
    assert isinstance(parse("Okay", confirm_words=("ok",)), A.Confirm)


# -- cancel --

@pytest.mark.parametrize("t", ["Cancel", "cancel that.", "Cancel it", "Never mind", "nevermind", "Forget it.",
                               "Abort", "No, cancel.", "Cancel please"])
def test_cancel(t, testlog):
    assert isinstance(parse(t), A.Cancel)


@pytest.mark.parametrize("t", ["Cancel the build", "don't cancel", "cancellation"])
def test_cancel_near_misses(t, testlog):
    r = parse(t)
    testlog(t, r)
    assert not isinstance(r, A.Cancel)


# -- replacements --

def test_not_x_y(testlog):
    r = parse("Not ACP bridge, ACP adapter.")
    assert r == A.Replace("ACP bridge", 27, 37, "ACP adapter", "not")
    assert parse("No, not BM25, FTS5.") == A.Replace("BM25", 6, 10, "FTS5", "not")
    assert parse("not BM25 but FTS5") == A.Replace("BM25", 6, 10, "FTS5", "not")
    assert parse("Not BM25, it's FTS5") == A.Replace("BM25", 6, 10, "FTS5", "not")


def test_not_x_y_finds_the_target_ignoring_case_spacing_punctuation(testlog):
    r = parse("not sqlite vec, qdrant")
    assert isinstance(r, A.Replace) and r.target == "sqlite-vec" and r.replacement == "qdrant"
    assert parse("not bm 25, fts5").target == "BM25"


def test_not_x_y_without_the_comma(testlog):
    # STT may drop the comma: the split whose X is in the text, preferring a marked word
    r = parse("not ACP bridge ACP adapter")
    testlog(r)
    assert isinstance(r, A.Replace) and r.target == "ACP bridge" and r.replacement == "ACP adapter"
    assert parse("not BM25 FTS5") == A.Replace("BM25", 6, 10, "FTS5", "not")


def test_change_x_to_y(testlog):
    assert parse("Change BM25 to FTS5.") == A.Replace("BM25", 6, 10, "FTS5", "change")
    r = parse("change the ACP bridge to the ACP adapter")
    assert r.target == "the ACP bridge" and r.replacement == "the ACP adapter"
    r = parse("Replace sqlite-vec with Qdrant")
    assert r.target == "sqlite-vec" and r.replacement == "Qdrant"
    r = parse("Yes, but change BM25 to FTS5")
    assert r.target == "BM25"


def test_change_with_to_inside_x(testlog):
    # "to" occurs again in Y: the split whose X is in the text
    r = parse("change vectors in sqlite-vec to vectors to Qdrant")
    testlog(r)
    assert isinstance(r, A.Replace) and r.target == "vectors in sqlite-vec" and r.replacement == "vectors to Qdrant"
    # "fallback" and "fallback to the" both occur: two readings
    assert isinstance(parse("change fallback to the to fallback into"), A.Ambiguous)


def test_its_y_replaces_the_last_marked_word(testlog):
    assert parse("It's sqlite-vss.") == A.Replace("sqlite-vec", 59, 69, "sqlite-vss", "its")
    assert parse("it is pgvector").target == "sqlite-vec"
    assert parse("its pgvector").target == "sqlite-vec"
    assert parse("No, it's pgvector").replacement == "pgvector"


def test_its_without_a_marked_word(testlog):
    r = parse("It's pgvector", PLAIN)
    assert isinstance(r, A.NoMatch) and "marked" in r.reason


@pytest.mark.parametrize("t", ["It's fine", "it's correct", "It's OK.", "it's right", "it's good"])
def test_its_approval_is_ambiguous(t, testlog):
    r = parse(t)
    testlog(t, r)
    assert isinstance(r, A.Ambiguous) and r.form == "its"


def test_replacement_target_not_in_the_text(testlog):
    r = parse("Not option C, option D.")
    assert isinstance(r, A.NoMatch) and "not in the read-back" in r.reason
    assert isinstance(parse("Change Qdrant to Milvus"), A.NoMatch)
    assert isinstance(parse("change it"), A.NoMatch)
    assert isinstance(parse("not now"), A.NoMatch)


def test_replacement_target_twice_is_ambiguous_unless_one_is_marked(testlog):
    r = parse("change the to a", PLAIN)
    testlog(r)
    assert isinstance(r, A.Ambiguous)
    marked = A.ReadBack("m", "ACP calls ACP", (A.Correction("a seep", "ACP", 0.9, span=(10, 13)),))
    r = parse("not ACP, ACPX", marked)
    assert isinstance(r, A.Replace) and (r.start, r.end) == (10, 13)


# -- spelling --

@pytest.mark.parametrize("t,spelled", [
    ("Spell it: B M two five", "BM25"),
    ("spell it B, M, 2, 5.", "BM25"),
    ("Spell it: BM25", "BM25"),
    ("spell it: BM 25", "BM25"),
    ("Spell it: S Q L I T E dash V S S.", "SQLITE-VSS"),
    ("Spell it: lower case s q l i t e dash v s s", "sqlite-vss"),
    ("spell it: lowercase f o o underscore b a r", "foo_bar"),
    ("Spell it: T L R underscore one.", "TLR_1"),
    ("Spell it: V R B dot M D.", "VRB.MD"),
    ("It's spelled: L D G R.", "LDGR"),
    ("spell it: capital A b c", "ABC"),
    ("spell it: double O seven", "OO7"),
    ("spell it: twenty five", "25"),
    ("spell it: fifteen", "15"),
])
def test_spelling(t, spelled, testlog):
    r = parse(t)
    testlog(t, r)
    assert r == A.Spell("sqlite-vec", 59, 69, spelled)


@pytest.mark.parametrize("t", ["Spell it.", "spell it: the cat", "spell", "spelling bee"])
def test_spelling_near_misses(t, testlog):
    r = parse(t)
    testlog(t, r)
    assert not isinstance(r, A.Spell)


def test_spelling_without_a_marked_word(testlog):
    assert isinstance(parse("spell it B M", PLAIN), A.NoMatch)


# -- item operations --

@pytest.mark.parametrize("t,item", [("Drop the second one.", 1), ("drop the last one", 2), ("Remove the first one", 0),
                                    ("Delete item three.", 2), ("skip the second item", 1), ("drop number 2", 1),
                                    ("drop the 3rd one", 2), ("drop the second to last one", 1),
                                    ("OK, but drop the last one.", 2), ("No, drop the first one", 0)])
def test_drop_item(t, item, testlog):
    assert parse(t, REVIEW) == A.DropItem(item)


@pytest.mark.parametrize("t,item,line,about", [
    ("The last one is about line 140.", 2, 140, None),
    ("the first one is about line 38", 0, 38, None),
    ("The second one is on line 60", 1, 60, None),
    ("the second one is about line one hundred and forty", 1, 140, None),
    ("Move the second one to line 75.", 1, 75, None),
    ("The second one is about the backoff helper.", 1, None, "the backoff helper"),
])
def test_reanchor_item(t, item, line, about, testlog):
    assert parse(t, REVIEW) == A.ReanchorItem(item, line, about)


def test_item_ambiguity_and_range(testlog):
    assert isinstance(parse("Drop that one.", REVIEW), A.Ambiguous)
    assert parse("Drop that one.", ONE_ITEM) == A.DropItem(0)
    r = parse("Drop the fifth one.", REVIEW)
    assert isinstance(r, A.NoMatch) and "item 5 of 3" in r.reason
    r = parse("Drop the second one.", TASK)
    assert isinstance(r, A.NoMatch) and "without items" in r.reason
    assert isinstance(parse("Drop it.", REVIEW), A.NoMatch)
    assert isinstance(parse("drop the database", REVIEW), A.NoMatch)


# -- scratch that --

def test_scratch(testlog):
    assert parse("Scratch that. Add a test for the ACP bridge.") == A.Scratch("Add a test for the ACP bridge")
    assert parse("scratch that, raise it to 1024") == A.Scratch("raise it to 1024")
    assert parse("Scratch that.") == A.Scratch(None)
    assert parse("Strike that: use FTS5") == A.Scratch("use FTS5")
    assert not isinstance(parse("scratch the cat"), A.Scratch)


# -- no match --

@pytest.mark.parametrize("t", ["", "   ", "Make it shorter.", "add a retry", "um", "the ACP bridge"])
def test_no_match(t, testlog):
    assert isinstance(parse(t), A.NoMatch)


def test_results_are_typed_and_serialisable(testlog):
    d = parse("Change BM25 to FTS5").to_dict()
    assert d == {"kind": "replace", "target": "BM25", "start": 6, "end": 10, "replacement": "FTS5", "form": "change"}
    assert A.Confirm().to_dict() == {"kind": "confirm"}


# -- apply --

def test_apply_replace_keeps_later_marks(testlog):
    rb = A.apply(TASK, parse("change BM25 to FTS5"))
    testlog(rb)
    assert rb.corrected == "Add a FTS5 fallback to the ACP bridge and store vectors in sqlite-vec."
    assert [c.corrected_text for c in rb.corrections] == ["ACP bridge", "sqlite-vec"]
    assert parse("It's pgvector", rb).target == "sqlite-vec"


def test_apply_spell_drop_reanchor_scratch(testlog):
    assert A.apply(TASK, parse("spell it B M two five")).corrected.endswith("in BM25.")
    rb = A.apply(REVIEW, parse("drop the first one", REVIEW))
    assert [(a.item, a.ref) for a in rb.anchors] == [(0, "src/fetch.rs:72"), (1, "src/fetch.rs:118")]
    rb = A.apply(REVIEW, parse("the last one is about line 140", REVIEW))
    assert rb.anchors[2].ref == "src/fetch.rs:140"
    rb = A.apply(REVIEW, parse("the second one is about the helper", REVIEW))
    assert rb.anchors[1].ref == "the helper"
    assert A.apply(TASK, A.Scratch("new")).corrected == "new"
    assert A.apply(TASK, A.Confirm()) is TASK


def test_words_to_int(testlog):
    assert A.words_to_int(["140"]) == 140
    assert A.words_to_int("one hundred and forty".split()) == 140
    assert A.words_to_int("a hundred forty".split()) == 140
    assert A.words_to_int("two thousand".split()) == 2000
    assert A.words_to_int(["and"]) is None and A.words_to_int(["cat"]) is None


CALL = A.ReadBack("c", "Go with option B and keep LedgerWriter single-threaded.",
                  (A.Correction("ledger writer", "LedgerWriter", 0.88),), "Decision for the ledger-sync call.", (),
                  "call_decision")


@pytest.mark.xfail(strict=True, reason=(
    "issues/2026-11-30-the-read-back-parser-applies-a-replacement-that-changes-nothing.org: a replacement "
    "whose new words are the words it replaces is returned as a Replace; Voice-Read-Back.md, Answering a "
    "Read-Back, asks about it instead. The fix flips this test"))
@pytest.mark.parametrize("t, rb", [("It's LedgerWriter.", CALL), ("Change LedgerWriter to LedgerWriter.", CALL),
                                   ("not sqlite-vec, sqlite-vec", TASK)])
def test_a_replacement_that_changes_nothing_is_asked_about(t, rb, testlog):
    r = parse(t, rb)
    testlog(t, r)
    assert not isinstance(r, (A.Replace, A.Confirm)), "a no-op replacement was taken as an answer"


@pytest.mark.xfail(strict=True, reason=(
    "issues/2026-11-30-the-read-back-parser-applies-a-replacement-that-changes-nothing.org: apply() keeps the "
    "old `understood` sentence after a replacement; Voice-Read-Back.md, Answering a Read-Back, has the next "
    "read-back name the change. The fix flips this test"))
def test_the_next_read_back_names_the_change(testlog):
    r = parse("not sqlite-vec, Qdrant")
    rb = A.apply(TASK, r)
    testlog("not sqlite-vec, Qdrant", rb)
    assert isinstance(r, A.Replace) and "Qdrant" in rb.corrected, "vacuity: the replacement applied"
    assert "Qdrant" in rb.understood, "the spoken sentence does not name the change"
