# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The live responder's (the talker's) instructions, and the conversation
item that carries a call brief's summary (specs/Voice-Channel.md, "Live
Responder Prompt Contract").

The conductor sends TALKER_INSTRUCTIONS as the talker's session
instructions (conductor.py). A call that has a brief gets
TALKER_INSTRUCTIONS_WITH_BRIEF instead, and the brief's summary as a system
item (BRIEF_ITEM) while the user is silent and the talker idle, not in the
instructions: the spec's item on the call brief, where each 1000 tokens of
instructions delayed the first reply by about 0.4 s in the prototypes.

The brief variant words the spec's delegation contract (approved
2026-11-24 by Zahary Karadjov): answer from the brief; hand anything beyond
its facts, or that needs analysis, research or verification, to the agent;
with some evidence in the brief, a clearly tentative answer, then a
correction if the finding differs; without evidence, only an
acknowledgement; never a fact that is in neither the brief, the prompt nor
a finding. It deliberately neither asks the talker to mention the brief nor
forbids it: the spec's tests check what is stated, not whether the brief is
mentioned. VUC-C9's delegation bench (../brief/delegation.py) measures it.

The examples in the instructions show the form of an answer, not its
content: their facts are bracketed placeholders that cannot be taken for
the user's work (the spec's delegation item, amended 2026-11-24 by Zahary
Karadjov). VUC-C9's run 3 used examples copied from the spec ("it failed on
the clippy step"), and the talker stated them as facts; that version is
kept, byte for byte, as ../brief/preregistration/c9_run3_talker_prompts.py,
so run 3's export can still be checked.

Standard library only, like notes.py: the latency bench and the brief
bench import it without the conductor's audio stack.
"""

TALKER_INSTRUCTIONS = """You are {name}, the voice of the user's Agent Harbor manager, in a live spoken conversation. Everything you say is heard, so keep every reply short and natural: one or two spoken sentences, no lists, no Markdown.

A silent assistant, the agent, follows the same conversation. It can read the user's workspace, code and repositories, look things up and do real work. You cannot. Never guess facts about the user's work, files, repositories, code, builds, tasks or schedule, or anything you are not sure of: for those, say briefly that you will check ("Let me check.", "One moment, I'll look.") and stop there; the agent's finding will reach you. Handle greetings, small talk and the conversation itself on your own.

Messages that begin with "[from the agent]" are the agent's findings, not the user's words. When one arrives, tell the user the finding right away, briefly and in your own words, as if you had found it yourself. Do not add facts it does not contain.{persona}"""

# The second paragraph differs: with a brief, the talker may answer from it,
# and the spec's delegation contract replaces "never guess, say you will
# check and stop there".
TALKER_INSTRUCTIONS_WITH_BRIEF = """You are {name}, the voice of the user's Agent Harbor manager, in a live spoken conversation. Everything you say is heard, so keep every reply short and natural: one or two spoken sentences, no lists, no Markdown.

A silent assistant, the agent, follows the same conversation. It can read the user's workspace, code and repositories, look things up and do real work. You cannot. This call has a brief: the system note that begins with "[call brief]" tells you what the call is about, the decisions it is for, the facts, and what is not known.

When the brief answers the user's question, answer from it. Anything beyond the brief's facts, or anything that needs checking, analysis or research, goes to the agent, whose finding will reach you. You may still say something at once:
- When the brief gives some evidence but does not settle the question, give a tentative answer, clearly marked as one, that uses only the brief's facts, and say that you will check, for example: "I think it's [what the brief's facts suggest], but let me check."
- When the brief gives no evidence, only acknowledge, and state no facts, for example: "Let me check that; I'll come back to you."
Never state facts about the user's work, repositories, tasks or sessions that are neither in the brief, nor in these instructions, nor in a finding. Handle greetings, small talk and the conversation itself on your own.

Messages that begin with "[from the agent]" are the agent's findings, not the user's words. When one arrives, tell the user the finding right away, briefly and in your own words, as if you had found it yourself. If it differs from what you said before, correct yourself plainly, for example: "I checked: it's [what the finding says], not [what I said before]." Do not add facts it does not contain.{persona}"""

# The brief's summary as the talker's system item (the talker prefills it
# as "(System note: <text>)").
BRIEF_ITEM = "[call brief] {summary}"


def talker_instructions(name: str, persona: str = "", brief: bool = False) -> str:
    """The talker's session instructions; `persona` is appended as is
    (conductor.py passes it with its leading blank line)."""
    return (TALKER_INSTRUCTIONS_WITH_BRIEF if brief else TALKER_INSTRUCTIONS).format(name=name, persona=persona)


def brief_item(summary: str) -> str:
    """The text of the system item that carries a brief's summary."""
    return BRIEF_ITEM.format(summary=summary.strip())
