---
title: Voice Transcription and Correction
status: Draft
last_updated: 2026-12-10
---

# Voice Transcription and Correction

<!-- cspell:words ASR realvoice Говорим български имената кода пишем латиница -->

> **Status:** ☐ Planned; the prompt contract (Stage 1) carries the measured findings of the
> voice prototypes. What a child-audience session's correction may do (privacy finding #139a,
> 2026-12-10) is Proposed, marked where it stands, and not approved.

## Summary

Turns an utterance into the text the user meant. Speech recognition runs with a **context prompt**
— the identifiers the user is most likely to say on the surface they are using — and **domain
correction** then fixes the project terms recognition still gets wrong, recording each change so
the [read-back](Voice-Read-Back.md) can show it. Every voice surface and every call uses this
stage; backends are in [Voice Backend System](Voice-Backend-System.md).

_This spec was split out of [Voice Channel](Voice-Channel.md) on 2026-11-21, approved 2026-11-21
by Zahary Karadjov. Stages 1 and 2 and the provider interface moved here verbatim, apart from the
approved changes to Stage 1, the contextual pass and gaze ranking._

## Goals

- A context prompt for every surface: a call's brief, a review's visible changes, a dictation's
  workspace identifiers.
- Identifier recall measured and reported per correction strategy and per surface prompt.
- Every correction recorded, so the read-back can show it.

## Non-Goals

- What the utterance is for: see [Voice Dictation Intents](Voice-Dictation-Intents.md).
- Reading back what was understood: see [Voice Read-Back](Voice-Read-Back.md).
- The ASR backends themselves: see [Voice Backend System](Voice-Backend-System.md).

<a id="transcription-pipeline"></a>

<a id="stage-1-automatic-speech-recognition-asr"></a>

## Stage 1: Speech Recognition with a Context Prompt

Raw audio to text. The ASR engine produces the best-effort transcription.
The transcription `prompt`
([`TranscriptionOptions`](#abstract-transcriptionprovider-trait)) carries the
identifiers the user is most likely to say: a call's brief, a review's visible
changes (those under the user's gaze first, [Eye Tracking](Eye-Tracking.md)), a
dictation's workspace repositories, branches and spec titles, and the
identifiers on screen when screen context is captured, so that identifiers the
user reads aloud come back as written. In the voice prototypes the on-screen
identifiers as the prompt cut the exact-identifier word error rate from 0.74 to 0.49 on
40 identifier-heavy utterances, with no measurable latency (0.261 s without
the prompt, 0.262 s with it); identifiers from another screen changed
nothing. Recall of the identifiers was still 0.27, so Stage 2 remains needed.

_From the voice prototypes' findings (SP5 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

**A Bulgarian call.** The user speaks Bulgarian and says the project's terms in English, so the
prompt also carries those terms, in Latin script.

- **Its form:** a hint ("Говорим на български, а имената от кода пишем на латиница."), then the
  glossary terms the call's brief uses, then the glossary's other term names, whole names in
  glossary order. It stays within the 223 tokens the recogniser keeps of a prompt.
- **A brief with no terms** gives the hint and glossary names only.
- **The brief's identifiers** end the prompt, before the hint.

On the operator's own 30 takes, the glossary prompt raised recall of his terms from 0.31 to 0.49.
Leading with the brief's terms raised it to 0.74 when he spoke about the brief, at a cost of 2
points when he went beyond it. Bulgarian-only character error stayed at 0.070.

_From the Bulgarian real-voice comparisons (`PoC/voice-mode/bulgarian/realvoice/`); adopted
2026-11-28 by Zahary Karadjov; this text approved 2026-11-28 by Zahary Karadjov._

## Stage 2: Domain Error Correction

The key innovation. ASR engines fail on domain-specific terms because they are trained on general language. The correction stage uses the Semantic Index's vocabulary to fix these errors.

### How It Works

```typescript
interface DomainErrorCorrector {
  /** Correct domain-specific errors in a transcript. */
  correct(transcript: string): Promise<CorrectionResult>;
}

interface CorrectionResult {
  original: string;
  corrected: string;
  corrections: Correction[];
}

interface Correction {
  original_span: [number, number];
  corrected_span: [number, number]; // the corrected text's position in CorrectionResult.corrected
  original_text: string;
  corrected_text: string;
  confidence: number;
  source: 'vocabulary' | 'phonetic' | 'context';
}
```

### Correction Strategies

**1. Vocabulary Matching**

The Semantic Index maintains a vocabulary table of domain terms. The corrector checks each word/phrase against this vocabulary using:

- Exact match (case-insensitive)
- Edit distance (Levenshtein ≤ 2)
- Phonetic similarity (Soundex/Metaphone)

| ASR Output         | Domain Term     | Match Type            |
| ------------------ | --------------- | --------------------- |
| "agent office"     | "AgentHarborFS" | Phonetic              |
| "a seep"           | "ACP"           | Phonetic              |
| "fuse adapter"     | "FUSE adapter"  | Case correction       |
| "bee and 25"       | "BM25"          | Phonetic + vocabulary |
| "cube drant"       | "Qdrant"        | Phonetic              |
| "sequel light"     | "SQLite"        | Vocabulary            |
| "sequel light vec" | "sqlite-vec"    | Vocabulary            |

**2. Context-Aware Correction**

When vocabulary matching is ambiguous, the corrector uses the Semantic Index to disambiguate:

```
ASR: "check the snap shot provider"
Candidates: "snapshot provider", "FS Snapshot Provider"

Query Semantic Index for "snapshot provider" →
  Top result: CLI-FS-Snapshot-Provider-Selection.md
  → Correct to "FS Snapshot Provider"
```

The index scores each candidate's own occurrences (with their surrounding tokens), not whole
documents; variants of one term in the same document are separated by the syntax around each
occurrence (a `def` versus a `class`).

**3. Compound Term Recognition**

Domain terms are often multi-word. The corrector maintains n-gram patterns from the vocabulary:

- "copy on write" → "Copy-on-Write"
- "long horizon task" → "Long-Horizon Task"
- "milestones dot org" → ".milestones.org"

**4. Contextual Correction Pass**

After strategies 1-3, a contextual pass may correct the transcript with a language model that is
given the transcript, the correction candidates, and the surface's context (a call's brief, a
review's visible changes and gaze context, the workspace identifiers). It returns `Correction`
records like the other strategies, with `source: 'context'`, and never adds content the user did
not say. Its output is the original transcript with each accepted record's span replaced by its
corrected text, never free text from the model: a record whose span is not in the original or
overlaps another record is rejected, and nothing outside the records' spans changes, so a word the
model drops, repeats or moves is not a change the pass can make. A correction's corrected text must be a spelling of its original span: its letters and
digits, separators removed, are within edit distance ⌈len/2⌉ of the original's, or it is a
candidate term whose spoken form matches the span. It reaches its model the way Agent Harbor runs
any LLM call; see "Strategy 4 live" below.

**Which strategies are live.** All four strategies are live for the real-use week: their
corrections are applied, in the order above, and the read-back shows the corrected text. Every
correction any of them makes is logged (the correction log, below), so the week's
analysis can attribute each one to its strategy. After the week, the bar in
[Measurements](#measurements), applied to the log, decides which strategies stay live; a strategy
that does not meet it is switched off by its `[voice.correction]` key. Shadow mode
([Real-Use Data Collection](#real-use-data-collection)) stays available for future strategies. Why:
on the prototypes' synthetic corpus only strategy 3 met the bar, but synthetic speech cannot show
how the strategies behave on the user's own voice, so the operator chose to run all of them on real
use and keep the record. _Approved 2026-12-07 by ZK (VUC correction: all live, logged)._

**Strategy 4 live.** The contextual pass needs three things to run in the read-back's path:

- **A model, through Agent Harbor's normal LLM path:** one call per utterance, a
  [one-shot call](One-Shot-LLM-Calls.md): the user's own agent CLI launched non-interactively, with
  the purpose `voice.contextual_pass`, the `fast` tier, `answer = json` (the `Correction` records) and
  the deadline below, in a warm one-shot session where the agent offers one; the conversation-kind
  router makes the same kind of call
  ([External-Conversation-Routing.md → CKR-AREQ1](External-Conversation-Routing.md#ckr-areq1-one-routing-call-sends-a-new-conversation-to-the-manager-or-to-web-chat)).
  Its typed failures are logged as rejections (`late` for `timeout`, `no_model` for
  `no_fast_model` and `no_one_shot_mode`, `failed` otherwise).
  The account or subscription is chosen automatically by the
  [Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy), and
  the call is counted against the user's usage and listed in the LLM request viewer like any
  request. The model is the **`fast` tier** of the user's default agent,
  `agent-config.model-tiers.fast.<agent>`
  ([Session-Settings.md → Model and reasoning effort](Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort)),
  which, unless configured, comes from ah-lib's world data and differs per agent (for example
  Codex `gpt-6-luna` as of 2026-12-08). An agent for which the tier resolves to no model needs one
  configured; until it has one, strategy 4 is skipped and logged
  (`no_model`), never run on a larger model in its place
  ([Model-Selection.md](Model-Selection.md)).
- **A pin, by configuration only:** `contextual_pass_model` may name another tier or a model, and
  `contextual_pass_agent` another agent than the user's default. An endpoint such as an inference
  node is pinned through an agent that supports it itself, or with `contextual_pass_provider`, the
  user's own `[[llm-provider]]` entry, which the launch gives the LLM API proxy as its upstream
  ([One-Shot-LLM-Calls.md → A configured provider as the proxy's upstream](One-Shot-LLM-Calls.md#a-configured-provider-as-the-proxys-upstream)).
  Agent Harbor never presents a harness's subscription credential to it. _The agent pin: approved
  2026-12-08 by ZK (one-shot calls through the harness, warm sessions, client-side router)._ _The
  provider pin: approved 2026-12-09 by ZK (One-Shot: provider as proxy upstream; warm recorded)._
- **Redaction:** it receives only text, never audio, and that text and its context pass first through
  the redaction of [Real-Use Data Collection](#real-use-data-collection) (the secret scanner and the
  context exclusion list), whether or not collection is enabled. This matters more here than for a
  local strategy: a subscription model is remote, so whatever redaction misses leaves the machine.
- **A latency budget:** the read-back waits for it at most `contextual_pass_budget_ms` (800 ms, the
  bar's p90 allowance). Past the budget, the read-back is shown with strategies 1-3's corrections
  only, and strategy 4's late corrections are logged as rejected (`late`).

_Approved 2026-12-07 by ZK (VUC correction: all live, logged). The model path (the first two
items): approved 2026-12-07 by ZK (VUC strategy 4 via the AH LLM path)._

**Never in a child-audience session.** A session of a voice app with a child audience corrects on
the device: strategies 1 to 3 run where the utterance was transcribed, and strategy 4 does not
run, whatever `contextual_pass` says, because its model is the user's agent's hosted one
([Voice Apps → Child Audiences](Voice-Apps.md#child-audiences), b). _Proposed (#139a)._

<a id="the-correction-log"></a>

**The correction log.** Every correction a strategy makes, applied or not, is logged with its
strategy, its original span and text, its corrected text, whether it was applied or rejected and why
(`overlap`, `not_a_spelling`, `adds_content`, `late`, `no_model`, `failed`), and its latency. The read-back shows
the corrected text; the original stays recoverable from the log. The log is kept on the machine that
transcribed the utterance, in a `voice-corrections/` directory beside the collection directory,
under the same directory modes, redaction and `retention_days` as
[Real-Use Data Collection](#real-use-data-collection), whether or not collection is enabled; it is
sent nowhere. `[voice.correction] log = false` turns it off. When collection is enabled, the same
records are also part of the utterance's record. _Approved 2026-12-07 by ZK (VUC correction: all
live, logged)._ It is never written for a child-audience session, whatever `log` says: none of its
corrections is recorded, applied or not, and the session record keeps only their count per
strategy, with no text ([Voice Apps → Child Audiences](Voice-Apps.md#child-audiences), c).
_Proposed (#139a)._

**Gaze ranking.** With gaze context, a candidate term that occurs in an object the user looked at
during the utterance ranks above an otherwise equal one ([Eye Tracking](Eye-Tracking.md)),
weighted by the gaze record's `quality`.

### Building the Domain Dictionary

The domain dictionary is rebuilt whenever the Semantic Index updates:

```
1. Extract all unique terms from the vocabulary table.
2. Add known acronyms and their expansions (ACP, AgentHarborFS, FTS5, etc.).
3. Generate phonetic representations for each term.
4. Build n-gram index for multi-word terms.
5. Cache the dictionary for fast lookup during correction.
```

<a id="abstract-transcriptionprovider-trait"></a>

## Transcription Providers

The `TranscriptionProvider` interface is the pipeline's view of an `AsrBackend`
([Voice Backend System](Voice-Backend-System.md)); a backend implements the trait, the pipeline
calls it through the provider interface. Review narration with gaze requires
`word_timestamps: true` ([Eye Tracking](Eye-Tracking.md)).

```typescript
interface TranscriptionOptions {
  language?: string; // BCP-47 language tag
  prompt?: string; // context hint for the model
  temperature?: number; // 0.0–1.0
  word_timestamps?: boolean;
}

interface TranscriptionResult {
  text: string;
  segments: TranscriptionSegment[];
  language: string;
  duration_ms: number;
}

interface TranscriptionSegment {
  text: string;
  start_ms: number;
  end_ms: number;
  confidence: number;
}

interface TranscriptionProvider {
  /** Transcribe audio to text. */
  transcribe(audio: AudioBuffer, options?: TranscriptionOptions): Promise<TranscriptionResult>;

  /** Check if the provider is available (model loaded, API reachable). */
  is_available(): Promise<boolean>;
}
```

## Built-in Providers

Provider details are intentionally split out into
[Voice Backend System](Voice-Backend-System.md). The important distinction is
that browser-backed services can appear in two forms:

- **Browser text chat**: Agent Harbor owns ASR/TTS locally and submits the
  transcribed text to a provider web UI through the chat-service adapter layer.
- **Browser voice dialogue**: the provider web UI owns the voice session, so ASR,
  turn-taking, and TTS may be a single compound `DialogueBackend`.

## Measurements

Each strategy is measured alone against the baseline, then in combination, on the same corpus:

- exact-identifier word error rate;
- identifier recall;
- the false-correction rate (a correct word changed: a correction that, applied alone, lowers the
  transcript's matched reference tokens or raises its edit distance to the reference, over the
  corrections that change the transcript's exact tokens);
- the added latency, at p50 and p90;

per strategy and per surface prompt. The baseline is the prototypes' finding: on-screen
identifiers as the prompt took the exact-identifier word error rate from 0.74 to 0.49, with recall
of 0.27.

**The bar for going live.** Measured against the uncorrected transcript, a strategy is kept, and may
go live, when its identifier recall improves by at least +0.05, its false-correction rate is at most
2 %, and its added p90 latency is at most 100 ms. Strategy 4 is allowed an added p90 latency of up to
800 ms, and must make no addition of content the user did not say. The bar is a starting point that
evidence may revise. _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

_☐ Conflict, not resolved here: strategy 4's "no addition of content the user did not say" is
measured in this bar (VUC-T5 counted 7 additions in 240 replies, before the definition of
2026-11-25), while [strategy 4](#correction-strategies) "never adds content" by definition. That
holds by construction only if its output is the original with the records applied, which is
still Proposed. If that rule is approved, the bar's count can only be 0, and a measured addition
is a defect, not a miss; if it is not, the bar is what checks the definition. Which of the two
holds awaits the operator. With strategy 4 live, this is concrete: the live pass applies its output
only as records, so a correction that would add content is rejected, logged as a defect
(`adds_content`) and never shown in the read-back; the log's count of such rejections is the bar's
measure. That behaviour assumes the records-only rule, so it stands or falls with the operator's
decision on it._

_The definitions of "never adds content" (strategy 4), of what the index ranks (strategy 2) and
of "a correct word changed": approved 2026-11-25 by Zahary Karadjov, from VUC-T2 to VUC-T5._
_Strategy 4's output as the original with the records applied: Proposed._

## Real-Use Data Collection

Synthetic speech cannot show how the correction strategies behave on a user's own voice, sessions
and screens. An experimental mode therefore keeps each real utterance with what every strategy
made of it, so that the strategies can be compared on the same real data and the comparison can
decide which of them is live. It is off by default and is turned on only by configuration
(`[voice.collection] enabled = true`). While it is on, every voice surface shows that it is
collecting. It never keeps an utterance of a child-audience session, whatever `enabled` says
([Voice Apps → Child Audiences](Voice-Apps.md#child-audiences), c). _Proposed (#139a)._

**What is kept, per utterance:**

- the audio as captured (16 kHz mono WAV), unless `keep_audio = false`;
- the raw transcript, with the STT provider, the model and the Stage 1 prompt;
- the context each strategy used: the prompt material, the workspace identifiers the vocabulary
  was built from (their hash and the terms used), and the visible editor or screen text the
  surface provides;
- the live correction, and each shadow strategy's corrections, with their latencies;
- the read-back shown, the user's answers, and the committed text, or "cancelled";
- a timestamp for each stage.

**Where it is kept.** Only on the machine that captured it, in
`~/Library/Application Support/agent-harbor/voice-collection.noindex/` on macOS and
`$XDG_DATA_HOME/agent-harbor/voice-collection/` elsewhere: the directory is mode 0700 and its
files 0600. The mode uploads and sends nothing anywhere, except what a shadow strategy is allowed
to send (below); copying the records to another host is the user's own action. Deleting the
directory deletes everything collected. Rough notes
([Communication-Channels.md](Communication-Channels.md#rough-notes)) are kept by the hub that
transcribed them under the same directory modes and redaction, in a sibling `voice-notes/`
directory, whether or not collection is enabled. _Approved 2026-11-27 by ZK (relayed by voice-mgr; the phone proposal, rough notes)._
The hub keeps one subdirectory per organisation, so one tenant's notes are never listed to
another. _Approved 2026-12-01 by ZK (mobile-pwa approvals, relayed by voice-mgr)._

**Retention.** Records older than `retention_days` (default 30) are deleted at the next start.

**Redaction**, on by default (`redact = true`):

- Before anything is written, every text field (transcripts, context, the committed text) passes
  through a secret scanner. It finds key and token formats, private-key blocks,
  `password=`-style assignments, `.env` lines and long high-entropy strings, and replaces each
  match with `[REDACTED:<kind>]`.
- Context from a file or window on an exclusion list (`.env*`, `*secret*`, `*.pem`, `*.key`,
  credential and password managers, terminal panes showing a password prompt) is never captured;
  the record says "context excluded".
- Audio cannot be redacted: a user who expects to speak a secret aloud pauses collection.

**Pause.** The desktop hold-to-talk has a pause toggle. The pause applies to every voice
surface on that machine, `ah task --voice-input` included. While paused, voice input works as
usual and nothing is written.

**Microphone.** Collection never opens a microphone. It keeps only what a voice surface captured
on the user's own action (a key held, a button pressed, a command run). Automated tests use
fixture WAVs, never a microphone.

**Shadow strategies.** The strategies that are not live run on the same utterance and context,
off the live path, after the read-back is shown. They never change what the user sees, never
delay or block the live path, and their failures are logged, never raised. Each writes its
`Correction` records and its latency to the utterance's record. A shadow strategy that needs a
remote model (strategy 4) receives only redacted text and context, never audio, and only on a
host the configuration names; without one, it is replayed from the record after collection, with
the same inputs.

_Real-Use Data Collection: approved 2026-11-25 by Zahary Karadjov, from VUC-T7 (enabled by
configuration only; redaction implemented and on by default; no voice input in the TUI session
viewer, so the pause lives on the desktop hold-to-talk)._

## Configuration

```toml
[voice.transcription]
provider = "whisper_local"     # "whisper_local" | "openai" | "deepgram" | "google"
model = "large-v3"
language = "en"

[voice.correction]               # all four strategies live for the real-use week (Which strategies are live)
enabled = true
vocabulary_matching = true       # strategy 1
max_edit_distance = 2
phonetic_matching = true
context_disambiguation = true    # strategy 2
compound_terms = true            # strategy 3
contextual_pass = true           # strategy 4, a one-shot call of the user's agent (Strategy 4 live); never in a child-audience session (Proposed, #139a)
contextual_pass_model = "fast"   # a model tier (agent-config.model-tiers) or a model name
contextual_pass_agent = ""       # the agent to launch; "" = the user's default agent (One-Shot-LLM-Calls)
contextual_pass_provider = ""    # the user's own [[llm-provider]], the proxy's upstream for the call; "" = the agent's own provider
contextual_pass_budget_ms = 800  # the read-back waits no longer for strategy 4
log = true                       # the correction log (The correction log); never for a child-audience session (Proposed, #139a)

[voice.collection]             # Real-Use Data Collection
enabled = false                # on only by configuration; never for a child-audience session (Proposed, #139a)
keep_audio = true
retention_days = 30
redact = true                  # secret scanner and context exclusions before any write
shadow = []                    # strategies run in shadow, never shown; all four are live for now
shadow_remote_host = ""        # where strategy 4's shadow may send redacted text; "" = replay offline
```

## Cross-References

- [Voice Activation](Voice-Activation.md) — how the utterance was captured, and the Manager's name in the dictionary.
- [Voice Read-Back](Voice-Read-Back.md) — shows the corrections recorded here.
- [Voice Dictation Intents](Voice-Dictation-Intents.md) — what the corrected text is for.
- [Voice Channel](Voice-Channel.md) — calls, whose brief is the prompt.
- [Voice Backend System](Voice-Backend-System.md) — `AsrBackend`.
- [Semantic Index](Semantic-Index.md) — the vocabulary behind the domain dictionary.
- [Eye Tracking](Eye-Tracking.md) — prompt order and correction ranking by gaze.
