# Conductor

<!-- cspell:ignore deepdml -->

The program that runs the user's conversation with a speech-to-speech
**talker** while the **brain** (an agent) thinks in parallel
([../conductor-design.md](../conductor-design.md)). It owns the microphone
and speaker, detects turns, fans each turn out to the talker and to STT,
tells the brain what the user said and what the talker actually said, and
inserts the brain's findings into the talker's conversation at the next
natural pause. Everything it does is printed as a live timeline.

```
mic ─► Silero VAD + Smart Turn v3 ─┬─► talker (Realtime WS) ──────────────► speaker
  16 kHz                           │    ▲ "[from the agent] …"  │ transcript deltas
                                   │    │ (note scheduler)      ▼
                                   └─► STT ─► brain /v1/brain/events ◄── what it said
```

## As built

| File              | What it does                                                                                                                                                                                                                                                                                                                                                                     |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `conductor.py`    | CLI, the `Conductor` (state, fan-out, barge-in, brain loop, note delivery), file-mode driver, summary                                                                                                                                                                                                                                                                            |
| `turns.py`        | Silero VAD + Smart Turn v3 (the ONNX models bundled in `pipecat-ai`, driven directly, CPU) on a worker thread, as a gate or a veto ("Turn end: gate or veto"), pre-roll                                                                                                                                                                                                          |
| `talkers.py`      | `RealtimeTalker` (our Realtime subset, and OpenAI's GA dialect), `GeminiTalker` (Gemini Live), one normalized event stream                                                                                                                                                                                                                                                       |
| `stt.py`          | `POST /v1/audio/transcriptions` client, or MLX Whisper in-process                                                                                                                                                                                                                                                                                                                |
| `brain_client.py` | The brain protocol (below)                                                                                                                                                                                                                                                                                                                                                       |
| `transcripts.py`  | When a partial transcript is stable, and how the final one differs from it ("Early partials")                                                                                                                                                                                                                                                                                    |
| `scheduler.py`    | When a note may be spoken (pure logic)                                                                                                                                                                                                                                                                                                                                           |
| `audio_io.py`     | PortAudio mic/speaker (`sounddevice`), a droppable playback buffer, file-mode clock, stereo recorder                                                                                                                                                                                                                                                                             |
| `timeline.py`     | The live timeline                                                                                                                                                                                                                                                                                                                                                                |
| `fake_talker.py`  | A Realtime-subset server with canned replies (`say -o` audio), honours text injection, cancel and truncate; `--dialect ga` speaks OpenAI's event names                                                                                                                                                                                                                           |
| `tests/`          | Protocol handling (both dialects against the fake, Gemini against a mock exchange), note scheduling, conductor flow, brain prompts/parsing, early partials against the real brain process (`test_brain_amend.py`, a scripted ACP agent), the brain's latency breakdown, Smart Turn off the loop as gate and veto (`test_turn_modes.py`); live cloud tests (skipped without keys) |

Per user turn:

1. VAD reports speech: if the talker is answering or audio is playing, this
   is a **barge-in**: playback is dropped at once, `response.cancel` goes to
   the talker (plus `conversation.item.truncate` for OpenAI), and what the
   user actually heard is estimated from the played audio. Then the turn's
   audio (with 0.5 s pre-roll) streams to the talker as
   `input_audio_buffer.append` (resampled to 24 kHz; Gemini gets 16 kHz).
2. VAD pause → Smart Turn judges the audio so far, on its worker thread
   while the audio keeps streaming. With `--smart-turn gate` (the default)
   "incomplete" keeps the turn open and "complete" (or 3 s of silence) ends
   it; with `--smart-turn veto` the pause ends the turn at once and
   "incomplete" retracts that end ("Turn end: gate or veto" below).
3. Turn end, in parallel: `input_audio_buffer.commit` + `response.create`
   to the talker, and the turn's 16 kHz audio to STT.
4. STT text goes to the brain once the user has finished (a turn split by a
   pause is one request) and the talker's reply to it is done, or after
   `--brain-wait-talker` (2 s), so the brain knows whether the talker
   already answered. One brain request at a time; anything that happens
   meanwhile goes with the next one.
5. A note from the brain waits in the scheduler until the user is not
   speaking and has no turn open (with `--smart-turn veto`, nor a turn end
   Smart Turn may still retract), the talker is idle (nothing requested,
   generating or playing), and both have been quiet for `--note-grace`
   (0.6 s). Then it is inserted as `conversation.item.create` (role
   `system` by default, `--note-role user`), text
   `[from the agent] <note>\n(Tell the user this now, briefly and in your own words.)`,
   followed by `response.create`. Notes that pile up are spoken together.
   The talker's instructions say such items are the agent's findings, to be
   relayed in its own words.
6. When the talker's response ends, its transcript (the side channel) goes
   to the brain: what it said, or, if interrupted, roughly what was heard;
   and for notes, whether they were spoken or interrupted.

Robustness against real talkers: a `response.create` sent while a cancelled
response is still winding down is deferred until that response ends (and
retried if the talker refuses it); late audio of cancelled responses is
dropped; playback stalls (a talker streaming slower than real time) are
reported, not mistaken for the end of the reply.

## Turn end: gate or veto

`turns.TurnDetector` (`--smart-turn off | gate | veto`, `--vad-stop-secs`,
`--turn-fallback-secs`). Smart Turn never runs on the event loop: at the
VAD pause the turn's audio (from 0.5 s plus the VAD's start window before
speech was reported, as Pipecat builds it, at most 8 s) is copied and handed
to a one-thread worker (`SmartTurnWorker`); frames keep going to the VAD and
to the talker while it runs, and the verdict is applied, under the same lock
as the frames' events, the moment it is ready (`TurnDetector.listener` →
`Conductor._verdict`). The ONNX model releases the GIL while it runs, so a
thread is enough; the bench measures the event loop's lag during real
inference (`../latency/README.md` "Turn end").

- **off**: every VAD pause ends the turn.
- **gate**: a pause starts a judgement; "complete" ends the turn,
  "incomplete" keeps it open. Speech that resumes before the verdict makes
  it stale (ignored). After `--turn-fallback-secs` (3 s) of silence the turn
  ends whatever Smart Turn said. This does NOT behave identically to
  the inline gate VMP-M2 measured (`turns.py` at c580f4809 and fadea0ad5),
  which awaited Pipecat's analyzer at the pause:
  - The judged audio differs by a frame at each end. On the same VAD
    script, with speech reported at frame 40 and the pause at frame 60,
    the inline gate judged frames 6-59 and this one judges 5-60. It
    includes the pause frame (the inline gate appended it only after the
    verdict) and one more pre-speech frame: 35 frames before the speech
    report, counted in frames, where Pipecat's wall-clock window of 0.7 s
    left out the 35th frame back at real-time pacing. After a Smart Turn
    end the next turn's audio starts at the frame after the judged pause;
    the inline gate's restarted at the pause frame itself.
  - The verdicts can differ. Offline on the same Silero VAD states with
    the real model (`../latency/gate_compare.py`), dropping only the pause
    frame flips 7 of 94 verdicts on VMP-M4's 50 utterances at VAD stop
    0.2 s, 7 of 86 at 0.4 s and 4 of 76 at 0.6 s; the inline gate itself
    makes different decisions in 7, 7 and 5 of the 50. On the VMP-M2/M3/M5
    utterances no decision changes, but probabilities move by up to 0.12
    (`long.wav`'s mid-sentence pause: 0.882 inline, 0.765 now).
  - The pause frame and the frames that arrive while Smart Turn runs (its
    step is about 33 ms, so one or two 20 ms frames) now go to the talker
    and to STT's turn audio before the commit; the inline gate sent no
    frame after the pause of a turn it ended.
    `../latency/tests/test_gate_compare.py` pins both gates' segments, so a
    change to either is deliberate. The fallback is the same 3 s of silence,
    counted in frames.
- **veto**: the pause ends the turn at once ("provisional"): commit and
  `response.create` go to the talker as for any turn end, but STT waits.
  Then:
  - "complete" confirms it (`turn_confirmed`): STT runs on the turn's audio
    and the rest goes on as after any turn end;
  - "incomplete", or speech that resumes before the verdict, **retracts** it
    (`turn_retracted`). The reply it started is cancelled, whatever state it
    is in: a reply not yet started is cancelled as soon as the talker starts
    it; one being generated gets `response.cancel` and its later audio is
    dropped; one already playing stops at once, as at a barge-in (the
    talker is told what was played, `conversation.item.truncate`, and the
    brain later gets what was heard). The turn re-opens: it is the same turn
    (its number, its audio), the audio since the pause is streamed after all,
    Gemini gets a new `activityStart` (which stops its reply), and the
    Realtime input buffer is cleared for the rest. The next pause ends the
    turn provisionally again; the talker then has two user items and answers
    them together. A turn retracted while the user stays silent ends by the
    silence fallback (not provisional: it cannot be retracted). STT and the
    brain only ever see the whole turn.
  - What the user hears: normally nothing of the cancelled reply. Smart Turn
    answers 30-40 ms after the pause on Mac M4, while our talker's first audible
    audio comes at least 0.6 s after `response.create` (VMP-M3). Only a
    verdict later than that would let the start of the reply be heard and cut,
    exactly like a barge-in. What a retraction always costs is one started
    and cancelled talker response (its prefill work).

The report has, per turn, `turn_end_how` (`pause, Smart Turn may veto` for
a provisional end), `turn_confirmed` and `retractions` (when, how, the lag
after the provisional end, the reply's state then: `requested`,
`generating`, `playing`, `played`; audio received and heard); the events
log has `smart_turn_submitted`, `smart_turn_verdict` (p, inference seconds,
outcome: complete, incomplete, confirmed, vetoed, stale), `turn_confirmed`
and `turn_retracted`.

Chosen turn-end configuration (Mac mini M1, everyday use): `vad0.6-veto` (`--vad-stop-secs 0.6 --smart-turn veto`), final (decided 2026-11-07 by Zahary Karadjov). Measured on Mac mini M1, where the feature will be used, under its everyday load on 2026-11-05 ([../latency/results/2026-11-05-m1-mini-turn-end.md](../latency/results/2026-11-05-m1-mini-turn-end.md); `../latency/README.md` "Turn end on Mac mini M1"): 0.62 s median and 0.68 s p90 from the true end of speech, 13 of 44 pauses cut, 3 of 50 fallback ends, and the criterion picks it. One decision there differed between runs: in vad0.2-gate's first run the event loop stalled 0.44 s while Smart Turn judged h300a's 300 ms pause, its "complete" verdict arrived 0.07 s after speech resumed and was ignored as stale, so that run cut 24 pauses, not 25. The operator's ruling counts a disagreement a measured stall explains, in Mac mini M1 mode only, and `check_turn_results.py --host-mode m1-mini` prints the stall beside the result.

Chosen turn-end configuration (Mac M4, idle host): `vad0.6-veto`, provisional on Mac M4's own export: its latency is diagnostic until the bench's idle Mac M4 runs land ([../latency/results/2026-11-03-m4-turn-end.md](../latency/results/2026-11-03-m4-turn-end.md); `../latency/README.md` "Turn end"). The choice above does not wait for it: VMP-M4 is completed on the Mac mini M1 measurement (the operator retired its Mac M4 idle-latency check as superseded by the Mac mini M1 result, decided 2026-11-08 by Zahary Karadjov). No idle Mac M4 latency is measured, so this line stays provisional.

Why. On 50 `say` utterances with 44 mid-sentence pauses no configuration
met the bounds fixed before the runs (false cut-offs ≤ 10 %, fallback ends
≤ 10 %): Smart Turn v3 called 30-57 % of the pauses complete. The
criterion's rule for that case (lowest false cut-off plus fallback rate,
then the lower median latency, compared exactly) gives VAD stop 0.6 s with
Smart Turn: 13 of 44 pauses cut (none of the 300 and 500 ms ones), 3 of 50
turns ending only by the 3 s fallback, against 20/44 and 2/50 at 0.4 s and
25/44 and 6/50 at 0.2 s. Gate and veto make the same decisions there, so
both have the same rate, 0.355 (0.295 + 0.06). Picking veto over gate rests
only on the latency: veto ends the turn 33 ms sooner on Mac M4 (median 0.62 s
against 0.65 s after the true end of speech, at Mac M4 load 3.7-9.1, so
diagnostic) and 89 ms sooner on Mac mini M1 under its everyday load (0.62 s
against 0.71 s, measured), where Smart Turn's step takes 81-88 ms. Its 16 retractions all came 32-37 ms after the provisional end,
long before the talker's first audible audio. The cost of the 0.6 s window
is 0.4 s more than 0.2 s on every turn.

The default stays `--smart-turn gate --vad-stop-secs 0.2` for now. It was
kept while the VMP-M3 and VMP-M5 benches had runs to take, because changing
the default under them would mix two turn-end gates in one export. Since the
gate itself is not the inline gate VMP-M2 measured (above), their runs came
from a tree at c580f4809, the inline gate, not from this code (VMP-M4 in
the milestone file has the policy). Both have run (VMP-M3 on 2026-11-06,
VMP-M5 on 2026-11-14), so they no longer hold the default back. The other
condition, this choice's idle latency on Mac M4, was retired with VMP-M4's Mac M4
entry (Q8), so when to switch is open.

## The brain protocol

A new endpoint on the brain (`../brain/brain.py`); the existing ones are
unchanged:

```
POST http://127.0.0.1:8787/v1/brain/events
{"id": "4711-2", "name": "Harbor", "stream": true,
 "amends": "4711-1", "change": "differs",            (optional, see "Early partials")
 "events": [{"type": "conversation_start"},
            {"type": "user", "text": "Which repositories are in this workspace?"},
            {"type": "user", "text": "…", "partial": true},                       (--brain-early)
            {"type": "user", "text": "…", "corrects": "<partial>", "change": "extends" | "differs"},
            {"type": "talker", "text": "Let me check that for you."},
            {"type": "talker", "text": "Once upon a", "interrupted": true},
            {"type": "talker_interrupted", "heard": "…"},
            {"type": "note", "text": "…", "status": "spoken" | "interrupted" | "withdrawn"},
            {"type": "screen", "trigger": "speech_start" | "focus_change" | "start", "app", "window",
             "focus", "selection", "identifiers": [...], "text": "…", "sources", "errors"}]}  (--screen)
→ application/x-ndjson, one event per line as it happens:
  {"event": "accepted", "id", "t", "amends"?: {"id": "4711-1", "state": "running" | "completed" | …}}
  {"event": "working",  "id", "t", "tool", "kind"?, "status": "started" | "completed" | "failed"}
  {"event": "note",     "id", "t", "note": "The workspace holds about a dozen checkouts, …"}
  {"event": "done",     "id", "t", "status": "completed" | "superseded" | "cancelled" | "failed",
                        "note", "raw": "NOTE: …", "elapsed": 10.5, "stop_reason", "superseded_by"}

POST http://127.0.0.1:8787/v1/brain/cancel {"id": "4711-1"}
→ {"id": "4711-1", "state": "cancelled" | "completed" | "superseded" | "unknown", "cancelled": true | false}

GET http://127.0.0.1:8787/v1/brain/trace[?id=4711-1]   (each request's events, ACP trace, latency breakdown)
```

Without `"stream": true` the reply is the final event's fields in one JSON
object (`{"id", "status", "note", "raw", "elapsed"}`), as before. `"note"`
is the **first useful event**: it carries a finding the talker can speak.
`accepted` is an acknowledgement and `working` is progress; neither is a
finding.

Chosen over reusing `/v1/chat/completions` because the brain needs a
different role than "the voice" and a structured "note or nothing" answer.
The first request primes the agent session once: it is the silent thinking
partner of a talker that cannot see the workspace; it gets the user's words
(from STT) and what the talker said; if there is real work it does it and
replies `NOTE: <one or two spoken sentences, ≤ ~40 words>`, otherwise
exactly `NOTHING`; it must not repeat what the talker or its earlier notes
said. Each request is one `session/prompt` on the one agent session, so
requests normally run one at a time; the conductor runs them in the
background, so they never block the talker. `conversation_start` tells the
agent that a new conversation began (the agent session outlives conductor
runs and would otherwise skip questions it already answered).

An `amends` request does not queue behind the one it names. The brain marks
that request superseded at once: if it is still waiting, it never runs, and
the context it carried (everything but the partial words the amend
corrects: screen readings, what the talker said, note fates) goes to the
agent with the amending request instead, ahead of its own events, so it is
delivered exactly once (`carried_events` in the brain's trace). That
includes what the waiting request had itself carried over from one it
amended, so a chain of amends delivers each event once. If the waiting
request had itself stopped a running turn, the agent was never told so, and
the amending prompt tells it instead (once, `stopped` in the trace): reuse
the work only if both amends were `"extends"`, otherwise drop it. If
it is running, nothing is carried from it (its prompt has already reached
the agent); the brain sends `session/cancel` for its turn (only if that
turn is the one in flight), its stream ends with `status: "superseded"` and
no note, and the amending prompt tells the agent its work on the partial was
stopped (with `"change": "extends"`: reuse what it found; `"differs"`: drop
it). If it had already finished, nothing is cancelled and `accepted` says
`"state": "completed"`; its answer is the conductor's to discard.
`/v1/brain/cancel` does the same for a request without a successor.

## Early partials (`--brain-early`)

With `--stt-partials S`, the conductor re-transcribes the turn's audio every S
seconds while the user speaks. The rules are in `transcripts.py`:

- **Stable** (prefix stability): a partial is sent to the brain at once
  when it and the one before it (`--brain-early-agree`, 2) only grew: each
  begins with every word of the one before, after normalizing (lower case,
  punctuation, apostrophes and filler words such as "um" dropped), and it
  has at least `--brain-early-words` (3) words. "Which branch is the plant"
  then "Which branch is the platform" is a revision, not growth. On Mac M4 Smart
  Turn ends a short question 0.26 s after the end of speech, before another
  partial could repeat the last one, so the earlier rule (two partials in a
  row equal) never fired there; prefix stability fires on the partial that
  covers the end of speech, but also on a fragment while the user is still
  speaking.
- **Differs**: the final transcript is compared with the partial the brain
  got. `same` (equal after normalizing, or once spaces are removed: "plat
  form") confirms it: the early request stands and its answer is used.
  `extends` (the partial's words are a strict prefix of the final's: the
  user went on) amends the early request. `differs` (anything else: a word
  changed or was dropped) cancels it and restarts on the final words. Both
  go to the brain at once as an `amends` request with the final words
  (`corrects`, `change`), instead of waiting for the early request.
- **No stale answer.** A note from an early request is held until the final
  transcript confirms the partial (or the final transcription fails or is
  empty, when the partial stands). When the final differs, a held note is
  withdrawn (the brain is told, `status: "withdrawn"`), and a note that
  arrives later from the superseded request is dropped. So only answers to
  the words the user said are spoken.

## Screen context (`--screen mac`)

The design is in `../conductor-design.md` ("Screen context"); the code is
`screen.py`, and the costs of each source are in `../screen-context/README.md`.

**Summary** (`Snapshot.compact()`, the format the screen-context bench
measured, 60-160 tokens with 40 identifiers):

```text
app: Visual Studio Code
window: screen.py — conductor
focus: conductor/screen.py:42
selection: def stt_prompt(ids, max_chars)
visible: CappedItem voice-campaign capped_item max_tokens ScreenContext …
```

`focus` is the editor title's file plus the status bar's `Ln N`, until the
Accessibility source gives the focused element; `selection` comes only from
that source. `visible` is up to `--screen-ids` (40) identifiers from the
window's text (AX text first, then OCR), ranked by occurrences plus 2 for a
code-like token (snake_case, CamelCase, a.b, paths, kebab-case), ties in the
order first seen; keywords, common words, numbers, tokens under 3 or over
80 characters and commit-hash-like strings are dropped.

**The talker's item** is `[screen update] What is on the user's screen
now:\n<summary>`, at most `--screen-max-tokens` (2000) tokens by tiktoken
`cl100k_base` (UTF-8 bytes, an upper bound, if the tokenizer file cannot
load). Truncation is deterministic and total (any reading fits): identifiers
go first, from the lowest-ranked; then the selection is cut (longest prefix
that fits, plus "…"), then the window title, then the focus (an editor
title's project part makes it as long as the title), then the app name; only
a cap below the bare template cuts the item itself. If building the item
still fails, the talker misses that one reading (`error` in its record,
`screen_item_failed` in the events log); the brain has already been given it.

**When the screen is read** (`ScreenContext`):

- at VAD speech start, at once (a task: it never delays the turn);
- on a focus change: the front window is polled every `--screen-poll` (1 s;
  CGWindowList is fresh without an AppKit run loop), and a change of app,
  window or title is read once the front window has stayed the same for
  `--screen-debounce` (0.5 s) — so the effective debounce is the larger of
  the two (the debounce rounded up to whole polls), 1 s at the defaults — and
  only if it differs from the last reading's window;
- once at the start of the conversation.

One reading runs at a time; requests meanwhile are remembered as one (the
latest trigger) and run right after, so a burst of N requests gives at most
two readings.

**Where a reading goes**: the brain gets it in full (every identifier, the
visible text, the sources and any errors) as a `screen` event with its next
request, before that turn's user event, and only the newest one. The talker
gets the item only while the user is silent and the talker idle (no reply
requested, generating or playing): not mid-reply, and not during the user's
turn (the talker would prefill it after the user's audio, on the reply's
path). With `--smart-turn veto`, a turn end Smart Turn may still retract
counts as the user's turn, as it does for brain notes: the verdict may
re-open the turn, and the item would then sit inside it. It waits until
then, and a newer reading replaces it. A reading
whose item equals the last one queued is not sent again (`unchanged`), nor
is a reading whose content (everything but the trigger) equals the last one
the brain was given.
`--screen-stt-prompt` passes the latest reading's first 40 identifiers to
STT as its `prompt` (`screen.stt_prompt`: comma-separated, at most 600
characters, so inside Whisper's 224-token prompt window); the effect on word
error rate is in `../latency/README.md` ("STT prompt").

**Sources** (`ScreenSources`): `window()` (always), `ocr()` (Screen
Recording) and `ax()` (Accessibility). `--screen mac` runs
`../screen-context/run.sh source` as a warm child process
(`HelperSources`, JSON lines; `../screen-context/source.py`): the front
window from CGWindowList, ScreenCaptureKit with CGWindowListCreateImage as
fallback, Vision OCR accurate without language correction, no OCR when the
window's pixels are unchanged, and a locked screen or a blank capture
reported as an error (the summary then has the window fields only). `ax()`
returns None: the Accessibility source is the next step once its cost is
measured (`../screen-context/run.sh --only ax`), and plugs in as
`AxReading(focus, selection, texts)` without other changes.
`--screen-no-ocr` keeps the window fields only.

The report (`--report-json`) has `screen`: every reading's item (trigger,
times, sources, errors, tokens, kept and dropped identifiers, truncated
fields, when it was sent, or `unchanged` / `replaced`, or `error`), every
request, the coalesced count and `failures` (readings whose handler raised); the events log has `screen_reading` and
`screen_update_sent`.

## Running

The dev shell (`../flake.nix`, `direnv allow` in `PoC/voice-mode`) provides
uv, Python and PortAudio; `run.sh` enters it itself. Venv and models live in
`~/.cache/agent-harbor/voice-poc/conductor/`. Start the brain first
(`../brain/run.sh --responder none`) unless you pass `--brain none`. Use
headphones: there is no echo cancellation (`--half-duplex` mutes the mic
while the talker plays).

```bash
./run.sh                                         # mic/speaker; the cascade (STT auto, --llm, --tts), brain :8787
./run.sh --list-devices                          # then --input-device N --output-device M
./run.sh --config conductor.example.toml         # the cascade with gpu-server-002's STT (keys = flags)

# Talker backends: the cascade by default (as for calls); the others are experimental
./run.sh --llm URL --tts URL                     # the cascade's chat model and Kokoro ($VOICE_LLM_URL, $VOICE_TTS_URL)
./run.sh --talker ws://127.0.0.1:8770            # ../talker on this Mac (speech-to-speech)
./run.sh --talker ws://gpu-server-002.home.arpa:8770 # ../talker on gpu-server-002 (MiniCPM-o 4.5)
./run.sh --talker openai                         # OpenAI Realtime, OPENAI_API_KEY (--talker-model, --voice)
./run.sh --talker gemini                         # Gemini Live, the dev-credentials key file (../keys/README.md)
./run.sh --fake-talker                           # fake_talker.py on a free port
./run.sh --fake-ga                               # the fake in OpenAI's GA dialect, via --talker openai --openai-url

# STT backends (the brain's copy of the user's words)
--stt auto                                        # $VOICE_STT_URL, else http://127.0.0.1:8771 if up, else local
--stt http://gpu-server-002.home.arpa:8771 --stt-model deepdml/faster-whisper-large-v3-turbo-ct2
--stt http://127.0.0.1:8771                       # ../speech on this Mac
--stt local:small | local:turbo | openai | none

# Brain
--brain http://127.0.0.1:8787 | none             --name Bonny --persona "…"

# File mode: no devices, nothing played aloud; real-time paced
./run.sh --input-wav q1.wav [--input-wav q2.wav] [--barge-in-after 2] [--output-wav out.wav]
./run.sh --fake-talker --test                    # the three scenarios below, with say-generated WAVs
./run.sh --talker ws://gpu-server-002.home.arpa:8770 --test --stt http://gpu-server-002.home.arpa:8771 \
  --stt-model deepdml/faster-whisper-large-v3-turbo-ct2
FAKE_TALKER_ARGS="--hear http://gpu-server-002.home.arpa:8771 --hear-model deepdml/faster-whisper-large-v3-turbo-ct2" \
  ./run.sh --fake-talker --test --stt http://gpu-server-002.home.arpa:8771 --stt-model deepdml/faster-whisper-large-v3-turbo-ct2

./run.sh pytest -q                               # unit tests (live cloud tests skip without keys)

# Latency measurement (see ../latency/ for the bench that drives these)
--report-json run.json        # every stage of every turn, machine-readable (below)
--talker-prefill incremental  # our talker only: session.x_prefill = incremental | commit
--stt-partials 0.5            # re-transcribe the growing turn every 0.5 s while the user speaks (0 = off)
--brain-early                 # with partials: a stable partial goes to the brain at once
--context-file screen.txt     # appended to the talker's instructions as what is on the user's screen
--context-update screen.txt [--context-update-at 0]  # inserted mid-session as a system item
--screen mac [--screen-stt-prompt]  # screen context from the front window (above)
--audible-rms 300             # talker audio is "audible" from the first 20 ms window above this RMS
```

File mode feeds each WAV in real time, waits for the talker's reply to
finish (or, with `--barge-in-after S`, starts the next file S seconds into
it), and after the last one waits until the talker, the brain and any note
are done (`--max-wait`, 120 s). The recording is stereo: left the user's
input, right what the talker actually played (cut where it was interrupted).

## The timeline

Each line: wall clock, seconds since the current turn's speech began,
seconds since its end of speech, and the event:

```
  18:24:36.51   +0.20s         speech detected (VAD)
  18:24:39.20   +2.90s  +0.66  pause (0.2s of silence): end-of-turn check
  18:24:39.20   +2.90s  +0.66  turn complete (smart turn, p=0.99) -> talker + STT
  18:24:39.88   +3.58s  +1.34  STT heard: 'Which repositories are in this workspace?' (0.68s)
  18:24:40.93   +4.62s  +2.38  talker first audio (2.38s after end of speech)
  18:24:41.91   +5.61s  +3.37  brain asked: 'Which repositories are in this workspace?'
  18:24:44.37   +8.07s  +5.83  talker said: "Let me check. I'll look up which repositories are in this workspace."
  18:24:45.96   +9.66s  +7.42  brain note after 4.0s: 'The workspace holds about a dozen checkouts. …'
  18:24:46.02   +9.72s  +7.48  talker finished speaking (playback stalled 1x, 0.1s in all, waiting for the talker)
  18:24:46.62  +10.32s  +8.08  note injected (0.66s after it arrived): 'The workspace holds about a dozen checkouts. …'
  18:24:48.07  +11.76s  +9.52  talker speaking the note (1.44s after injection)
  18:25:03.26  +26.95s +24.71  talker said: 'This workspace has about a dozen checkouts, including agent-harbor, …'
```

Other events: `speech again: same turn` (a pause Smart Turn judged
incomplete), `pause (0.2s of silence): turn ends -> talker (Smart Turn may
still veto; STT once it stands)`, `turn end stands (smart turn, p=0.97, 33
ms after it) -> STT`, `turn end withdrawn (Smart Turn says the user is not
done, p=0.08, 33 ms after it): reply cancelled, nothing of the reply was
heard; the turn goes on` (`--smart-turn veto`), `Smart Turn's verdict
(p=…) came too late to count`, `interrupted: talker stops (1.5s of its reply was heard)`,
`talker was cut off; it had generated …, the user heard ~…`, `the user went
on before the talker spoke` (a turn that ended too early: the pending reply
is cancelled and the talker answers both parts), `talker still stopping its
cancelled reply`, `talker audio ran dry` / `resumes after a gap`, `brain:
nothing to add`, `talker heard: …` (the talker's own input transcription,
when it sends one), errors. A per-turn summary (ms from end of speech: turn
end, talker first audio, STT, brain done, note injected), the note
latencies, peak RSS and CPU follow at the end.

## Latency report (`--report-json`)

One JSON per run: `meta` (arguments, talker session echo, whether the talker
echoed `x_prefill`, STT, load average at start and end, how far file-mode
feeding fell behind real time, and `talker_clients_max`: the most clients our
talker reported connected at once during the run, 1 when the conductor had it
to itself, null for a talker that does not report it;
`../talker/README.md`), `utterances`, `brain_requests`,
`context_updates` and `events` (the raw log: every stage with its wall
time and VAD turn).

Each utterance (one input WAV; one or more VAD turns when Smart Turn split
it) has the same stages four ways: `absolute`, `from_true_end`,
`from_true_start` and `from_vad_end`. File mode knows the **true** start and
end of speech exactly (the clip's first and last voiced 20 ms windows, at
the moment they were fed), so latency is measured from there; the VAD's own
estimate (`vad_eos`, `vad_speech_start`) is recorded beside it. Live mode has
only the VAD's.

| Stage                                                    | What                                                                         |
| -------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `vad_speech_start`, `vad_speech_detected`                | the VAD's speech start estimate, and when it said so                         |
| `talker_first_append`, `talker_last_append`              | first and last audio batch sent; every batch is in `talker_appends`          |
| `vad_eos`, `vad_pause`                                   | the VAD's end-of-speech estimate; its pause event (after `--vad-stop-secs`)  |
| `turn_complete`                                          | end of turn (Smart Turn, its probability in `smart_turn_p`, or the pause)    |
| `turn_confirmed`                                         | `--smart-turn veto`: when Smart Turn confirmed the provisional end           |
| `commit_sent`, `talker_committed`                        | `input_audio_buffer.commit` sent; `input_audio_buffer.committed` received    |
| `talker_response_created`, `talker_first_text`           | `response.created`; first transcript delta                                   |
| `talker_first_audio_chunk`, `talker_first_audible_audio` | first audio chunk; first chunk with a window above `--audible-rms`           |
| `playback_start`, `audible_playback`                     | the reply starts playing; its first audible sample plays                     |
| `stt_request`, `stt_result`                              | final transcription request and result                                       |
| `stt_partial_first`, `stt_partial_matched_final`         | first partial; first partial equal to the final transcript after normalizing |
| `brain_sent`, `brain_first_event`, `brain_done`          | the last brain request: sent, response headers (≈ `accepted`), `done` event  |
| `brain_first_note`                                       | the first `note` event of a request that was not superseded                  |
| `brain_early_sent`, `brain_early_done`                   | `--brain-early`: the request carrying the stable partial                     |
| `note_injected`, `note_spoken`, `note_audible`           | note inserted; its playback starts; its first audible sample                 |
| `barge_in_stop`                                          | playback dropped because the user spoke over the talker                      |

`partials` lists every partial (audio length, latency, text, whether it
finished after the turn ended), and `talker_timing` every `x.talker.timing`
event our talker sends (`prefill_chunk`, `commit_prefill`, `queue_wait`,
`response_wait_pending`, `first_text`, `first_audio`, `context_prefill`,
`text_item_prefill`, `replay`, `rollback`, `oom_recovery`: server-side durations). The timeline shows those too
(`prefill_chunk` once per turn plus slow ones). `talkers.py` passes every
event it does not interpret through (`other`), so new server events never
break the conductor.

In file mode the timeline's second column is the true end of speech, and a
`true end of speech (file mode)` line marks it.

`brain_requests` lists every brain request: its `id`, `early`, `amends`
and `change`, when it was sent, its streamed events (`stream`, with arrival
times), `first_note`, `status`, `note`, and for an early request whether it
was `superseded`, `confirmed`, its `held_note` / `withdrawn` note, or a
`dropped_note`. The rules are in "Early partials" above; the bench that
measures them is `../latency/brain_bench.py`.

## Measured (2026-10-20, M1 Pro under heavy load from other sessions, load average 20–30)

File mode, `say` (Samantha) WAVs, real brain (Claude Code, `--responder none`).

| Scenario                                                                  | Fake talker (STT and fake's hearing on GPU server 2)                                                                                      | GPU server 2 talker (MiniCPM-o 4.5)                                                                                                                                                                  |
| ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1. "Hi there, how are you doing today?"                                   | split at the comma (Smart Turn p=0.97), reply to both parts; first audio 1.5 s after end of speech; brain: nothing to add (7.4 s)         | same split; first audio 3.2 s; "I'm doing great, thanks for asking! How about you?"; brain: nothing (6.2 s)                                                                                          |
| 2. "Which repositories are in this workspace?"                            | "Let me check that for you." at 2.5 s; brain note at 13.5 s (10.5 s of agent work); injected 0.03 s after it arrived; spoken 0.65 s later | "Let me check. I'll look up …" at 2.4 s; note at 7.4 s (4.0 s: the session already knew); injected 0.66 s after it arrived (waited for the talker to finish + grace); spoken 1.44 s later, rephrased |
| 3. Long story, interrupted 2 s in by "Never mind, tell me a joke please." | talker audio stops 0.20 s after the user starts (VAD start window; the flush itself is immediate); joke at 1.2 s                          | stops 0.21 s after; joke at 3.9 s (waited for the talker to finish cancelling)                                                                                                                       |

- End of speech → turn complete: 0.25–0.95 s (VAD 0.2 s + Smart Turn).
- STT (whole utterance, from turn end): GPU server 2 faster-whisper
  large-v3-turbo 0.4–1.1 s; MLX Whisper small in-process 37–86 s and the
  local speech service 37 s, both because the Mac's GPU was saturated by
  other work at the time (normally well under a second).
- Brain: "nothing to add" 2.4–8.4 s; the repositories question 10.5–23.6 s
  of agent work (it lists the directory; shell commands are refused in
  read-only mode).
- Conductor: ~100–120 MiB peak RSS, ~10 % of one core (with HTTP STT).

## Limits and open issues

- Live microphone/speaker mode is implemented (PortAudio via
  `sounddevice`) but was not exercised here; everything above is file mode.
- OpenAI Realtime and Gemini Live are untested live (no keys): the OpenAI
  client is tested against the fake in the GA dialect (session shape, event
  names, truncate), Gemini against a mock exchange. `tests/test_live_cloud.py`
  runs when `OPENAI_API_KEY` / `GEMINI_API_KEY` are set (for Gemini, run it
  as `../keys/with-gemini-key ./run.sh pytest tests/test_live_cloud.py`,
  which sets `GEMINI_API_KEY` from the key file). Model names
  (`gpt-realtime`, `gemini-2.5-flash-native-audio-preview-09-2025`) may need
  `--talker-model`. The Gemini key is read from the environment only and
  sent in the `x-goog-api-key` header, never in the WebSocket URL, so no
  handshake error or log that repeats the URL carries it. Keep the key in
  the process environment for one run; never write it into this repository.
  `./run.sh --talker gemini` loads it from the dev-credentials key file,
  `~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key`,
  its only source; `../keys/with-gemini-key -- <cmd>` does the same for any
  command (`../keys/README.md`, which says how the file gets there; VMP-M8 in
  `milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org`).
- GPU server 2 talker: streams slower than real time (1 s audio chunks
  with gaps, up to 7 stalls and 4.9 s of silence in one reply), takes 1–10 s
  to finish a `response.cancel`, and once began the reply after a cancel
  mid-sentence ("You? How's your day going?").
- Smart Turn ends "Hi there," as a complete turn; the conductor recovers
  (cancels the pending reply; the talker answers both items) but the talker
  pays an extra cancel.
- Barge-in triggers on any VAD speech (a cough interrupts). No echo
  cancellation: use headphones or `--half-duplex`.
- The brain is one agent session: one conductor per brain, and after
  `/v1/brain/events` has primed it as the thinker, restart it before using
  it from the other prototypes' `/v1/chat/completions`. A correction of an
  early partial supersedes the request in flight (above); any other user
  turn made while the brain works reaches it with the next request.
- Notes are relayed by the talker in its own words; nothing checks that it
  kept the facts. The fake talker's `say` synthesis can itself be slower
  than real time on a loaded Mac (its "ran dry" lines).
