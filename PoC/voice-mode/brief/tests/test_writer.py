# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brief writer (writer.py): what it sends to the model and what it
does with the replies.

- The writer never sees a situation's questions, keys or must_contain
  (preregistration/judging.md, "Who sees what").
- An urgent call's Why now carries the situation's reason, not the model's;
  a call request's brief has no Why now even if the model writes one.
- Expected questions (VUC-C9) are asked for and rendered after Questions;
  the writer is still never shown a pre-registered question, here checked
  for all 12 situations' prompts.
- "Option B" is accepted as the recommendation of option B.
- A talker summary over the token limit is asked for again, shorter, and
  one still over the limit after the retries is returned as over the limit,
  never cut.
- C9-4: the talker summary carries the brief's Expected questions with
  their answers, verbatim, and the token limit counts them.

Doubles, and why each is justified: the model is a scripted transport
(`Client(transport=...)`), because what is tested is the writer's handling
of given replies, which the real model at temperature 0 cannot be made to
produce on demand (a too-long summary, a stray why_now). The token count is
a word count for the same reason. The real model and tokenizer are
exercised by coverage.py's run, whose export check_coverage.py checks.
"""

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import template as tpl  # noqa: E402
import writer  # noqa: E402
from llm import Client  # noqa: E402

DEV = json.loads((HERE / "fixtures" / "dev-situation.json").read_text())["situations"][0]
PREREG = json.loads((HERE.parent / "preregistration" / "situations.json").read_text())["situations"]


def reply_body(content):
    return {"choices": [{"message": {"content": content}, "finish_reason": "stop"}], "usage": {}}


def brief_json(**over):
    data = {"title": "Runner spend", "situation": "gpu-cloud-7 costs $4.10 per hour.",
            "why_now": {"text": "Money is being spent.", "cost_of_waiting": "$4.10 per hour"},
            "questions": [{"question": "Keep the checkpoint?", "options": [
                {"label": "A", "description": "Copy it, then stop."}, {"label": "B", "description": "Stop now."}],
                "recommendation": "Option A", "reason": "Keeps the result."}],
            "expected_questions": [{"question": "What does it cost per hour?", "answer": "$4.10 per hour."}],
            "facts": {key: [] for key, _ in tpl.FACT_GROUPS}, "not_known": ["Whether it is any good."]}
    data["facts"]["figures"] = ["$4.10 per hour"]
    data.update(over)
    return json.dumps(data)


class Script:
    """A transport that returns the scripted replies in order and keeps every request."""

    def __init__(self, *contents):
        self.contents = list(contents)
        self.requests = []

    def __call__(self, body):
        self.requests.append(body)
        return reply_body(self.contents.pop(0))


def test_writer_input_has_no_questions_keys_or_title():
    for s in PREREG:
        seen = writer.writer_input(s)
        assert set(seen) == {"id", "kind", "urgency_reason", "input"}
        text = json.dumps(seen)
        assert '"questions"' not in text and '"must_contain"' not in text and '"key"' not in text
        # A key restates facts of the input (S11-Q1's is a phrase of it), so
        # only the question texts are checked for absence.
        for q in s["questions"]:
            assert q["text"] not in text


def test_the_brief_prompt_carries_the_record_but_no_question():
    script = Script(brief_json())
    writer.write_brief(Client(transport=script), DEV)
    sent = script.requests[0]["messages"][0]["content"]
    assert "gpu-cloud-7" in sent and "spend_running" in sent
    for q in DEV["questions"]:
        assert q["text"] not in sent and q["key"] not in sent
    body = script.requests[0]
    assert body["temperature"] == 0 and body["seed"] == 1234
    assert body["chat_template_kwargs"] == {"enable_thinking": False}
    assert "why_now" in body["response_format"]["json_schema"]["schema"]["required"]


def test_urgent_why_now_takes_the_situations_reason():
    brief, md, _ = writer.write_brief(Client(transport=Script(brief_json())), DEV)
    assert brief.why_now.reason == "spend_running"
    assert brief.questions[0].recommendation == "A"
    assert tpl.check_markdown(md, "urgent") == []


def test_call_request_drops_a_why_now_the_model_wrote():
    request = dict(DEV, kind="call_request", urgency_reason=None)
    script = Script(brief_json())
    brief, md, _ = writer.write_brief(Client(transport=script), request)
    assert brief.why_now is None and "## Why now" not in md
    assert "why_now" not in script.requests[0]["response_format"]["json_schema"]["schema"]["properties"]
    assert tpl.check_markdown(md, "call_request") == []


def test_an_invalid_brief_is_asked_for_once_more():
    bad = brief_json(questions=[])
    script = Script(bad, brief_json())
    brief, _, _ = writer.write_brief(Client(transport=script), DEV)
    assert len(script.requests) == 2 and brief.questions


def test_a_brief_still_invalid_after_the_retry_is_an_error():
    script = Script("not json", brief_json(questions=[]))
    try:
        writer.write_brief(Client(transport=script), DEV)
    except writer.LlmError as error:
        assert "no Questions" in str(error)
    else:
        raise AssertionError("an invalid brief was accepted")


def words(text):
    return len(text.split())


def test_summary_within_limit_is_taken_as_is(monkeypatch):
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 10)
    script = Script("short enough summary")
    summary, tokens, ok, attempts, _ = writer.write_summary(Client(transport=script), "# brief", "urgent", words)
    assert (summary, tokens, ok, attempts) == ("short enough summary", 3, True, 1)
    assert "urgent call" in script.requests[0]["messages"][0]["content"]


def test_summary_over_limit_is_written_again_shorter(monkeypatch):
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 5)
    script = Script("one two three four five six seven", "one two three")
    summary, tokens, ok, attempts, _ = writer.write_summary(Client(transport=script), "# brief", "call_request",
                                                            words)
    assert (summary, tokens, ok, attempts) == ("one two three", 3, True, 2)
    follow_up = script.requests[1]["messages"]
    assert follow_up[1]["role"] == "assistant" and "7 tokens" in follow_up[2]["content"]


def test_summary_still_over_limit_is_reported_not_cut(monkeypatch):
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 2)
    long = "a b c d e"
    script = Script(long, long, long)
    summary, tokens, ok, attempts, _ = writer.write_summary(Client(transport=script), "# brief", "call_request",
                                                            words)
    assert summary == long and tokens == 5 and not ok and attempts == writer.SHORTER_ATTEMPTS + 1


def test_fill_leaves_other_braces_alone():
    assert writer.fill("{a} {requestId}", a="x") == "x {requestId}"


def test_expected_questions_are_asked_for_and_rendered():
    script = Script(brief_json())
    brief, md, _ = writer.write_brief(Client(transport=script), DEV)
    schema = script.requests[0]["response_format"]["json_schema"]["schema"]
    assert "expected_questions" in schema["required"]
    assert "expected_questions" in script.requests[0]["messages"][0]["content"]
    assert [(e.question, e.answer) for e in brief.expected_questions] == [("What does it cost per hour?",
                                                                           "$4.10 per hour.")]
    assert tpl.check_markdown(md, "urgent", expected_questions_required=True) == []


def test_no_preregistered_question_reaches_the_writer_prompt():
    """All 12 situations: the prompt the writer sends holds none of the 60
    question texts (only writer_input() goes in; a key may restate a phrase
    of the record, as S11-Q1's does, so keys are not searched)."""
    for s in PREREG:
        script = Script(brief_json())
        writer.write_brief(Client(transport=script), dict(s, kind="urgent", urgency_reason="spend_running"))
        sent = script.requests[0]["messages"][0]["content"]
        assert '"questions"' not in sent and '"must_contain"' not in sent
        for q in s["questions"]:
            assert q["text"] not in sent


EQ_BRIEF = """# Call brief: x

## Situation

Something happened.

## Expected questions

- **Which branch?** Branch [b1].
- **How   long?** Not known.

## Facts

- a fact
"""


def test_talker_summary_appends_every_expected_question_verbatim():
    out = tpl.talker_summary("  The summary.  ", EQ_BRIEF)
    assert out == ("The summary.\n\n" + tpl.TALKER_EXPECTED_HEADING + "\nWhich branch? Branch [b1].\n"
                   "How long? Not known.")


def test_talker_summary_without_expected_questions_is_the_summary():
    assert tpl.talker_summary(" The summary. ", "# brief\n\n## Situation\n\nx\n") == "The summary."


def test_the_limit_counts_the_expected_questions(monkeypatch):
    """A summary that fits alone but not with the appendix is written again."""
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 16)  # the appendix is 13 words
    script = Script("one two three four five six", "one two")
    summary, tokens, ok, attempts, _ = writer.write_summary(Client(transport=script), EQ_BRIEF, "call_request",
                                                            words)
    assert attempts == 2 and ok and summary.startswith("one two\n\n") and "Which branch? Branch [b1]." in summary
    assert tokens == words(summary)


def test_run3_talker_items_with_expected_questions_fit_the_limit():
    """C9-4 on the 12 committed run-3 briefs: every talker item, with the
    Expected questions appended, is within SUMMARY_TOKEN_LIMIT, counted with
    the talker's own tokenizer exactly as the talker prefills the item (the
    real tokenizer, not a double: this is the measured figure)."""
    sys.path.insert(0, str(HERE.parent.parent / "conductor"))
    import talker_prompts
    from tokens import TalkerTokenizer, talker_item

    run3 = json.loads((HERE.parent / "results" / "2026-11-24-c9-run3.json").read_text())["part_a"]["situations"]
    tok = TalkerTokenizer()
    assert len(run3) == 12
    for s in run3:
        assert tpl.expected_questions(s["brief_markdown"]), s["id"]
        item = talker_prompts.brief_item(tpl.talker_summary(s["summary"], s["brief_markdown"]))
        assert tok.count(talker_item(item)) <= writer.SUMMARY_TOKEN_LIMIT, s["id"]
