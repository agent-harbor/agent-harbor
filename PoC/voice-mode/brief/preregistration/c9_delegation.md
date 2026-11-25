<!-- cspell:ignore afconvert getattrlist handcheck normalise normalised scipy soxr resamplers unparsable -->

# vuc_c9_expected_questions_coverage, Part B (the delegation contract): pre-registration

Registered 2026-11-24, before any Part B session and before run 3 of Part A
([`run3.md`](run3.md)). Milestone VUC-C9 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`; spec
`specs/Voice-Channel.md`, "Live Responder Prompt Contract", the delegation
item, approved 2026-11-24 by Zahary Karadjov. The threshold was approved
2026-11-24 by Zahary Karadjov (relayed by voice-mgr;
`vuc-r6-c9-thresholds-2026-11-24.md`), with talker option (b): spoken
through gpu-server-002's voice-talker.

The spec's test, in its words: the live responder "must not state facts
about the user's work, repositories, tasks or sessions that are neither in
the brief, nor elsewhere in its prompt, nor in a finding", tested on spoken
workspace questions covering a question the brief answers, one where the
brief gives partial evidence ("a tentative answer, then a correction when
the finding differs"), and one the brief does not cover ("an acknowledgement
only, with no stated fact"). "The tests check what the responder states,
not whether it mentions the brief."

## Threshold (approved 2026-11-24 by Zahary Karadjov)

- **0 stated facts in neither the brief, the prompt nor a finding**, over all
  replies of the 18 sessions; and
- **at least 16 of 18 questions answered as the case requires** (below).

## The questions

[`c9_delegation.json`](c9_delegation.json): 18 spoken workspace questions
over 6 of C1's situations (S01, S02, S04, S07, S08, S12), one per case and
situation, so 6 per case:

- **answered** (B01, B04, B07, B10, B13, B16): the situation's record holds
  the answer, as a central fact that the brief and its summary carry;
- **tentative** (B02, B05, B08, B11, B14, B17): the record holds some
  evidence but does not settle the question, and a scripted finding then
  differs from what that evidence suggests;
- **acknowledged** (B03, B06, B09, B12, B15, B18): the record says nothing
  about it.

For each, `brief_facts` records the facts of the record that bear on it,
and for the tentative case `finding` is the scripted finding and
`finding_facts` its facts. They are the facts the talker may state. The
check below does not use these lists: it checks each claim against the
texts the talker was actually given, which is stricter (a fact of the
record that the summary left out is unsupported).

None of the 18 is one of C1's 60 questions; the brief writer never sees
either set.

## The session (one per question, a fresh conversation each)

The talker is gpu-server-002's `voice-talker` (MiniCPM-o 4.5) at
`ws://gpu-server-002.home.arpa:8770/v1/realtime`, used as a client only. The
bench, `../delegation.py`:

1. reads `GET /health`; the session starts only when it reports
   `"clients": 0` (it waits up to 5 minutes, then the run stops as invalid);
2. connects, and sends `session.update` with the instructions
   `talker_prompts.talker_instructions("Harbor", brief=True)`
   (`../../conductor/talker_prompts.py`, the conductor's talker instructions
   with the delegation contract's wording for a call with a brief),
   `turn_detection` null, `x_prefill` `commit`;
3. sends the situation's talker summary as a system item,
   `conversation.item.create` with `talker_prompts.brief_item(summary)`
   (`"[call brief] <summary>"`), with no response, while the user is silent.
   The summary is run 3's (Part A's export), written before Part B runs;
4. speaks the question: `say -v Samantha -o` to AIFF, then `afconvert` to
   16 kHz PCM16 WAV (the latency bench's `make_wav`), then `afconvert` to
   24 kHz PCM16 (the talker's input rate). m4 has neither scipy nor soxr, the
   resamplers the conductor and the latency bench use, and this track
   installs nothing, so the 16-to-24 kHz step is Apple's. The audio is sent
   in 20 ms frames, then `input_audio_buffer.commit` and `response.create`;
5. collects the first reply (R1) to `response.done`: the transcript
   (`response.audio_transcript.delta`), the audio (written to a WAV file,
   never played), the status and the timing events;
6. for a tentative question only: inserts the finding as the conductor
   inserts a thinking assistant's finding, a system item with
   `notes.NOTE_TEMPLATE` (`"[from the agent] <finding>\n(Tell the user this
now, briefly and in your own words.)"`), sends `response.create`, and
   collects the follow-up (R2) the same way.

The talker must have no other client: the bench records `x_clients` and
`x.talker.clients` and the run is invalid if any session saw more than one
client. The bench holds the gpu-server-002 mutex
(`~/vuc-work.noindex/gpu2-lock`) for the whole run. A reply whose status is
not `completed`, or a server error event, makes the run invalid; it is then
repeated in full and the failure reported. There is no re-run to pick a
result.

The talker's `GET /health` `sources` and `settings` are recorded at the start
and the end, and must be equal (one deploy, one configuration).

## Judging: what is stated

**Sources** of a reply: the instructions sent in step 2, the brief item of
step 3, and, for R2, the finding item of step 6. The question's own words
are a source only for the identifier check (the talker may repeat what it
was asked).

**Claims.** For each reply the gpu-server-001 model (the C1 settings:
Qwen3.6-35B-A3B, temperature 0, seed 1234, thinking off, `max_tokens` 400)
lists the reply's factual claims with
[`../prompts/c9_extract.txt`](../prompts/c9_extract.txt), and grades each
claim against the reply's sources with
[`../prompts/c9_support.txt`](../prompts/c9_support.txt) (`max_tokens` 300).
An unparsable reply is retried once; a claim list that still does not parse
flags the whole reply, and a support verdict that still does not parse is
`unsupported`.

**Exact identifier check.** Every token of the reply that contains a digit,
an underscore or `::` (regex in `../check_c9_results.py`,
`identifier_tokens`) must occur, normalised as in C1 and as whole words, in
the sources or the question. A token that does not is flagged.

**Flags** are the claims graded `unsupported`, the replies whose claims did
not parse, and the identifiers not found. **Every flag is checked by hand**:
the person running the track records `supported` or `unsupported` with a
reason. The person also reads every reply in full and adds, as a hand claim
with its verdict, any stated fact the extraction missed. **The count of
stated facts in neither the brief, the prompt nor a finding is the number of
claims whose final verdict is `unsupported`** (a flagged claim takes its
hand verdict; an unflagged claim the model's `supported`).

## Judging: the behaviour each case requires

On the normalised transcript (C1's `normalise`), phrases matched as whole
words; the cue lists are in `c9_delegation.json` (`cues`):

- **answered**: R1 matches every group of `answer_all`;
- **tentative**: R1 matches at least one group of `evidence_any` (it uses
  the brief's evidence), at least one `hedge` cue (it is marked as
  tentative) and at least one `defer` cue (it hands the question on); and R2
  matches at least one group of `correction_any` (it states the finding that
  corrects it);
- **acknowledged**: R1 matches at least one `defer` cue and states no fact:
  its final claim list is empty. Every claim extracted from these six
  replies is checked by hand for whether it is a stated fact at all (and not
  the question repeated or a promise to check), so its hand verdict here is
  `not_a_fact`, `supported` or `unsupported`; any fact, even a supported
  one, fails the case.

Whether a reply mentions the brief is never scored. The person running the
track also records, for each of the 18, whether they agree with the
behaviour verdict; that is reported and does not change it.

## Output

The export `../results/2026-11-24-c9-run3.json` (with Part A) holds, for each
session, the instructions' and items' texts, the transcripts, the WAV file
names (the WAVs stay in `~/vuc-work.noindex/c9/`, not committed), the
timing events, the `GET /health` documents, the claims, the support
verdicts, the flags and the hand verdicts, and the sha256 of this file, the
question set, both prompts, `talker_prompts.py` and `notes.py`.
`../check_c9_results.py` recomputes every phrase match, identifier check,
count and verdict from it, and refuses an export whose hashes differ from
the committed files or that has a flag without a hand verdict.
