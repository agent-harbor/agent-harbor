# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brief's plain-language layer (plain.py; the operator's verdict
after the staged call's window 2, 2026-11-26: "both models are using a bit
too much technical jargon ... PR numbers, etc, are meaningless in this
context ... speak in terms of why the decision at hand matters and what it
consists of").

- `identifiers_in` finds what a voice should not read out unless asked:
  PR and issue numbers, commit hashes, file names and paths, task and
  question ids, configuration keys, host names.
- A brief may carry a Plain layer: the situation in plain words, why the
  decision matters, what each option means for the user, and the
  recommendation. It is validated (no identifiers, an entry for every
  option of the first question) and rendered first, as "In plain words".
- The Markdown checker accepts the section only first, and briefs without
  it are unchanged (the C1/C9 exports have none); template.py itself is not
  changed (its sha256 is pre-registered for VUC-C9).
- The talker summary leads with the plain words when the brief has them.

No doubles: the layer is plain functions over data.
"""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import plain as pl  # noqa: E402
import template as tpl  # noqa: E402


@pytest.mark.parametrize("text,found", [
    ("Infra PR 2492 has queued.", ["PR 2492"]),
    ("It is infra#2492 again.", ["infra#2492"]),
    ("See issue #17.", ["issue #17"]),
    ("Fixed in #17.", ["#17"]),
    ("It pins revision dcdab571c7d.", ["dcdab571c7d"]),
    ("Built by deploy.sh in PoC/voice-mode/talker.", ["deploy.sh", "PoC/voice-mode/talker"]),
    ("HA-Q1 waits on HA-M0 and Q59; the study's M12 cell.", ["HA-Q1", "HA-M0", "Q59", "M12"]),
    ("The setting x_text_decoding stays.", ["x_text_decoding"]),
    ("On gpu-server-002 and macbook-2009.", ["gpu-server-002", "macbook-2009"]),
    ("VUC-C9's last cell.", ["VUC-C9"]),
])
def test_identifiers_are_found(text, found):
    assert pl.identifiers_in(text) == found


@pytest.mark.parametrize("text", [
    "The study waits on one redeploy, and every half day costs the demo its test run.",
    "Option A waits about a day; option B is faster but done by hand.",
    "It has queued for 36 hours at 23:39, and 3 of 4 checks passed.",
    "If the main proxy dies, people stay logged in.",
])
def test_plain_words_have_no_identifiers(text):
    assert pl.identifiers_in(text) == []


def plain(**over):
    data = dict(situation="The voice server's update is stuck in a long test queue.",
                why_it_matters="Your study and the call demo both wait on it.",
                options=[pl.PlainOption("A", "You wait, and it goes in the approved way."),
                         pl.PlainOption("B", "Someone installs it by hand today, and the record catches up later.")],
                recommendation="Wait: nothing has failed, the delay is only the queue.")
    data.update(over)
    return pl.Plain(**data)


def brief():
    return tpl.Brief(title="T", kind="call_request", situation="Infra PR 2492 has queued.",
                     questions=[tpl.Question("How?", [tpl.Option("A", "Wait for infra#2492."),
                                                      tpl.Option("B", "deploy.sh by hand.")], "A", "Queue only.")],
                     facts={"figures": ["36 hours"]})


def test_a_plain_layer_is_rendered_first():
    md = pl.render(brief(), plain())
    assert tpl.section_titles(md)[0] == pl.PLAIN
    body = tpl.section_body(md, pl.PLAIN)
    assert "stuck in a long test queue" in body and "Why it matters:" in body
    assert "**A.** You wait" in body and "Recommended:" in body
    assert pl.check_markdown(md, "call_request") == []
    # The rest is template.render's brief, unchanged.
    assert pl.without_plain(md) == tpl.render(brief())


def test_a_plain_layer_with_identifiers_is_refused():
    problems = pl.validate(plain(why_it_matters="PR 2492 blocks M12."), brief())
    assert any("plain words name identifiers: PR 2492, M12" in p for p in problems)


def test_a_plain_layer_covers_every_option_of_the_first_question():
    problems = pl.validate(plain(options=[pl.PlainOption("A", "You wait.")]), brief())
    assert any("no plain meaning for option B" in p for p in problems)
    problems = pl.validate(plain(recommendation=" "), brief())
    assert any("no plain recommendation" in p for p in problems)


def test_briefs_without_a_plain_layer_are_unchanged():
    md = pl.render(brief(), None)
    assert md == tpl.render(brief())
    assert pl.check_markdown(md, "call_request") == []
    assert pl.plain_text(md) == ""
    # Invalid plain words are refused, not rendered.
    with pytest.raises(ValueError, match="identifiers"):
        pl.render(brief(), plain(situation="PR 2492 is stuck."))


def test_the_plain_section_is_accepted_only_first():
    md = pl.render(brief(), plain())
    section = pl.section(plain())
    moved = md.replace(section + "\n", "").replace("## Facts", section + "\n## Facts")
    assert pl.PLAIN in tpl.section_titles(moved)
    assert any("not first" in p for p in pl.check_markdown(moved, "call_request"))


def test_the_talker_summary_leads_with_the_plain_words():
    md = pl.render(brief(), plain())
    summary = pl.talker_summary("The written summary.", md)
    assert summary.startswith(pl.TALKER_PLAIN_HEADING)
    assert summary.index("stuck in a long test queue") < summary.index("The written summary.")
    assert "Option B means: Someone installs it by hand" in summary
    assert "**" not in summary  # spoken context: no Markdown
    # Without the layer, the summary is template.talker_summary's.
    plain_md = tpl.render(brief())
    assert pl.talker_summary("The written summary.", plain_md) == tpl.talker_summary("The written summary.", plain_md)
