# Voice Mode Prototypes

Throwaway prototypes for choosing the technology behind Agent Harbor's
conversational voice mode (specs/Voice-Channel.md, "Persistent Voice Call
Contract"; specs/Slint-Tier1-Launcher-PRD.md, "Always-On Leader Keyword").
Each one is a voice conversation you can try on a Mac, so the candidates can
be compared by ear rather than on paper. None of this ships.

| Directory            | Candidate                                                                                        | Brain             |
| -------------------- | ------------------------------------------------------------------------------------------------ | ----------------- |
| `brain/`             | Shared adapter: one warm third-party agent session over ACP, exposed as an OpenAI-compatible API | —                 |
| `rust-call-core/`    | Agent Harbor's own `ah_voice::VoiceCallSession` with sherpa-onnx models                          | `brain/`          |
| `pipecat/`           | Pipecat, local audio, Smart Turn end-of-turn model                                               | `brain/`          |
| `livekit/`           | LiveKit Agents with a local LiveKit dev server and the browser playground                        | `brain/`          |
| `moshi/`             | Kyutai Moshi (MLX), full-duplex speech-to-speech                                                 | Moshi's own model |
| `wake-and-voice-id/` | Wake word ("{name}, …") and speaker verification, measured on your own recordings                | —                 |

Results so far on which names work as the Manager's wake word (including the
developer's own voice) are in
[wake-and-voice-id/name-selection.md](wake-and-voice-id/name-selection.md).

## Findings (VMP-M11)

<!-- cspell:ignore Wilcoxon -->

What the prototypes measured, path by path. Every figure is from a results
export under `latency/results/` or from the plan
(`milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org`), with its host
mode:

- **Mac mini M1 everyday**: measured on Mac mini M1, the operator's desktop, under
  its everyday load (decided 2026-11-04 by Zahary Karadjov). These are not
  idle-host figures.
- **Mac M4 idle**: Mac M4's 1-minute load at most 4.0 before and after every run
  (`guard.IdleThreshold`).
- **diagnostic**: taken outside either rule. Not a result.

Figures from different host modes are not compared below unless the text
says so.

### End of speech to first audible reply, and to the brain's answer spoken

Both are seconds from the true end of the user's speech. "First audible" is
the first 20 ms window above RMS 300, for every path. "Brain's answer
spoken" is when the talker's reply that carries the brain's finding becomes
audible.

| Path                 | What answers                                                            | Host mode                             | End of speech → first audible reply                                                                    | End of speech → brain's answer spoken                                                                           | Source                                                                                                                                                      |
| -------------------- | ----------------------------------------------------------------------- | ------------------------------------- | ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| local                | LFM2.5-Audio-1.5B on the Mac (MLX)                                      | Mac mini M1 everyday (one run)        | not measured: one run, smalltalk 1.46 (n 1), then the run stopped under the operator's terms (below)   | not measured                                                                                                    | [latency/README.md, "Local talker on Mac mini M1 (Q-local)"](latency/README.md#local-talker-on-mac-mini-m1-q-local-not-measured-2026-11-17)                 |
| gpu                  | MiniCPM-o 4.5 on GPU server 2, VMP-M3 talker                            | Mac mini M1 everyday                  | **1.45** median over 36 cases (IQR 1.28-1.65)                                                          | pre-fetched facts: **7.58** branch, **13.66** repos; late: 30.18, 34.92; early: 52.40, 89.52 (median of 3 each) | [m3 export](latency/results/2026-11-05-m1-mini-gpu-server-002-m3.md); [brain export](latency/results/2026-11-14-m1-mini-brain.json)                         |
| cloud                | Gemini Live, `gemini-2.5-flash-native-audio-preview-09-2025`, free tier | Mac mini M1 everyday                  | **2.28** median, p90 3.68, n 12 (2.06 over the 9 single-turn runs)                                     | pre-fetched facts: **6.16** branch, **7.04** repos (median of 3; account-B pinned)                              | [Gemini Live export](latency/results/2026-11-16-m1-mini-gemini-live.md); [brain export](latency/results/2026-11-18-m1-mini-gemini-brain.md)                 |
| cloud                | OpenAI Realtime                                                         | –                                     | not tested                                                                                             | not tested                                                                                                      | no key was provided (VMP-M8)                                                                                                                                |
| browser subscription | Grok, grok.com in the installed Chrome 157                              | Mac mini M1 everyday, load at most 16 | smalltalk **1.08**, question **1.32**, long **1.64** (median of 3 each)                                | pre-fetched facts: **14.86** branch (n 3), **31.20** repos (n 2, by decision; account-B pinned)                 | [Grok export](latency/results/2026-11-17-m1-mini-browser-grok.md); [brain export](latency/results/2026-11-19-m1-mini-grok-brain.md)                         |
| browser subscription | ChatGPT, chatgpt.com in the installed Chrome 157                        | Mac mini M1 everyday, load at most 16 | smalltalk **1.58**, question **2.96**, long **2.58** (median of 3 each)                                | pre-fetched facts: **10.23** branch, **27.90** repos (median of 3; account-B pinned)                            | [ChatGPT export](latency/results/2026-11-17-m1-mini-browser-chatgpt.md); [brain export](latency/results/2026-11-19-m1-mini-chatgpt-brain-b.md)              |
| browser subscription | Gemini, gemini.google.com in the installed Chrome 157                   | –                                     | signed in (O1, 2026-11-17), but the web page offers no Gemini Live control, only Dictate; not measured | not measurable: no voice conversation to put a brain into (O1; Q11 (a))                                         | [plan, VMP-M7](../../milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org) (Implementation Details, "Gemini O1: a same-browser sign-in (2026-11-17)") |

Notes on the table:

- **local: not measured.** One run was made on Mac mini M1 on 2026-11-17
  (Q-local: `local/base/smalltalk` r1, end of speech → first audible reply
  1.46 s, n = 1). The run was then stopped under the operator's terms,
  because with the model loaded macOS grew its swap, and nothing was
  exported. The operator accepted "not measured" as the local row (decided
  2026-11-17 by Zahary Karadjov). SP9
  ([findings-spec-proposals.md](findings-spec-proposals.md)), approved
  2026-11-17 by Zahary Karadjov, keeps the measurement as a requirement
  before a local live responder is offered, in
  [Voice-Backend-System.md](../../specs/Voice-Backend-System.md), "Local
  Backend Guarantee". Earlier benches left `local` out: on Mac M4 nothing
  served it (VMP-M2), and the Mac mini M1 runs pointed `--local-talker` at a
  closed port on purpose (`ws://127.0.0.1:9`, VMP-M3).
- **gpu, the talker's figure** is the VMP-M3 talker on Mac mini M1
  (2026-11-06; VAD stop 0.2 s with the inline Smart Turn gate, the
  configuration VMP-M2 measured). Per utterance, with incremental prefill
  (the talker's default): smalltalk 1.28, question 1.27, long 1.65 s.
- **gpu, the brain's answer spoken** is measured. It comes from the VMP-M5
  brain bench (2026-11-14, Mac mini M1 everyday; brain = Claude Code through
  `ah acp`, gpu talker and STT). Each run records when the talker's reply
  carrying the brain's note became audible (`from_true_end.note_audible`);
  the export's markdown does not tabulate it, so the medians above are taken
  from the 18 runs in the JSON. "branch" is "Which branch is the platform repo
  on?", "repos" is "Which repositories are in this workspace?". Ranges:
  pre-fetched facts 6.78-9.94 and 4.74-19.92 s; late 17.32-48.58 and
  32.06-41.10 s; early 29.79-64.24 and 19.38-95.30 s.
- **Gemini web: not measured.** Under option O1 (decided 2026-11-17 by
  Zahary Karadjov) the operator signed a managed profile in to
  gemini.google.com in the installed Chrome, and on a per-run copy the voice
  browser found the page signed in but offering no Live or
  voice-conversation control, only "Dictate". The operator's terms make
  that the finding, with no workaround. Desktop Gemini Live is started from
  Chrome's own UI, which page automation cannot reach; it is measured
  through its API instead (the cloud row). With no voice conversation to put
  a brain into, the brain's answer spoken is not measurable there either
  (Q11 (a), decided 2026-11-18 by Zahary Karadjov: "record as not
  measurable, for the O1 finding … No re-probe").
- **Grok in the browser, the brain's answer spoken** is measured, with
  repos at n = 2 by decision (Q14 (a), decided 2026-11-19 by Zahary
  Karadjov: "accept repos with n=2 (31.20 s), recorded as a deviation").
  The VMP-M5 brain bench ran with Grok's web voice mode as the talker
  (`brain_bench.py --browser grok`, 2026-11-19, Mac mini M1 everyday,
  pre-fetched facts; the brain pinned to account-B, `ah` built from agents
  `f54f288fe2`): the brain's note is typed into the same voice conversation
  once Grok's reply has been quiet for 0.6 s. Of the 6 conversations
  allowed, 5 were accepted; the 6th, repos r3, was rejected because Grok
  spoke while the note was being typed. Medians: branch 14.86 s (n 3,
  13.82-31.04), repos 31.20 s (n 2, 30.64-31.76); the brain had its answer
  at 6.68 and 3.47 s. Typing the note into the page takes 7.5-12.2 s of
  that (finding the composer, then 15 ms a character), and before it comes
  Grok's own first answer of 15-21 s (in branch r1 and both repos runs);
  after Enter, Grok spoke within 0.65-0.91 s. The checker accepts the
  missing repos run only through a named allowance for this export and
  question (`latency/README.md`, "Brain: first useful event").
- **ChatGPT in the browser, the brain's answer spoken** is measured. The
  same bench ran with ChatGPT's web voice mode as the talker
  (`brain_bench.py --browser chatgpt`, 2026-11-19, Mac mini M1 everyday,
  pre-fetched facts; the brain pinned to account-B, `ah` built from agents
  `f54f288fe2`): the brain's note is typed into voice mode's "Type" box once
  ChatGPT's reply has been quiet for 0.6 s. All 6 conversations were
  accepted. Medians: branch 10.23 s (n 3, 6.97-14.76), repos 27.90 s (n 3,
  17.32-29.73); the brain had its answer at 5.58 and 3.62 s, and the first
  audible reply came at 1.50 and 1.48 s. Typing the note into the page takes
  2.6-2.7 s (branch) and 6.8-8.1 s (repos) of that, and in 2 of the 3 repos
  runs ChatGPT's own first reply ran to 18-20 s before it; after Enter,
  ChatGPT spoke within 1.1-2.6 s. ChatGPT's voice mode shows no transcript,
  so the spoken words cannot be read: the bench verified that the note was
  typed as given into the live conversation and that a spoken reply
  followed. An earlier run the same day stopped at its first conversation
  (the login check reported `unknown`): the managed profile's ChatGPT
  session had expired on the server side, and the operator re-imported it
  (Q15 (a), decided 2026-11-19 by Zahary Karadjov).
- **cloud, the brain's answer spoken** is measured (Q2 (a), decided
  2026-11-17 by Zahary Karadjov). The VMP-M5 brain bench ran with the Gemini
  Live talker (`brain_bench.py --cloud gemini`, 2026-11-18, Mac mini M1
  everyday, pre-fetched facts, branch and repos × 3; gpu STT). The brain ran
  through `ah agent access-point` pinned to one stored account, account-B
  (Q5 (b), decided 2026-11-17 by Zahary Karadjov; `ah` built from agents
  `f54f288fe2`), after the 2026-11-17 attempt was stopped because account
  selection gave the brain an account its organization refuses. As for the
  gpu path, the medians are taken from each run's `note_audible` in the
  JSON. Ranges: 4.38-7.46 s (branch) and 6.87-24.64 s (repos); in one repos
  run Gemini held the injected note for about 19 s, in the others it spoke
  it 1-2 s after injection. The brain had its answer at 2.64 and 3.88 s, and
  the first audible reply came at 2.54 and 2.72 s (medians). The answer is
  spoken sooner than on the gpu path (7.58 and 13.66 s) because Gemini's
  holding reply ends sooner, so the note waits less behind it
  (`latency/README.md`, "Brain: first useful event").
- **Where "first audible" is taken.** The conductor paths (gpu, cloud) time
  it at the input of the conductor's playback and run our own turn detection
  (Silero VAD and Smart Turn). The browser paths time it where the page
  renders the audio, before the output device, and the provider decides when
  the turn ended. The same audibility rule applies to both.

### What the measurements show

1. **The talker answers in about 1-3 s; the brain takes 16-94 s unless it
   is given the facts.** On Mac mini M1 the table's medians are 1.08-2.96 s
   (Gemini Live's barge-in reply, 3.78 s, is the one case above). The
   brain's first useful event without pre-fetched facts was 16.01-94.16 s
   (brain export, 12 runs).

2. **Early partials did not bring the answer sooner. Pre-fetched facts did**
   (VMP-M5, Mac mini M1 everyday, 2026-11-14). Early partials sent the brain its
   request about 2.2 s sooner (0.67 and 0.93 s after the end of speech,
   against 2.82 and 3.02 s late). The median first useful event, late / early
   / early with pre-fetched workspace facts, was 29.3 / 51.2 / 2.6 s for
   "branch" and 33.7 / 87.8 / 3.8 s for "repos". The agent's own search
   varies far more than 2.2 s: 2-15 model requests and 2-23 tool calls per
   turn, each file search 0.5-12.8 s. With pre-fetched facts the brain made
   one model request (1.9-3.5 s) and no tool call in all six runs. Three
   runs per case cannot tell whether the cancelled first turn changed the
   agent's search or chance did. No variant sent the request late with the
   facts, so the effect of early partials with facts is not measured.

3. **Once the brain is fast, the wait is the talker's own reply.** With
   pre-fetched facts the brain had its answer at 2.27-3.94 s, but the talker
   spoke it at 4.74-19.92 s. The conductor delivers a note only when the
   talker is idle and 0.6 s have passed (`conductor/README.md`, step 5). In
   five of those six runs the note waited 1.81-13.73 s for the talker's own
   reply to end (brain export, `note_injected − brain_first_note`).
   With the Gemini Live talker, whose holding reply ends sooner, the answer
   was spoken at 6.16 and 7.04 s (medians, brain at 2.64 and 3.88 s; one
   run's note held about 19 s by Gemini; 2026-11-18 brain export). With
   Grok in the browser it was spoken at 14.86 and 31.20 s (repos n = 2 by
   decision): the note waits for Grok's long first answer, then takes
   7.5-12.2 s to type into the page (2026-11-19 brain export). With
   ChatGPT in the browser it was spoken at 10.23 and 27.90 s: typing takes
   2.6-8.1 s, and in 2 of the 3 repos runs ChatGPT's own first reply ran to
   18-20 s before the note (2026-11-19 brain export).

4. **The talker stated workspace facts it had been told to check.** In 6 of
   the 18 brain-bench runs the talker's first reply gave an answer of its
   own, and every one was wrong ("the develop branch", "the master branch",
   "the main branch", "two repositories … harbor and test", and two more).
   Its instructions say "Never guess facts about the user's work, files,
   repositories …" (`conductor/conductor.py`, `TALKER_INSTRUCTIONS`). The two
   longest invented replies (repos, pre-fetched facts, r1 and r2) are the two
   that held the correct finding back 8.67 and 13.73 s.

5. **Gemini Live is slower than the gpu talker on the same desktop.** Over
   the single-turn utterances, Gemini Live's median is 2.06 s against 1.45 s
   for the gpu talker (both Mac mini M1 everyday; different case sets, plan
   VMP-M8). Per utterance against the gpu talker's commit-prefill baseline
   cases: smalltalk 2.48 against 1.64, question 2.06 against 1.61, long 2.06
   against 1.57 s. Almost all of the difference is Gemini's own wait from the
   commit to its first content (1.22-1.41 s median per utterance). Gemini
   Live answers only the last part of a turn split at a pause; the conductor
   now drops the unanswered requests (`GeminiTalker.answers_superseded_requests`).

6. **The turn-end setting chosen for production costs about 0.3 s over the
   measured one.** The choice is VAD stop 0.6 s with Smart Turn as a veto,
   final since the operator's ruling of 2026-11-07 (Zahary Karadjov). On
   Mac mini M1 it ends a turn 0.62 s (median) after the true end, with 13 false
   cut-offs at 44 mid-sentence pauses and 3 fallback ends in 50 utterances
   ([turn-end export](latency/results/2026-11-05-m1-mini-turn-end.md)).
   The talker figures above used VAD 0.2 s with the inline gate (0.219 s to
   the VAD pause plus 0.123 s for Smart Turn, VMP-M3 medians). Derived,
   approximately, because stage medians do not add exactly:
   1.45 − 0.219 − 0.123 + 0.62 = **1.73 s** for the gpu talker with the
   chosen turn end. Not measured. No turn-end configuration met the
   pre-registered bounds (false cut-offs and fallback ends at most 10 %
   each), and only `say` speech was tested.

7. **What else the talker needs** (plan, VMP-M2, M3, M6a, M6):
   - Incremental prefill saves the commit prefill, 0.25-0.30 s (Mac M4 idle).
   - The leading-silence trim cut the silence before the reply from 0.31 to
     0.15 s, and end of speech → first audible from 1.78 to 1.45 s
     (Mac mini M1 everyday, shorter in 34 of 36 cases).
   - MiniCPM-o on a 24 GB card answers with up to about 4000 tokens of
     context; at 6000 and 8000 tokens some replies run out of GPU memory,
     cleanly ([context-limit export](latency/results/2026-11-03-gpu-server-002-context-limit.md)).
   - Context costs less as a mid-session item than in the instructions
     (Mac M4 idle, question, median end of speech → first audible): none 1.34 s;
     ~500 tokens 1.50 s as an item, 1.62 s in the instructions; ~2000 tokens
     1.50 s as an item, 2.24 s in the instructions. In the instructions it
     costs about 0.4 s per 1000 tokens.

8. **The on-screen identifiers help speech-to-text, at no measured cost.**
   As the STT prompt they cut exact-identifier WER from 0.74 to 0.49 on 40
   identifier-heavy utterances (Wilcoxon p 6e-5); another screen's
   identifiers changed nothing. Request → transcript: 0.261 s without the
   prompt, 0.262 s with it (Mac mini M1 everyday,
   [STT prompt export](latency/results/2026-11-05-m1-mini-stt-prompt.md)).
   Identifier recall was still only 0.27, so the domain correction step is
   still needed.

9. **Agent Harbor's ACP route costs nothing measurable.** Through `ah acp`,
   with account selection, the brain's "other" time (prompt assembly, the
   adapter, ACP, the relay and the access point) was 0.02-0.11 s per turn;
   starting the brain took 3.5-4.5 s, before the turn (brain export).

### Recommended production architecture

Each choice names the finding above that supports it, and the sections of
[specs/Voice-Channel.md](../../specs/Voice-Channel.md) it affects. The
spec changes drawn from it, SP1-SP9, were approved 2026-11-17 by Zahary
Karadjov and applied to the two voice specs;
[findings-spec-proposals.md](findings-spec-proposals.md) lists each with the
text it replaced, the finding behind it and its commit.

| Choice                                                                                                                                                                                                                                                                      | Supported by                                                                                                                                                  | Voice-Channel.md sections                                                                                                                   |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| The live responder is a speech-to-speech talker driven by a conductor; the agent (the brain) works in parallel and never speaks directly. The conductor owns turn detection, fans the audio out to the talker and STT, and inserts findings into the talker's conversation. | 1: the talker answers in about 1-3 s, the brain in 16-94 s without facts.                                                                                     | "Architecture"; "Real-Time Manager Call Orchestration"; "Persistent Voice Call Contract" (steps 4-5 assume a text reply passed through TTS) |
| The brain's first prompt carries pre-fetched workspace facts (repositories and their branches), as the live responder's prompt already carries a snapshot.                                                                                                                  | 2: 2.6 / 3.8 s against 29.3 / 33.7 s late.                                                                                                                    | "Live Responder Prompt Contract"; "Manager Thinking Assistant Contract"                                                                     |
| Keep amend and cancel of an in-flight brain request when the final transcript differs.                                                                                                                                                                                      | VMP-M5 deliverable 1, built and tested; it implements the interruption contract's "accept mid-answer corrections".                                            | "Live Responder Prompt Contract" (interruption contract): no change                                                                         |
| A finding must not wait behind the talker's own holding reply.                                                                                                                                                                                                              | 3: 1.81-13.73 s of waiting with pre-fetched facts.                                                                                                            | "Manager Thinking Assistant Contract" (reporting)                                                                                           |
| The talker must not state workspace facts; prompt instructions alone did not hold.                                                                                                                                                                                          | 4: 6 of 18 runs.                                                                                                                                              | "Live Responder Prompt Contract" (delegation contract)                                                                                      |
| Turn end: the VAD proposes the end (stop window 0.6 s) and a semantic turn-end model may retract it before any reply audio is heard.                                                                                                                                        | 6: retractions landed at most 0.19 s after the end (Mac mini M1 everyday; 32-37 ms on Mac M4, diagnostic), before the talker's first audible audio at 0.61 s. | "Persistent Voice Call Contract" (step 3)                                                                                                   |
| The talker gets incremental prefill, the leading-silence trim, a context of at most about 4000 tokens (MiniCPM-o on 24 GB), and screen context as mid-session items while the user is silent.                                                                               | 7.                                                                                                                                                            | "Live Responder Prompt Contract" (snapshot); "Source-Specific Context Snapshot APIs"                                                        |
| STT gets the on-screen identifiers as its prompt, ahead of domain correction.                                                                                                                                                                                               | 8.                                                                                                                                                            | "Transcription Pipeline", Stage 1                                                                                                           |
| The brain runs through Agent Harbor's ACP server, with account selection.                                                                                                                                                                                                   | 9.                                                                                                                                                            | "Manager Thinking Assistant Contract"                                                                                                       |

What the evidence does not decide:

- **Which talker is the default.** On Mac mini M1 the gpu talker (1.45 s), Grok
  in the browser (1.08-1.64 s) and ChatGPT in the browser (1.58-2.96 s) are
  close, and their figures are taken at different points (above). The
  conductor paths and both browser paths have spoken the brain's findings;
  the browser paths are slower (Grok 14.86 and 31.20 s, ChatGPT 10.23 and
  27.90 s, against 6.16-13.66 s on the conductor paths), because the note
  waits for the provider's own reply and is typed into the page, and on
  ChatGPT no transcript shows what was said. The local talker is not
  measured, and OpenAI Realtime is not tested.
- **Whether to send the brain the stable partial.** Early partials gave
  no gain without facts, and no run measured them against late with facts.
- **How a finding should reach the user while the talker is still
  speaking**: cutting the talker's reply, keeping holding replies to one
  sentence, or something else. None was measured. The operator chose
  holding replies of one short sentence, so the finding follows quickly
  without cutting anything (decided 2026-11-17 by Zahary Karadjov; SP4).
- **How to stop the talker from inventing facts.** Only the instruction was
  tested.
- **Turn end on real speech.** Smart Turn was measured on `say` speech only.
- **A fast first stage** (a quick model that decides "work or nothing" in
  under 1 s before the agent runs): not built or measured (latency/README.md
  "Next", item 4).

### Superseded and diagnostic figures

Kept for the record. Do not compare them with the table above.

- gpu talker before the VMP-M3 changes, **Mac M4 idle** (2026-11-02, VMP-M2
  talker): question 1.30, small talk 1.48, long 1.52, barge-in reply 1.42 s
  (commit prefill; [VMP-M2 export](latency/results/2026-11-02-m4-gpu-server-002.md)).
  The current talker was never measured on an idle Mac M4: VMP-M3's Mac M4 rerun
  stopped at 47 of 180 runs because Mac M4 never stayed under load 4.0.
- Grok, **diagnostic** (Mac M4 at load 8.3-33.5, headless, 2026-11-03):
  smalltalk 1.34, question 1.46, long 1.54 s
  ([diagnostic export](latency/results/2026-11-03-m4-browser-grok.md)).
- The brain on the loaded Mac mini M1 before the bench rules (2026-11-02,
  **diagnostic**, load 14-316): findings audible 14-17 s after the end of
  speech ([export](latency/results/2026-11-02-m1pro-gpu-server-002.md)).

## The brain contract

Every prototype except Moshi talks to the same brain so the comparison is
about the voice layer, not the model:

- `POST http://127.0.0.1:8787/v1/chat/completions`, OpenAI chat-completions
  shape, `"stream": true` returns server-sent `chat.completion.chunk` events.
  The `model` field is ignored.
- Behind it is one long-lived agent session (Claude Code, Codex, … presented
  as an ACP server by Agent Harbor). Only the **user messages after the last
  assistant reply** are sent to the agent (joined); the session itself holds the conversation, so
  earlier messages in the request are context the agent already has.
- Replies are meant to be spoken: the adapter asks the agent for short,
  conversational answers without Markdown.

Start it with `brain/run.sh` before any of the conversational prototypes.

## Conventions

- Every prototype has a Nix dev shell: `flake.nix` here, and its own
  `flake.nix` + `.envrc` (`source_up`, `use flake .`) in `livekit/`,
  `rust-call-core/`, `screen-context/` and `wake-and-voice-id/`. Run
  `direnv allow` here and in those directories once. Each entry script
  (`run.sh`, and the wake-and-voice-id scripts) enters its shell through
  `dev-shell.sh`: by `direnv exec`, which also layers the repository's shell
  (ACP adapters, the pinned Rust toolchain and Apple SDK), or, when the
  `.envrc` is not allowed, by `nix develop --profile` with only the
  prototype's flake. Both keep the shell alive across Nix garbage
  collection (nix-direnv's root in `.direnv/`, or the profile in
  `~/.cache/agent-harbor/voice-poc/gcroots/`), so the venvs built on its
  Python keep working.
- Python prototypes use [uv](https://docs.astral.sh/uv/) from that shell,
  with the shell's Python; each has a `run.sh` that sets everything up.
- Hosts are named `<host>.home.arpa`, never `<host>.local` (about 1 s per
  connection, `speech/README.md`). `check_fleet.py` checks that no `.local`
  default or old proxy host is left and that every dev shell enters.
- API keys are never kept in the repository. The Gemini key for the cloud
  talker is read from
  `~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key`
  (`$AGENT_HARBOR_VOICE_CREDENTIALS_DIR` replaces the directory) and handed
  to a run by `keys/with-gemini-key`. The team's copy is sealed in infra's
  dev-credentials and deployed there by home-switch; a third-party developer
  writes their own (`keys/README.md`, which also covers
  `just voice-gemini-key-setup`).
- Models and virtual environments live under
  `~/.cache/agent-harbor/voice-poc/`, never in the repository.
- Each prototype's README says what to listen for and reports what was
  measured (time from end of speech to first reply audio, memory, CPU).

## Trying them

Use headphones: none of the local-audio prototypes has echo cancellation,
so on speakers the assistant hears itself. Start the brain first
(`brain/run.sh`) for everything except Moshi, and run one prototype at a
time (they all compete for the GPU).

| Prototype            | Start                                                       | Talk to it                                |
| -------------------- | ----------------------------------------------------------- | ----------------------------------------- |
| Pipecat              | `pipecat/run.sh` (`--list-devices` to pick mic/speakers)    | Terminal; mic permission for the terminal |
| LiveKit Agents       | `livekit/run.sh`, wait for `registered worker`              | <http://localhost:8790> → Connect         |
| LiveKit (console)    | `livekit/run.sh console`                                    | Terminal                                  |
| Rust call core       | `rust-call-core/run.sh --headphones` (or `--wake Harbor`)   | Terminal                                  |
| Moshi                | `moshi/run.sh bench`, then `moshi/run.sh`                   | <http://localhost:8998> → Connect         |
| Wake word + voice ID | `wake-and-voice-id/record.sh`, then `evaluate.sh <session>` | Guided recording, then a report           |

What to listen for: how soon it answers after you stop; whether it waits
when you pause mid-sentence; how fast it stops when you interrupt; how
natural the voice is; whether it understood you.

Measured end of speech → first reply audio before the latency bench existed
(machine heavily loaded by the other prototypes, no results export and no
recorded host mode, so not comparable with "Findings" above):

| Prototype      | Fake brain                                                  | Real brain (Claude Code) | Barge-in stops after | Peak RSS    |
| -------------- | ----------------------------------------------------------- | ------------------------ | -------------------- | ----------- |
| Pipecat        | 0.8–1.25 s                                                  | 2.9–6.0 s                | 0.32–0.34 s          | 1.0–1.7 GiB |
| LiveKit Agents | 1.3–2.3 s                                                   | 2.7–4.9 s                | 0.5–0.6 s            | 1.4–2.8 GB  |
| Rust call core | 4.1–7.1 s                                                   | 3.9–9.5 s                | playback only        | 0.8–1.0 GiB |
| Moshi          | own model; ~0.5× real time under load (re-run `bench` idle) | —                        | full duplex          | 5.3 GB      |
