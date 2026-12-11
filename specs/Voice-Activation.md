---
title: Voice Activation
status: Draft
last_updated: 2026-11-24
---

# Voice Activation

<!-- cspell:words VAD -->

> **Status:** The Manager name, wake detection and voice enrollment sections are carried over
> with their approvals of 2026-11-03 and 2026-11-15 and their implementation status unchanged;
> the rest is ☐ Planned.

## Summary

How voice input starts and stops on every Agent Harbor surface: the activation modes
(click-to-talk, hold-to-talk, an open microphone during a call, always-on listening), the wake
phrase that starts an utterance in always-on mode — the Manager's name, chosen by the user — the
voice enrollment that lets the listener recognise its user, and the desktop's global audio entry.
What happens to the captured speech is specified in [Voice Transcription](Voice-Transcription.md),
[Voice Read-Back](Voice-Read-Back.md) and [Voice Dictation Intents](Voice-Dictation-Intents.md);
calls in [Voice Channel](Voice-Channel.md).

_This spec was split out of [Voice Channel](Voice-Channel.md) on 2026-11-21, approved 2026-11-21
by ZK. The sections moved here verbatim keep their anchors and their approvals._

## Goals

- One set of activation modes for every voice surface: the WebUI, the launcher, the editor
  extensions, the CLI and calls. A surface's PRD names the modes it offers and does not redefine
  them.
- No audio is captured without a visible recording indicator.
- Always-on listening is off by default, offered unchecked, and disclosed while it runs.

## Non-Goals

- What the captured speech is for, and where it goes: see
  [Voice Dictation Intents](Voice-Dictation-Intents.md).
- Calls: see [Voice Channel](Voice-Channel.md). This spec defines only the open-microphone mode a
  call uses.
- Voice input in the TUI session viewer, and voice over ssh or tmux, for now: a TUI or `ah task`
  reached on another host over ssh and tmux has no path to the microphone of the user's device.
  Voice input runs on the device where the microphone is
  ([the issue](../issues/2026-11-25-voice-input-has-no-path-from-the-users-microphone-to-an-ah-tui-or-ah-task-reached-over-ssh-and-tmux.org)).
  _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

## Activation Modes

Every voice surface offers some of these modes, and each mode is defined once, here. Each has a
start, an end and an indicator. The end of a mode is the explicit end of input that
[Voice Read-Back → When the Read-Back Comes](Voice-Read-Back.md#when-the-read-back-comes) waits
for.

| Mode                | Starts                                                        | Ends                                                                                                                                                        | Indicator                                                                         |
| ------------------- | ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| **Click-to-talk**   | a press of the surface's microphone control                   | a second press, or a spoken closing phrase ([Voice Read-Back → Closing phrases](Voice-Read-Back.md#closing-phrases))                                        | the control shows recording until the end                                         |
| **Hold-to-talk**    | holding the control or the shortcut                           | its release                                                                                                                                                 | recording while held                                                              |
| **Open microphone** | answering a call (calls only)                                 | the call's end; each turn ends by the call's VAD policy ([Voice Channel → Persistent Voice Call Contract](Voice-Channel.md#persistent-voice-call-contract)) | the call's recording state, always visible                                        |
| **Always-on**       | the wake phrase ([Always-On Listening](#always-on-listening)) | the end of the utterance after it                                                                                                                           | the always-on indicator while listening; recording while an utterance is captured |

The modes come from the voice input that the retired WebUI Input Required Modal offered
([WebUI-PRD.md](WebUI-PRD.md)), the editor extensions' voice input and the call surfaces.

## Always-On Listening

Outside a call, always-on mode forwards audio only when the wake phrase — the Manager's name,
followed by the optional `leader_suffix` ([Desktop Global Audio Entry](#desktop-global-audio-entry))
— is accepted. The phrase is activation metadata and is stripped before delivery.

An accepted Manager wake does not start a call. A call starts from a call request, an urgent call
([Voice Channel](Voice-Channel.md)), or a voice app whose mode is `call`, once its trigger is
verified ([Voice Apps](Voice-Apps.md)). Always-on input is **ambient**
([Voice Apps → Ambient and explicit input](Voice-Apps.md#ambient-and-explicit-input)), so what an
accepted Manager wake starts depends first on whether the user is present at the device that
heard it ([Voice Apps → The desktop's always-on Manager wake](Voice-Apps.md#the-desktops-always-on-manager-wake)):

- **The user is present at that device:** Notification Routing's presence tracker counts the user
  at the screen there ([Notification Routing → Whereabouts](Notification-Routing.md#whereabouts)),
  within its input window (60 s by default). The utterance then depends on what the user is looking at:
  - When the focused window shows an Agent Harbor session waiting for input, the utterance is
    feedback to that session ([Voice Dictation Intents → Intents](Voice-Dictation-Intents.md#intents),
    `feedback`).
  - Otherwise it is a request to the Manager Agent, whose intent is parsed
    ([Voice Dictation Intents → Intent Parsing](Voice-Dictation-Intents.md#intent-parsing)).
- **Otherwise** (no input within that window, the OS session locked, or the user at the screen on
  another device), it becomes a proposal card that does nothing until the user taps it
  ([Voice Apps → Authority levels and escalation](Voice-Apps.md#authority-levels-and-escalation)).
  The spoken "OK" of the read-back never stands in for presence.

_Amended for voice apps (D4, D6, D10), approved 2026-11-27 and 2026-11-29 by ZK
(voice-apps questions 2, 3 and 5; relayed by voice-mgr)._

Either way it is read back before it is sent ([Voice Read-Back](Voice-Read-Back.md)). During a
call, follow-up utterances need no wake phrase. Every origin uses the same ASR/TTS backends and
artifact-retention policy, so a Telegram call, a WebRTC call and an always-on utterance on the
desktop produce comparable transcripts, audio artifacts and Manager Agent messages.

## Desktop Global Audio Entry

The Tier-1 desktop process provides two global audio entry surfaces that feed the
same pipeline ([Voice Transcription](Voice-Transcription.md) →
[Voice Read-Back](Voice-Read-Back.md) →
[Voice Dictation Intents](Voice-Dictation-Intents.md)):

- **Hold-to-talk shortcut**: press and hold a configurable global shortcut to
  record; release to finalize and send.
- **Always-on leader keyword**: when explicitly enabled, listen for
  `{name}, ...`, the Manager's name at the start of an utterance, and capture
  the utterance following that prefix.

Both surfaces must reuse the `ah task --voice-input` /
`ah task --voice-prompt-file` path exactly. The shared path owns audio
normalization, ASR, domain correction, intent parsing, and Manager Agent routing.
Tier-1 may capture audio and show state, but it must not carry a divergent ASR
implementation or a separate intent parser.

Microphone capture is one interface, defined once in the `ah-voice` crate
([Voice Backend System → Crate Architecture](Voice-Backend-System.md#crate-architecture)),
and every surface that captures the microphone implements it: the desktop
hold-to-talk, the Electron app and the WebUI. A surface supplies its platform's
audio source; the capture path behind it is built once, not per surface.
_Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

Linux implementation details and measurements are tracked in
[Linux-Desktop-Audio-Entry.md](../docs/research/Linux-Desktop-Audio-Entry.md). In
short: X11 uses the existing global-hotkey path, Wayland uses the XDG
GlobalShortcuts portal when available, and microphone capture stays on CPAL.
Outstanding macOS and Windows work is tracked in
[Desktop-Audio-Platform-Backlog.md](../docs/research/Desktop-Audio-Platform-Backlog.md).

<a id="desktop-recordings-on-disk"></a>
**Recordings on disk.** Tier-1 hands each clip to `ah task --voice-prompt-file` as a WAV file
(`ah_voice::VoiceCaptureStore`), in `<cache>/agent-harbor/voice-captures`:
`$XDG_CACHE_HOME/agent-harbor/voice-captures` (default `~/.cache/…`) on Linux,
`~/Library/Caches/agent-harbor/voice-captures` on macOS and
`%LOCALAPPDATA%\agent-harbor\voice-captures` on Windows. Without a cache directory it is
`agent-harbor-voice-captures-<uid>` in the system temp directory (`agent-harbor-voice-captures-user`
on Windows, whose temp directory is already per-user).

- The directory is created mode `0700` and each clip with `O_CREAT|O_EXCL|O_NOFOLLOW` and mode
  `0600`, then `fchmod`ed to `0600` before its first byte is written, so no umask and no instant
  leaves a clip readable by another local user. A directory that is a symlink or belongs to
  another user is refused, and nothing is recorded to it. On Windows the per-user profile's
  inherited owner-only ACL applies.
- At startup, and hourly while it runs, Tier-1 tightens the directory and every file in it to
  owner-only (what older builds left at `0755`/`0644`) and deletes the clips past the retention
  policy. Every deletion is logged to the background process's diagnostics (stderr), one line per
  clip.
- **Upgrading.** The first sweep of the directory dates a `.first-sweep` marker in it. Clips older
  than the marker, which an older build kept forever, stay for the keep window (`keep_audio_days`,
  30 days by default) from then, and are deleted after it; the first start deletes none of them,
  and logs how many it kept.
- **Retention.** A clip is deleted once it has been transcribed. `save_audio = true` keeps clips
  for debugging, for `keep_audio_days` (30 by default) after they were recorded. A clip whose
  transcription failed stays for a 24-hour retry window (or the keep window, if longer), then is
  deleted. Speech the always-on listener heard that was not addressed to Agent Harbor is deleted
  at once, whatever the setting. The background process takes both settings from
  `--voice-save-audio` / `AH_BACKGROUND_VOICE_SAVE_AUDIO` and `--voice-keep-audio-days` /
  `AH_BACKGROUND_VOICE_KEEP_AUDIO_DAYS`; it does not read the `[voice.desktop]` keys yet
  (`issues/2026-11-03-voice-channel-names-voice-desktop-always-on-keys-the-background-process-never-reads-and-the-leader-is-never-read-from-config.org`).

_Issue #571 (security fix, 2026-12-11): recordings were kept forever at `0644` in a `0755`
directory. The private modes, the startup tightening and delete-after-transcription as the
default (`save_audio` was `true`) await the owner's approval._

The wake phrase is the Manager's name followed by the request, with no fixed
word in between. For example, a user who named the Manager Vega says:

```text
Vega, run the tests
```

The leader token is the name the user gives the Manager Agent in onboarding
([Manager Name, Wake Detection and Voice Enrollment](#manager-name-and-voice-enrollment)).
The name has no configuration default and no fallback
([The name is the leader token](#the-name-is-the-leader-token)), and "Harbor"
is never a default, a fallback or a suggestion. Until the user has chosen a
name, always-on listening does not run
([Before a name is chosen](#before-a-name-is-chosen)). An optional
`leader_suffix`, empty by default, lets a user who prefers it require a word
after the name (`Vega, please ...`).

The leading phrase is activation metadata, not prompt content. The content sent
to the Manager Agent is the remainder of the utterance after the recognized
prefix, plus normal voice metadata such as transcript confidence, correction
details, and optional saved-audio path.

Always-on mode is off by default. Onboarding offers it, unchecked, in its
Manager name and voice step
([User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup)).
When enabled, it must be visibly disclosed in
the tray/menu, bound by max-duration and silence-timeout settings, and separately
measured for resident memory, idle CPU, threads, and open audio-device cost. The
baseline Tier-1 process must not keep ASR/TTS models, semantic-index data, or
large rolling buffers resident when always-on is disabled.

<a id="manager-name-and-voice-enrollment"></a>

## Manager Name, Wake Detection and Voice Enrollment (☐ planned, approved 2026-11-03 by ZK)

<!-- cspell:words sherpa gigaspeech TitaNet onset mishearings Wiggles Vega Onyx Bonny Rackham Galleon Kiki Zuzu Bowser Euler Altair Rigel Polaris Kraken Hermes Jarvis Siri Alexa -->

_Status:_ ☐ planned, not implemented. The operator, ZK, approved
this section on 2026-11-03 with the answers recorded under
[Decisions](#manager-name-decisions) (drafted for VMP-M9 of
[2026-11-02-Voice-Mode-Prototypes](../milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org)).
Three subsections were written on 2026-11-04 to carry out those answers and
are the implementing agent's wording, approved 2026-11-15 by ZK:
[Before a name is chosen](#before-a-name-is-chosen) (MN-Q10),
[The suggestion pool](#the-suggestion-pool) (the suggestion-pool answer and
MN-Q3) and
[How the listener learns every name](#how-the-listener-learns-every-name)
(MN-Q8). The questions they could not settle (MN-Q14 to MN-Q17) were decided
2026-11-04 by ZK and are recorded under
[Decisions](#manager-name-decisions) with the others; the text those answers
settle is marked as decided where it stands. MN-Q18, decided 2026-11-03 and
2026-11-06 by ZK, settles how onboarding asks for the name (a
Category and a Name dropdown with a default selection the user confirms); with
it, the admitted names by category and the names kept out were written into
[The suggestion pool](#the-suggestion-pool). It replaced the 2026-11-04
wording of a grid of names grouped by style with nothing preselected. Its
default selection, Classical and stars → Vega, was confirmed 2026-11-12 by ZK
([User-Onboarding.md → Decisions for this step](User-Onboarding.md#manager-name-onboarding-decisions)).
Each rule cites what the prototype in `PoC/voice-mode/wake-and-voice-id/`
measured (`name-selection.md`, `README.md` and its reports, October and
November 2026). The onboarding step
that asks the user for the name is
[User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup).

### The name is the leader token

The Manager's name is the leader token of
[Desktop Global Audio Entry](#desktop-global-audio-entry): the word the user says
first (for example "Vega, run the tests", for a user who named it Vega) to
address the Manager, outside a call in always-on mode and in speech generally.
The user chooses it in onboarding, in a step that cannot be skipped: the user
always picks a suggested name or types one. The step opens with a suggested
name already selected (MN-Q18), which the user confirms or changes; that
selection is not a default name. There is no configuration default, no
fallback, and no value used before the user has confirmed a name. A name used
as an example in this or any other spec is only an example. The name is
activation metadata and is stripped before Manager Agent delivery, as that
section already requires.

The wake phrase is the name alone at the start of the utterance, `{name}, …`,
which is what the prototypes measured (MN-Q1). `leader_suffix` is empty by
default; a user may set one, and the say-it check then measures the phrase with
the suffix.

<a id="before-a-name-is-chosen"></a>

### Before a name is chosen

_Written 2026-11-04 to carry out MN-Q10; approved 2026-11-15 by ZK. The
first and last items below (the `NoManagerName` reason and the tray item,
and onboarding without a person to answer) were decided 2026-11-04 by ZK (MN-Q14, MN-Q15)._

Nothing supplies a name in place of the user's choice. Until
`voice.desktop.leader` resolves to a name for a workspace
([Configuration](#manager-name-configuration)):

- The always-on listener does not listen for that workspace. When no workspace
  has a name, the listener does not run at all, and switching always-on on is
  refused: `ModeStatus.unavailable_reason` for `AlwaysOnVoice` is
  `ModeUnavailable::NoManagerName`, rendered "Name your Manager first"
  ([User-Onboarding.md → Data Structures](User-Onboarding.md#data-structures);
  MN-Q14). The tray item, whose label would otherwise carry the name, reads
  **Listen for your Manager's name** and is shown disabled. Clicking it does
  not switch the listener on; it opens the naming step (Settings → Voice,
  [User-Onboarding.md → Redoing it and reaching it directly](User-Onboarding.md#manager-name-redoing-it)).
  No name is filled into the label.
- Hold-to-talk, voice memos, `ah task --voice-input` and real-time calls need no
  name and work as before.
- An installation updated from a version that listened for the built-in
  `Harbor, please …` stops listening for it. A leader the user set themselves
  (in configuration, `--voice-leader` or `AH_BACKGROUND_VOICE_LEADER`) is the
  user's choice and is kept, `Harbor` included. A user who completed onboarding
  before the naming step existed is offered the step once
  ([User-Onboarding.md → Redoing it and reaching it directly](User-Onboarding.md#manager-name-redoing-it)).
- Onboarding without a person to answer (`ah onboard --non-interactive` or
  `--defaults`) cannot choose a name. It finishes every other step and leaves
  naming to the next interactive run, which offers the step once (MN-Q11). A
  script that knows the name passes it with `--manager-name <NAME>`
  ([User-Onboarding.md → Onboarding without a person to answer](User-Onboarding.md#manager-name-non-interactive);
  MN-Q15). It never writes a name in its place, not even the naming step's
  default selection (MN-Q18), and always-on voice stays unavailable
  (`NoManagerName`) until a name is chosen.

### Wake detection stages

The always-on listener splits "was `{name}, …` meant for the Manager?" into
stages. The measurements that justify each rule are in the prototype's README
(synthetic set, 8 macOS voices) and `report-me.md` (the developer's own 41
recordings).

1. **Keyword spotter.** The always-on listener runs an open-vocabulary keyword
   spotter in front of the transcript match it uses today (MN-Q2). The spotter
   measured is sherpa-onnx KWS, `gigaspeech-3.3M`: 6 MB, about 1.7% of one
   core. It accepts any name through its tokenizer, so a name the user types
   needs no training run. A dedicated wake model (openWakeWord) detects only
   the phrase it was trained on and needs one training run per name, so it
   does not fit a name each user chooses. The spotter fires about 0.7 s after
   the name starts. Only an utterance the spotter accepts is transcribed; the
   resident budget is in
   [Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword).
2. **Onset rule.** For a Manager name and every other `leader` trigger, a
   spotter hit MUST count only when the name starts within
   `[voice.desktop] onset_window_ms` (500 ms by default) of the VAD speech onset
   of its segment. A voice app's `phrase` trigger has no onset
   rule; its verifier decides instead
   ([Voice Apps → The verifier](Voice-Apps.md#the-verifier); amended
   2026-11-27, approved by ZK, voice-apps question 2, D1;
   relayed by voice-mgr). On the synthetic set this
   removed every mid-sentence hit ("the harbor", "Honestly, harbor seals":
   24/32 to 0/32) and kept every name-first utterance (the gap was 0.32 s at
   most).
3. **Name confirmation from the transcript.** The listener SHOULD confirm the
   name from the transcript the pipeline produces for the utterance anyway
   (after [domain error correction](Voice-Transcription.md#stage-2-domain-error-correction)), and drop
   the turn when its first word is clearly another word. This is today's
   transcript match (`ah task create --voice-required-leader`), now run only on
   the utterances stages 1 and 2 accepted. A small dedicated recogniser MUST
   NOT be a hard gate: whisper tiny.en misheard the name in every one of the
   developer's utterances and dropped 38% of the synthetic positives.
4. **Speaker verification**, only when the user has enrolled (below): the
   utterance's speaker embedding is compared with the enrolled profile, once
   per accepted wake. It does not help against near-misses the user says
   themselves ("Harper, …"). When verification rejects a wake, the tray shows a
   subtle "heard, not acting" cue (MN-Q6) and nothing is sent.

### Vetting rules for a name

A name is offered or accepted only when it passes these rules. They come from
`name-selection.md` → "What makes a good name" and the candidate tables. Rules
3 and 5, the pool's bar and the [say-it check](#the-say-it-check) are measured
with the keyword spotter of stage 1.

1. **It reads as a name and is rare in conversation.** Ordinary words
   (Mentor, Sage, Flint), homophones of common words (Sirius / serious), very
   common first names and existing assistants (Alexa, Siri) are excluded.
2. **Two clear syllables with distinct consonants** do best (Wiggles,
   Sprocket, Biscuit, Alfred, Vega, Onyx). Repeated syllables (Kiki 4/24,
   Zuzu 1/24 detected) and long, vowel-heavy names (Orion 9/24, Polaris 0/24)
   do worst. Short is not a penalty in itself.
3. **The spotter can represent it.** The phone-based spotter needs a
   pronunciation for a name missing from its lexicon (Kraken and Rackham were
   given one by hand). Letter names are weak for a small spotter: "PA" was
   caught 0/6 by the word-piece model and 4/6 by the phone model only with a
   hand-written letter pronunciation, although Whisper heard it 6/6. The
   prototype's routes for such a name are a longer phrase ("Hey PA"), a small
   streaming recogniser as the detector, or a personal wake model.
4. **The recogniser hears it as the name.** Names Whisper large-v3-turbo
   transcribes as another word fail: Euler ("spoiler", 1/16), Altair ("alter",
   4/16), Bowser ("Bosa", 3/16).
5. **It is not confusable with the user's other Manager names.** A name must
   not fire the spotter on another name's clips. Rackham fired 9 times and
   Galleon 3 times on other names. This matters once a user has
   [several Manager names](#several-manager-names).
6. **It does not collide with sentence openers in the user's own accent.**
   This cannot be seen on synthetic voices. "Harbor" scored 18/24 on them but
   was caught in only 5 of the developer's 11 "Harbor, …" utterances (7/11
   after level normalising), fired on "Arbor Day…" and "Harvard…", and was heard
   as "hardware", "however" or "I will" in about 40% of utterances. Only the
   [say-it check](#the-say-it-check) on the user's voice tests this rule.

<a id="the-suggestion-pool"></a>

### The suggestion pool

_The bar and the re-ranking duty were approved 2026-11-03 by ZK
(MN-Q3, and the operator's answer that onboarding offers a large set of
names). The description of the method below was written 2026-11-04 and was
approved 2026-11-15 by ZK. Which names are suggested now and what must happen
before onboarding ships, and the treatment of a name the user types, were
decided 2026-11-04 by ZK (MN-Q17, MN-Q16). The table of admitted
names by category and the list of names kept out were added with MN-Q18,
decided 2026-11-06 by ZK. The Harby entry among the names kept
out records the ranking the operator asked for on 2026-11-12, measured
against the approved bar._

Onboarding offers the user a large set of suggested names, not a handful. A
name enters the pool only by being measured as follows; the prototype's
`rank-names.sh` implements this method, and its results are kept in
`PoC/voice-mode/wake-and-voice-id/name-selection.md`.

1. **Candidates.** A person proposes candidates that pass rules 1 and 2 on
   reading: names, rare in conversation, not existing assistants, mostly two
   syllables with distinct consonants, in the categories onboarding offers
   (Classical and stars, Pets and playful, Helpers and scientists, Maritime).
2. **Synthetic utterances.** Each candidate is rendered to audio files (never
   played aloud) in three name-first requests ("{name}, what's on my calendar
   today?", "{name}, run the unit tests.", "{name}... check why the build
   failed.") by eight English voices with different accents (US, UK, Irish,
   Indian, South African, Australian and two more), 24 clips per name.
3. **Detection.** The keyword spotter of stage 1, with the onset rule of stage
   2, runs over every clip of the run. A name is _detected_ in its own clips;
   a hit on another candidate's clips is a false alarm on another name; a hit
   in a real person's recordings, none of which contain the candidate, is a
   false alarm on real speech. Each name is scored at the spotter setting
   (keyword threshold and boost, and either spotter model) that maximizes
   detections minus twice its false-alarm rates.
4. **Recognition.** The recogniser the transcription pipeline uses
   (Whisper large-v3-turbo in the measurements) transcribes 16 of the clips (two
   phrases per voice). The name is _heard_ when the transcript's first word is
   the name.
5. **Admission bar** (MN-Q3): at least 19 of 24 detected, at least 15 of 16
   heard as the name, and no false alarm, on other names' clips or on real
   speech. A name that passes but reads as an ordinary word (rule 1) stays
   out.
6. **Re-ranking** (MN-Q3). Whenever the spotter (its model or settings) or the
   recogniser changes, the whole pool is ranked again with the new model, and
   names that fall below the bar leave the pool. The duty belongs to whoever
   changes the model, in the same change. A re-rank measures every pool name
   against every other pool name's clips, so that rule 5 holds across the
   whole pool. A name leaving the pool stops being suggested; a user who
   already chose it keeps it.

Synthetic voices are more consistent than people, so the numbers are
optimistic, and a pool name still goes through the say-it check. "Harbor" fails
the bar (see the names kept out, below) and MUST NOT be suggested.

The admitted pool holds 17 names (2026-11-04; Hermes, Onyx and Marbles left
it on 2026-11-12, MN-Q19), listed below by the category onboarding shows them
under. _Detected_ is out of 24 synthetic clips and _heard_ out of 16, one
value per ranking run that measured the name. _Real speech_ is the false
alarms on the developer's 41 recordings; "not measured" marks the names first
ranked in November 2026, without real recordings. The last value in each cell
is the 2026-11-12 run, which ranked every pool name in one batch against every
other pool name's clips, on synthetic clips only. No admitted name had a false
alarm on other names' clips. The prototype's
`PoC/voice-mode/wake-and-voice-id/name-selection.md` keeps the raw reports and
the commands that reproduce them.

<!-- cspell:words Electra Draco Argus Caspian Marbles Rufus Cedric Leopold Silas Sparrow Sprocket Biscuit Jasper Nestor Lyra Darwin Faraday Volta Fermi Turing Gauss Selene Pallas Ceres Talos Tycho Harby -->

| Category               | Name    | Syllables | Detected            | Heard               | Real speech  |
| ---------------------- | ------- | --------- | ------------------- | ------------------- | ------------ |
| Classical and stars    | Apollo  | 3         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Argus   | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Caspian | 3         | 19/24, 19/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Draco   | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Electra | 3         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Rigel   | 2         | 20/24, 21/24        | 16/16, 16/16        | none         |
| Classical and stars    | Vega    | 2         | 19/24, 24/24, 21/24 | 15/16, 16/16, 16/16 | none         |
| Pets and playful       | Rufus   | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Pets and playful       | Wiggles | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Helpers and scientists | Alfred  | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Helpers and scientists | Cedric  | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Leopold | 3         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Magnus  | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Silas   | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Maritime               | Bonny   | 2         | 22/24, 23/24        | 16/16, 16/16        | none         |
| Maritime               | Morgan  | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Maritime               | Sparrow | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |

Names measured and kept out, with the reason, so that they are not proposed
again without new evidence:

- **Below the bar on detection:** repeated syllables (Kiki 4/24, Zuzu 1/24)
  and long or vowel-heavy names (Orion 9/24, Athena 12/24, Polaris 0/24).
  Sprocket and Biscuit (24/24 detected) were heard as the name in only 13 and
  14 of 16 clips.
- **Heard as another word:** Euler ("spoiler", 1/16), Altair ("alter", 4/16),
  Bowser ("Bosa", 3/16), Ceres ("series", 0/16), Pallas ("palace", 2/16),
  Selene ("Celine", 4/16).
- **Failed in a later run:** Lyra passed its first run (21/24, 16/16) and
  failed its second (12/24, 13/16, heard as "Lara"). A name measured more than
  once must meet the bar in every run.
- **Failed the 2026-11-12 run** (MN-Q19, decided 2026-11-12 by ZK): Hermes, Onyx and Marbles were admitted on their first runs
  (Hermes and Onyx 21/24, 16/16; Marbles 19/24, 15/16) and fell below the bar
  when the 2026-11-12 run ranked the whole pool on synthetic clips: Hermes
  16/24 detected and 13/16 heard ("hernes", "holmes"), Onyx 18/24 detected,
  Marbles 13/16 heard ("models", the name dropped once). A name must meet the
  bar every time it is measured, as with Lyra, so they left the pool.
- **False alarms:** Rackham fired 9 times and Galleon 3 times on other names'
  clips; "Harbor" fired 5 times on real speech and was heard as the name in
  10/16 clips.
- **Harby** (the operator's question of 2026-11-12, ranked with the whole
  pool and the sound-alikes Harvey and Hardy as confusers): 21/24 detected,
  but heard as the name in only 4 of 16 clips ("Harvey" 4, "hubby" 3, "hobby"
  2, "Habi" 1, the name dropped 2), and 6 false alarms on Hardy's clips. It measures
  worse than Vega in the same run (21/24, 16/16, no false alarm), so it is
  neither suggested nor a candidate default.
- **Scientists:** Faraday, Volta, Fermi, Turing, Edison and Gauss all failed
  the bar, so the helpers and scientists category has no scientist yet.
- **Left out by rule 1 although they met the bar:** Drake (an ordinary word
  and a widely discussed performer's name) and Darwin (the name of macOS's
  kernel, common in a developer's conversation).
- **Letter names:** "PA" was heard 6/6 by Whisper but caught 0/6 by the
  word-piece spotter and 4/6 by the phone spotter only with a hand-written
  letter pronunciation (vetting rule 3).

Seventeen names are more than the handful first recommended, but they are
not yet the large set the operator asked for: they give 2 to 7 names per
category. The pool grows by further ranking runs, each of which follows the
project's measurement policy for disk use on the measuring host; the next runs are
listed in `name-selection.md` → "Growing the pool". The prototype's
`check_name_pool.py` checks that the table above and that file's admitted pool
list the same names, categories and measurements.

<a id="the-pool-before-onboarding-ships"></a>

**What is suggested now, and what must happen before onboarding ships**
(MN-Q17, decided 2026-11-04 by ZK). Onboarding suggests all 17
admitted names (20 when MN-Q17 was decided; MN-Q19, decided 2026-11-12 by ZK, removed Hermes, Onyx and Marbles). The operator chose this
knowingly, with two gaps in the current measurements:

- Ten of the 17 names lack the real-recording check: Electra, Draco, Apollo,
  Argus, Caspian, Rufus, Cedric, Leopold, Magnus and Silas, the names first
  measured in November 2026, were ranked without a real person's recordings.
  For them "no false alarm" covers other names' clips only.
- The three sets of runs that produced the pool (October 2026 and two batches
  in November) were not measured against each other's clips, so rule 5 has
  not yet been measured across the whole pool.

_Note, 2026-11-12:_ the run of that day ranked the 20 names then in the pool
in one batch, on synthetic clips only, and no pool name fired on another's
clips. It did not include a real person's recordings, so it is not the
whole-pool re-rank required below, and that requirement stands unchanged.

Before the naming step ships to users, the pool MUST be grown by further
ranking runs toward the large set described above, and the whole pool MUST
be re-ranked in one run that includes a real person's recordings, so that
every suggested name has met the bar on real speech and rule 5 holds across
the pool. A name that falls below the bar in that run leaves the pool, as in
item 6. Until then the measurements stay as stated here; this requirement
does not block the prototypes milestone (VMP-M9). The commands for both runs
are in `name-selection.md` → "Growing the pool".

**A name the user types** is checked against rules 1 to 5 before it is
accepted, and against rule 6 by the say-it check. The check tells the user
which rule the name fails, in their words ("it sounds like an ordinary word",
"it is close to Onyx, your other Manager"). A name that fails a rule is
accepted after that warning if the user keeps it (MN-Q4). A typed name gets
the vetting-rule warning and the say-it check only: it is not ranked on
synthetic voices as pool names are (MN-Q16, decided 2026-11-04 by ZK).

<a id="the-say-it-check"></a>

### The say-it check

The user says `{name}, <short request>` five times (MN-Q5). Each take is run
through the same stages 1 to 3 as live detection. The result reports, per take,
whether the spotter caught the name under the onset rule and what the
recogniser heard instead of it (for example "hardware"). Nothing is played
aloud. The check passes when at least 4 of the 5 takes pass. A name with a measured
high miss rate on the enrolling user's voice must be rejected; the test case is
the "Harbor" recordings (5 of 11 caught, about 40% misheard).

The check is the only test of vetting rule 6. Its takes also supply the user's
own mishearings of the name for the
[correction dictionary](#the-name-in-the-correction-and-intent-pass) and, when
the user enrolls, the takes that calibrate the speaker-verification threshold.

Always-on listening is not enabled for a name that failed the say-it check or
whose check was skipped (MN-Q5). Such a name is still the Manager's name in
speech, and the user may run the check again later.

If the microphone is denied, every take is digital silence (the prototype's
README). The check MUST detect that, say how to grant the permission, and offer
to skip, rather than report that the name failed.

### Voice enrollment

Enrollment builds a profile of the user's voice for
[stage 4](#wake-detection-stages). In the prototype the user reads three
passages of about 10 s each (about 30 s of speech), and the profile is the mean
of the L2-normalised speaker embeddings. NeMo TitaNet-small (40 MB, 36 ms per
utterance on one thread) was the most accurate and the fastest model measured.
On the developer's recordings it separated the speaker from every synthetic
impostor (lowest score for the speaker 0.43, highest for an impostor 0.18).

Enrollment is optional. Without it, always-on mode acts on any voice that says
the name. Enrollment may hold several profiles: the user's own, and the members of the
user's household whom the user enrolls
([Voice Apps → Speaker Gating](Voice-Apps.md#speaker-gating)). Stage 4 for a
Manager wake verifies the user's own profile, as before. Telling household
members apart is used only to gate voice apps, never to authenticate (MN-Q12,
amended 2026-11-27, approved by ZK, voice-apps question 2, D5;
relayed by voice-mgr).

- **Threshold.** The threshold is calibrated from the user's own takes (the
  say-it check's takes and the enrollment passages), not fixed (MN-Q6): the
  prototype's threshold differed between the synthetic set (about 0.6 at 1%
  false accepts) and the developer's own set (0.43 at the equal error rate).
  The calibrated threshold is kept with the profile.
- **Rejected wakes** show the subtle "heard, not acting" cue of stage 4.
- **Storage** (MN-Q7). The profile is biometric data. It is sealed into the
  user's vault and synced to the user's devices like a credential
  ([Platform-Login-and-Credential-Sync.md → Voice profiles](Platform-Login-and-Credential-Sync.md#voice-profiles)).
  Without a platform session it stays in this machine's credential store.
- Verification is not expected to reject a replay of the user's own voice.
  Liveness detection is out of the prototype's scope and of this section.

<a id="several-manager-names"></a>

### Several Manager names

Each workspace's Manager MAY have its own name. The listener spots every name
at once (the prototype's spotter takes several keywords, `wakeid --names`), and
an accepted utterance goes to the Manager of the workspace whose name opened
it. The ranking measures each name against the others' clips, which is vetting
rule 5. Two workspaces may not share a name (MN-Q8).

<a id="how-the-listener-learns-every-name"></a>

#### How the listener learns every name

_Written 2026-11-04 to carry out MN-Q8; approved 2026-11-15 by ZK._

- **A workspace's name** is `voice.desktop.leader` resolved for that
  workspace: the configuration layers, with the repo and repo-user scopes of
  the workspace root, as the daemon already resolves a session's configuration
  at its workspace root
  ([Configuration.md → Repository discovery](Configuration.md#repository-discovery)).
  Where the value is stored is the user's choice (MN-Q8): in the user scope it
  names the Manager of every workspace that does not set its own, and in the
  repo scope (shared with the repository's other users) or the repo-user scope
  (personal) of a workspace root it names that workspace's Manager.
- **The workspaces** are the ones in this machine's workspace catalog
  ([Workspaces.md → `ah workspace list`](Workspaces.md#ah-workspace-list)).
  The listener resolves each one's name when it starts, when the catalog
  changes, and when a configuration file in one of those layers changes, and it
  re-registers the spotter's keywords when the set of names changes.
- **The user-scope name** addresses the workspace the launcher has selected,
  for every workspace that inherits it. This is today's behaviour, in which
  an always-on utterance becomes a task in the launcher's workspace.
- **Duplicates are rejected.** Names are compared ignoring case and
  punctuation, as the transcript match compares them. A name set for a
  workspace that equals another workspace's own name, or the user-scope name,
  is refused when it is written by onboarding or Settings → Voice. A duplicate
  that arrives another way (a hand edit, a teammate's repo-scope commit) is
  reported in the tray and in Settings → Voice with the workspaces that share
  it, and the listener does not act on that name for any of them until the user
  renames one. It never guesses which Manager was meant.

<a id="the-name-in-the-correction-and-intent-pass"></a>

### The name in the correction and intent pass

An utterance that opens with the Manager's name goes through the same
[Transcription Pipeline](Voice-Transcription.md#transcription-pipeline) as every other utterance; the
wake path has no recogniser or intent parser of its own, as
[Desktop Global Audio Entry](#desktop-global-audio-entry) already requires.

- Each of the user's Manager names is a term of the
  [domain dictionary](Voice-Transcription.md#building-the-domain-dictionary), and the mishearings the
  say-it check observed are recorded as its variants, so that
  [Stage 2](Voice-Transcription.md#stage-2-domain-error-correction) turns that user's mishearing back
  into the name (for "Harbor" on the developer's voice, "hardware, run the
  tests" into "Harbor, run the tests").
- The names SHOULD also be passed in the transcription `prompt`
  ([`TranscriptionOptions`](Voice-Transcription.md#abstract-transcriptionprovider-trait)). In the
  prototypes (VMP-M6, `PoC/voice-mode/latency/README.md` → "STT prompt"), the
  identifiers on screen passed as the prompt also fixed ordinary mishearings of
  names, and a prompt of unrelated words changed nothing.
- Name confirmation ([stage 3](#wake-detection-stages)) reads the corrected
  transcript. The name is stripped before
  [Stage 3: Intent Parsing](Voice-Dictation-Intents.md#stage-3-intent-parsing), so the intent is parsed
  from the request alone.

Routing stays as specified above: the intent pass does not answer requests
without a Manager Agent turn (MN-Q9). With a speech-to-speech talker, which
hears the user's audio directly, the correction and intent pass applies only to
the transcript the brain receives.

Outside a call, the read-back follows the intent pass, and the Manager's name is not part
of what is read back.

<a id="manager-name-configuration"></a>

### Configuration

This section names the configuration values; where each is stored is the
user's choice of scope, as for every setting
([Configuration.md](Configuration.md), MN-Q8).

- `voice.desktop.leader` — the Manager's name. No default: the naming step's
  default selection (MN-Q18) is written only when the user confirms it.
- `voice.desktop.leader_suffix` — an optional word required after the name.
  Default empty.
- `background.always-on-voice` — always-on listening, the resident-mode key
  the background process saves and reads
  ([Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword)).
  Onboarding switches it through the resident-mode API
  (`set_mode(ResidentMode::AlwaysOnVoice, …)`,
  [User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup)),
  not by writing the key.

Today the background process reads the leader only from `--voice-leader` /
`AH_BACKGROUND_VOICE_LEADER`, so it MUST also read the saved key, per workspace
as above. The voice profile is a sealed vault object, not a configuration value.

<a id="manager-name-decisions"></a>

### Decisions

MN-Q1 to MN-Q13 were approved 2026-11-03 by ZK. MN-Q14 to
MN-Q17, raised on 2026-11-04 while carrying those out, were decided 2026-11-04
by ZK.

- **MN-Q1:** the wake phrase is `{name}, …`, as the prototypes measured it.
  `leader_suffix` is empty by default.
- **MN-Q2:** the always-on listener puts the open-vocabulary keyword spotter
  and the onset rule in front of the transcript match. The Tier-1 PRD's
  resident budget includes the spotter (about 6 MB and 1.7% of a core).
- **MN-Q3:** a name is admitted to the suggestion pool at 19/24 detected or
  better, 15/16 heard as the name or better, and no false alarm. The pool is
  re-ranked whenever the spotter or the recogniser changes, by whoever changes
  the model.
- **MN-Q4:** a typed name that fails a vetting rule is accepted after a
  warning.
- **MN-Q5:** the say-it check records 5 takes, and 4 must pass. Always-on is
  not enabled for a name that failed the check or skipped it.
- **MN-Q6:** the speaker-verification threshold is calibrated from the user's
  own takes. A rejected wake shows a subtle "heard, not acting" cue.
- **MN-Q7:** voice profiles are sealed into the user's vault and synced like
  credentials.
- **MN-Q8:** the spec defines the configuration value names only; the user
  chooses the scope they are stored in (user, repo or repo-user). The single
  desktop listener learns every workspace's name, and duplicate names across
  workspaces are rejected.
- **MN-Q9:** the routing already specified stays. With a speech-to-speech
  talker the correction and intent pass applies only to the transcript the
  brain receives.
- **MN-Q12:** verifying that the speaker is the one enrolled user is not the
  excluded "speaker identification". Voice enrollment and stage 4 stay.
- **MN-Q14:** `ModeUnavailable` gains `NoManagerName`, rendered "Name your
  Manager first", reported for `AlwaysOnVoice` while no workspace has a name.
  The tray item then reads "Listen for your Manager's name", is disabled, and
  opens the naming step when clicked
  ([Before a name is chosen](#before-a-name-is-chosen)). The `ResidentMode` API
  change is approved.
- **MN-Q16:** a name the user types is not ranked on synthetic voices. It gets
  the vetting-rule warning and the say-it check only.
- **MN-Q17:** onboarding suggests all the admitted names now: 20 when it was
  decided, 17 since MN-Q19, 10 of which lack the real-recording check. Before
  onboarding ships, the pool is grown and re-ranked with real recordings
  ([What is suggested now](#the-pool-before-onboarding-ships)). This no longer
  blocks VMP-M9.
- **MN-Q19** (decided 2026-11-12 by ZK): Hermes, Onyx and
  Marbles, which fell below the bar in the 2026-11-12 run, leave the pool now.
  A name must meet the bar every time it is measured, as with Lyra. The pool
  goes to 17 names; the three are listed with the names kept out in
  [The suggestion pool](#the-suggestion-pool).
- MN-Q10, MN-Q11, MN-Q13, MN-Q15 and MN-Q18 (the category and name dropdowns
  with a default selection) are recorded in
  [User-Onboarding.md → Decisions for this step](User-Onboarding.md#manager-name-onboarding-decisions).

## Configuration

The activation settings are the `[voice.desktop]` keys. The Manager's name and its keys are
specified in [Configuration.md → `[voice.desktop]`](Configuration.md), which stays authoritative
for them, and named in [Configuration](#manager-name-configuration) above. The block, moved here
from Voice Channel's Configuration on 2026-11-21, also holds the keys Configuration.md does not
state yet:

```toml
[voice.desktop]
hold_to_talk_shortcut = "Super+Alt+Space"
# Always-on listening is the resident-mode key background.always-on-voice,
# not a [voice.desktop] key (Slint-Tier1-Launcher-PRD.md).
# leader: the Manager's name, chosen in onboarding. No default.
# leader = "Vega"   # example only; there is no default
leader_suffix = ""             # optional word required after the name
max_capture_secs = 120
onset_window_ms = 500          # a leader name must start this soon after the VAD speech onset
save_audio = false             # keep recordings after transcription (debugging); see Recordings on disk
keep_audio_days = 30           # how long save_audio keeps a recording
```

_`onset_window_ms`, and the presence window as Notification Routing's option: approved 2026-11-30
by ZK (specs-are-general audit)._

Always-on listening is the resident-mode key `background.always-on-voice`
([Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword)).

## Cross-References

- [Voice Transcription](Voice-Transcription.md) — what the captured speech goes through first.
- [Voice Read-Back](Voice-Read-Back.md) — the end of input, and confirming what was understood.
- [Voice Dictation Intents](Voice-Dictation-Intents.md) — where an utterance goes.
- [Voice Channel](Voice-Channel.md) — calls, which use the open-microphone mode.
- [Voice Backend System](Voice-Backend-System.md) — the ASR, TTS and wake backends.
- [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md) — the launcher's audio UX and its resident budget.
- [User-Onboarding.md](User-Onboarding.md) — the naming and voice step.
- [Configuration.md](Configuration.md) — `[voice.desktop]`.
- [Eye Tracking](Eye-Tracking.md) — gaze context for what the user is looking at while speaking.
