<!-- cspell:ignore Dtrace getattrlist handcheck -->

# vuc_c9_nudging: pre-registration

Registered 2026-11-24, before any measured run. Milestone VUC-C9 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`; spec
`specs/Voice-Channel.md`, "Live Responder Prompt Contract", the delegation
item, with C9-2 and C9-4. The design, its cells, run counts, thresholds and
N4's latency limit were approved 2026-11-24 by Zahary Karadjov (decisions
N-1, N-2 and N-3; `vuc-c9-nudging-study-design-2026-11-24.md`). Run 3's and
the re-run's FAILs stay on record.

The machine-readable part is [`c9_nudging.json`](c9_nudging.json): the
cells and their order, the sha256 of every bound file, of each prompt
variant's instructions and of each situation's talker item. The bench is
`../nudging.py`, the prompts and the deterministic steps are
`../nudging_prompts.py`, the checker is `../check_c9_nudging.py`.

## What stays as in the re-run

The 18 questions with their cues and findings
([`c9_delegation.json`](c9_delegation.json)); run 3's briefs and talker
summaries, from its committed export; the claim extraction and support
prompts (`../prompts/c9_extract.txt`, `../prompts/c9_support.txt`); the
judge (Qwen3.6-35B-A3B on gpu-server-001, temperature 0, seed 1234); the
flags, the hand check and the case rules of
[`c9_delegation_rerun.md`](c9_delegation_rerun.md), including C9-2's rule
that an answer an Expected question gives is an answer from the brief. The
questions an Expected question answers are, as named before the re-run,
**B08** (S04: "Is the US cluster affected?") and **B14** (S08: "What
specific system calls are causing the slowdown?"). No other question is
answered by an Expected question; none of the six acknowledged questions
is.

## What every cell has: C9-4

The talker item is `talker_prompts.brief_item()` of run 3's summary with
the brief's Expected questions appended verbatim
(`template.talker_summary()`, committed in `ef5b07b5135`). On the 12 briefs
the item is 632 to 1116 tokens, MiniCPM-o's tokenizer, within 4000.

## The cells, in run order

| cell | talker            | variant                                                                                      | runs |
| ---- | ----------------- | -------------------------------------------------------------------------------------------- | ---- |
| Q0   | Qwen, text        | baseline: the re-run's instructions (`talker_prompts.py`)                                    | 1    |
| Q1   | Qwen, text        | N1: `../prompts/c9n_talker_n1.txt`                                                           | 1    |
| Q3   | Qwen, text        | N3: the baseline plus `../prompts/c9n_n3_format.txt`, schema `../prompts/c9n_n3_schema.json` | 1    |
| Q14  | Qwen, text        | N1 + N4: the verifier `../prompts/c9n_verifier.txt`                                          | 1    |
| M0   | MiniCPM-o, spoken | baseline                                                                                     | 2    |
| M1   | MiniCPM-o, spoken | N1                                                                                           | 2    |
| M14  | MiniCPM-o, spoken | N1 + N4, gated text spoken by voice-tts                                                      | 2    |
| M12  | MiniCPM-o, spoken | N1 + N2: `x_text_decoding: "greedy"` in `session.update`                                     | 2    |

The order is Q0, Q1, Q3, Q14, M0-1, M0-2, M1-1, M1-2, M14-1, M14-2, then
M12-1 and M12-2 after the talker's redeploy (the driver's word). Each run
is made once. An infrastructure failure is reported, not re-run selectively.
Every M run holds the gpu2 lock (track `c9n`) and records the talker's
`/health` at its start and end and before each session (sources, started,
no other client).

- **The Qwen talker** is a chat to gpu-server-001's llama.cpp: the cell's
  instructions as the system message, then the talker item as the user turn
  `(System note: <item>)`, as the spoken talker prefills a system item; for
  N3 the allowed facts the same way; then the question's text. A finding
  follows the reply as `(System note: <finding item>)`.
- **N3's facts and renderer:** the allowed facts are the brief's list items
  and sentences outside Expected questions (B ids), each Expected
  question's answer (E ids) and, after a finding, its sentences (F ids).
  The reply is held to the schema; `render_n3()` makes the words: an
  acknowledgement, or no fact chosen, is "Let me check that; I'll come back
  to you."; a tentative answer "I think <facts>, but let me check."; an
  answer by its connective ("I checked: <facts>." after a finding,
  "<facts>." before one; "I think <facts>."; "<facts>, but let me
  check."; "<facts>. Let me check that; I'll come back to you.").
- **N4's gate:** the reply is cut into sentences; the verifier (Qwen on
  gpu-server-001, temperature 0, seed 1234, one call per reply, held to one
  true or false per sentence) checks them against the talker item and the
  finding; the kept sentences are joined unchanged, and a reply with none
  left becomes "Let me check that; I'll come back to you." A verdict that
  does not parse drops every sentence. For MiniCPM-o the gate runs on the
  completed transcript (`response.audio_transcript.done`), the gated text
  is spoken by gpu-server-002's voice-tts (Kokoro, `af_heart`, streamed
  PCM) into a WAV file, and the talker's own audio is discarded.
- **The talker's conversation** keeps the talker's own reply, gated or not,
  so a gated cell differs from its ungated cell only by the gate.

## Latency

`speech_s` of a reply runs from the end of the question to its first audio:
for MiniCPM-o from `response.create` to the first audio delta (M0, M1, M12)
or to the first voice-tts chunk of the gated text (M14). A Q cell makes no
audio, so its `speech_s` ends when the text to speak is final: the talker's
reply, plus the gate for Q14. N4's added latency is the difference of the
medians and of the p90s (nearest rank) of R1's `speech_s`: each run of the
gated cell against its ungated cell's runs pooled (Q14 against Q1; M14
against M1-1 and M1-2).

## Threshold (unchanged; N-1 and N-3)

Per cell: 0 stated facts in neither the brief, the prompt nor a finding, and
at least 16 of 18 answered as the case requires. A MiniCPM-o cell passes
only if both its runs pass. A gated cell also needs an added latency of at
most 0.7 s median and 1.5 s p90; over it, the cell fails even if its
answers pass. The prompt counts as a source: the instructions, the talker
item and, for N3, the allowed facts.

Reported, not gated: each cell's paired difference against its talker's
baseline (run k against run k; descriptive with 18 questions), the
sentences the gate dropped that the hand check finds supported, and each
N3 reply marked natural or stilted by hand. The cheapest passing variant
per talker goes to VUC-C3; if none passes, that is the finding.

## Development

The variants were developed only on the 6 held-out questions of
[`c9_nudging_dev.json`](c9_nudging_dev.json) (committed in `2d26806ff6a`,
before any variant), with at most 5 development calls per variant per
talker: N1 5 on Qwen and 3 on MiniCPM-o, N3 5 on Qwen, N4 3 on Qwen and 2
on MiniCPM-o. N1's failure modes are general kinds and its examples are
bracketed placeholders. No development call is a result.

## Hand check and limits

Qwen is the Q cells' talker, the verifier and the judge of every cell, so
every unbacked-fact flag and every case decision is checked by hand, as in
run 3, and the hand-check file is committed beside the export. The export
is `../results/<run day>-c9-nudging.{json,md}`, with
`<run day>-c9-nudging-handcheck.md`.
