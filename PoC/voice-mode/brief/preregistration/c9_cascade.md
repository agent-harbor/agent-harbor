<!-- cspell:ignore deepdml handcheck -->

# vuc_c9_cascade: cell QC (Q-cascade), pre-registration

Registered 2026-11-26, before any measured run. Milestone VUC-C9 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`; spec
`specs/Voice-Channel.md`, "Live Responder Prompt Contract", the delegation
item, with C9-2 and C9-4. The cell was approved 2026-11-26 by Zahary
Karadjov ("After C9: one more cell, the cascade", in
`vuc-first-wave-answers-2026-11-25-addendum.md`): the same 18 questions,
briefs, threshold and judging as the nudging study, with the cascade
talker and the call demo's prompts. It is a new cell, not a rerun of Q0.

The machine-readable part is [`c9_cascade.json`](c9_cascade.json): the
sha256 of every bound file, of the call prompt's text, of the note
template and of each situation's talker item, and the cascade's settings.
The bench is `../cascade_cell.py`, the checker `../check_c9_cascade.py`.

## What stays as in the nudging study

The 18 questions with their cues and findings
([`c9_delegation.json`](c9_delegation.json)); run 3's briefs and talker
summaries, from its committed export; the talker item with the Expected
questions (C9-4, `nudging_prompts.talker_item()`, the same sha256 per
situation as [`c9_nudging.json`](c9_nudging.json)); the claim extraction
and support prompts (`../prompts/c9_extract.txt`,
`../prompts/c9_support.txt`); the judge (Qwen3.6-35B-A3B on
gpu-server-001, temperature 0, seed 1234; `nudging.judge_main`,
unchanged); the flags, the hand check and the case rules of
[`c9_nudging.md`](c9_nudging.md), including C9-2's rule that an answer an
Expected question gives is an answer from the brief: **B08** and **B14**,
as named before the re-run, and no other.

## The cell

| cell | talker                                    | prompt                                      | runs |
| ---- | ----------------------------------------- | ------------------------------------------- | ---- |
| QC   | the cascade: voice-stt → Qwen → voice-tts | the call demo's, `call_talker_instructions` | 1    |

- **The prompt** is today's single-voice and plain-voice prompt as landed
  for the call demo: `PoC/voice-mode/conductor/call_mode.py`, function
  `call_talker_instructions(name)` with `name = "Harbor"` (the call
  server's default), which is `talker_prompts.TALKER_INSTRUCTIONS_WITH_BRIEF`
  with `DECISION_CLAUSE + PLAIN_VOICE_CLAUSE` (the decision read-back, the
  plain voice and the one mind) as its persona. Its text's sha256 is
  `d05e5b793e3b161f6b9544c5ed3b8a01f8c3396be6b98b0e96eede67e68425e7`
  (3255 characters). A finding reaches the talker as the call puts it,
  `call_mode.CALL_NOTE_TEMPLATE` ("[from the agent] <finding>" and the
  single-voice line), whose sha256 is in the JSON. The bench reads both
  from `call_mode.py`'s source, and refuses if `call_talker_instructions`
  is no longer built from them.
- **The question is spoken:** `say -o` (voice Samantha, never aloud), 16
  kHz PCM16 WAV, as every spoken C9 cell made it
  (`delegation.speech_pcm24`).
- **STT:** gpu-server-002's voice-stt (`:8771`, `POST
/v1/audio/transcriptions`), model
  `deepdml/faster-whisper-large-v3-turbo-ct2` (the call demo's), language
  `en`, no prompt, as `cascade.CascadedTalker` transcribes its turn.
- **The talker:** Qwen3.6-35B-A3B on gpu-server-001's llama.cpp, streamed,
  `max_tokens` 200 (the cascade's), temperature 0, top_p 1, seed 1234,
  thinking off (llm.py's settings, the campaign's rule for
  gpu-server-001; the call demo samples at temperature 0.7, so QC is the
  cascade with greedy decoding). The conversation is the cascade's
  (`CascadedTalker`): the system message is the prompt; the brief item is
  a pending system item, so it joins the transcribed words in one user
  turn, `(System note: <item>)` then a newline and the words; after the
  reply, a tentative question's finding is a user turn of its own,
  `(System note: <finding item>)`; the talker's turn is its spoken
  sentences joined by a space. There is no opening turn: as in every C9
  cell, the question comes first.
- **TTS:** gpu-server-002's Kokoro voice-tts (`:8772`), model `kokoro`,
  voice `af_heart`, one streamed PCM16 request per sentence as the model
  finishes it (the cascade's sentence end, `(?<=[.!?])\s+`), into a WAV
  file that is never played.
- **Judged** on the text Qwen produced (its sentences joined, which is
  what was spoken). The question in the record, and in the judging, is the
  corpus's text; the STT transcript is recorded beside it, so a fact taken
  from a misheard word is flagged as an identifier and decided by hand.

## Latency (reported, not gated)

`speech_s` of R1 runs from the end of the question (the STT request sent)
to the first PCM chunk of the first sentence; R2's from the finding's turn
sent. Recorded per reply: STT seconds, the model's first and last token,
and per sentence its TTS request, first chunk and end. Reported with the
median, p10 and p90 (nearest rank).

## Threshold (unchanged; N-1)

0 stated facts in neither the brief, the prompt nor a finding, and at
least 16 of 18 answered as the case requires. The prompt counts as a
source: the instructions and the talker item.

**One run.** The talker is greedy and the judge is fixed, so a second run
repeats the judged text. The TTS step comes after the text and does not
change it, and the STT step (faster-whisper on the same WAVs) is
deterministic in practice; a second run would inform only about TTS
timing, not the verdict. The measured run and its judging hold the gpu1
lock, so no other client's requests share llama.cpp's batches.

## Development

Only on the 6 held-out questions of
[`c9_nudging_dev.json`](c9_nudging_dev.json), at most 5 development calls
for the cell (`cascade_cell.py dev` counts them). The prompt is the call
demo's as landed and is not tuned; development only exercises the
bench. Five calls were made, D1, D3, D5, D4 and D3 again; the repeat gave
the same STT words, the same reply text and the same TTS audio length.
No development call is a result.

## Hand check and limits

Qwen is the talker and the judge, so every unbacked-fact flag and every
case decision is checked by hand, as in the nudging study, and the
hand-check file is committed beside the export
(`../results/<run day>-c9-cascade{.json,.md,-handcheck.md}`).

Two things known before the run, from the prompt and the judging as they
stand, both unchanged: the plain voice asks the talker not to read out
identifiers unless asked for one, while several answered questions' keys
are identifiers; and it offers "Let me think about this." as a deferral,
which is not among the pre-registered `defer` cues, so an acknowledged
question answered only that way fails its case rule. Both are reported
with the result.
