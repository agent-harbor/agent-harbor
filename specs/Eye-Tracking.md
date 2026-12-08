---
title: Eye Tracking
status: Draft
last_updated: 2026-11-23
---

# Eye Tracking

<!-- cspell:words Tobii Zhang Sugano Bulling Chatelain WebGazer visionOS ARKit iPadOS TrueDepth PolySpatial dwelled recalibrated Foveated foveating -->

> **Status:** ☐ Planned. Nothing is implemented. The REST delivery of gaze
> records is planned as FES-M16
> ([Front-End Surfaces](../milestones/2026-11-03-Front-End-Surfaces.milestones.org)).
> This spec was approved 2026-11-21 by ZK.

## Summary

When the user speaks feedback on what they are looking at — a diff, a spec,
an agent's report — the words and the place belong together. A front-end
that can see where the user looks turns it into **gaze context**:
timestamped records of the semantic object under the gaze (a file and line,
a diff hunk, a spec section, a UI element), each with a quality measure.
Agent Harbor pairs each utterance with the gaze context of its moment, and
uses it to transcribe and correct the utterance better and to anchor the
feedback to the object it is about.

Agent Harbor adapts to the hardware it finds: a dedicated eye tracker, a
webcam, or a platform's own gaze input. Where there is none, the same
consumers fall back to the selection, the cursor and the viewport. Gaze
never leaves the front-end as coordinates or camera frames.

## Authoritative Requirements

- **FES-AREQ8** (stated by the developer on 2026-11-04; reworded and confirmed
  2026-11-21 by ZK): "while the user speaks to Agent Harbor (any
  voice input mode), voice input is correlated with eye-tracking data, so the
  user can comment on what they are currently looking at or scrolling
  through." The operator restated it for review narration on 2026-11-20
  (formerly EYE-AREQ1: "Eye tracking data can help for the review case as it
  can pair what the operator is saying with what the operator is looking at
  the screen."), and asked that eye tracking be its own spec, which this is. _Folded in: approved 2026-11-30 by ZK (his Eye-Tracking TODO)._
- **EYE-AREQ2** (stated by the operator, ZK, on 2026-11-20):
  "Agent harbor should be able to adapt to the available hardware".

## Goals [status:proposed]

- Pair every utterance of review narration with the objects the user looked
  at while saying it.
- Use that pairing to order the ASR prompt, rank correction candidates, and
  anchor each feedback item to its file, line range, hunk, spec section or
  UI element.
- Adapt to the available hardware: detect every gaze source a front-end can
  read, pick the best, and degrade gracefully to no gaze.
- One record format for every source, with a quality measure that the
  consumers weight by.
- Keep gaze private: opt-in, disclosed, stoppable in one click, and reduced
  to semantic records inside the front-end.

## Non-Goals

- Controlling the UI by gaze (selecting, scrolling or clicking by looking).
- Attention analytics, or any use of gaze outside an utterance's span.
  (☑ _Amendment approved by the operator, 2026-11-25:_ one exception,
  the opt-in [reading estimate](#reading-estimate-statusapproved), which
  reduces gaze records to word counts inside the front-end.)
- Recording or transmitting camera frames or raw gaze coordinates.
- Diagnosing or measuring the user (reading speed, fatigue, health). The
  reading estimate uses a fixed reading cap, not a measured speed, and is
  not a diagnosis.
- Working around a platform's gaze privacy restrictions.

## Terms

- **Gaze source**: anything that yields gaze samples to a front-end: a
  tracker SDK, a webcam estimator, an OS gaze API.
- **Gaze sample**: a timestamped point on the screen, with the source's
  own confidence where it gives one. Front-end only.
- **Fixation**: a run of samples that stays on one place long enough to
  count as looking at it. Front-end only.
- **Semantic object**: something the front-end shows that the user can
  refer to, with a stable reference: `file:line-range`, a hunk id, a spec
  section anchor, a report paragraph, a UI element id, or a resource URI.
- **Gaze record**: one fixation mapped to a semantic object, with a quality
  (below).
- **Gaze context**: the gaze records of one utterance's span.
- **Quality**: a number in [0, 1] estimating the probability that the
  record's object is the one the user was looking at.

## Architecture

```text
sources ─► detection ─► chosen source(s) ─► adapter: samples → fixations
                                              │ hit-test → semantic object
                                              │ quality per record
                                              ▼
                    ring buffer (memory only, a few seconds)
                                              │ when an utterance starts and ends
                                              ▼
                        gaze context for [start − lead, end]
                                              │ with the utterance
                                              ▼
      Agent Harbor: ASR prompt order → correction ranking → anchoring
                                              ▼
            read-back shows each item's anchor and its source
```

### Source detection and selection

At start-up, when a device appears or disappears, and when the user opens
the gaze settings, the front-end asks each adapter it carries whether its
source is available. Each adapter answers with:

- `available`;
- the source's **class**;
- its **calibration state**: calibrated for this user, calibrated earlier
  (stale), or uncalibrated (the vendor's default eye model), and whether it
  gives usable gaze at all without calibration;
- the **permission** it needs (camera, the vendor runtime, an OS
  entitlement);
- its **expected accuracy** in degrees of visual angle for that state, from
  the source's measurements (see Measurements), or the class default until
  measured.

The front-end uses the available source with the highest expected quality
(Q-C2). Expected quality is the hit rate the source's expected accuracy gives
for the objects on screen ([How quality is computed](#the-gaze-record)): at a
viewing distance of about 60 cm one degree spans about two lines of text
(guess), so a source with an error of several degrees can tell files and
sections apart but not lines. Calibration changes that accuracy, not by a
fixed factor:

- **Uncalibrated:** a dedicated tracker on its default eye model was about
  5.5° off in a published comparison, and webcam estimators 6° to 12°
  ([Zhang, Sugano and Bulling, CHI 2019](https://arxiv.org/abs/1901.10906));
  Tobii's documentation calls such gaze only a rough guide
  ([Tobii Pro: Calibration](https://developer.tobiipro.com/commonconcepts/calibration.html)).
  A source is offered uncalibrated only when its adapter states an accuracy
  for that state; one that gives no usable gaze without calibration is
  offered only after calibration.
- **Calibrated:** the same tracker reached about 1.1°, and a webcam estimator
  with four calibration samples came close to it (same study).
- **Stale:** a calibration loses about 0.3° soon after it is made and about
  0.13° a month after that
  ([Chatelain et al., IEEE Trans. Cybernetics 2018](https://ora.ox.ac.uk/objects/uuid:c750b5ce-03a0-4e7b-bdd3-140e65c4bcad)),
  so a stale calibration stays far better than none. The gaze settings
  suggest recalibrating when the source's hit rate on the user's clicks drops.

The figures for each source and state are measured in VUC-E2 to VUC-E4. _Accuracy per calibration state, replacing "half quality": approved 2026-11-30 by ZK (his Eye-Tracking TODO)._ The user may pin a source or turn gaze off. With no
source, with gaze off, or when the pinned source is unavailable, it uses
the **baseline** below, and the gaze settings say which of these applies.
_(Calibration and the pinned-source rule: approved 2026-11-23 by ZK.)_ The choice, and why, is shown in the gaze
settings.

### Source classes

| Class                             | Adapter reads                                                                                                                                       | Calibration                                                    | Quality basis                                       |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- | --------------------------------------------------- |
| `dedicated_tracker` (Tobii-class) | the vendor SDK, through a native helper the front-end talks to                                                                                      | vendor calibration                                             | the vendor's accuracy for the device, then measured |
| `webcam`                          | a face and iris landmark model on camera frames, in the front-end process                                                                           | a short click-target calibration, refined by the user's clicks | measured; expected lower                            |
| `os_gaze`                         | a platform gaze API where one gives apps a gaze point                                                                                               | the platform's                                                 | the platform's, then measured                       |
| `baseline` (no gaze)              | the selection, the cursor or caret, the viewport (the last scroll target: not a record source until it has a `source` value and a measured quality) | none                                                           | fixed low values per signal, then measured          |

A selection counts while the page keeps it, even when it is off screen. _Approved 2026-11-26 by ZK (S-1, G17, G18; relayed by voice-mgr)._

### Capture and hit-testing (front-end)

The adapter turns samples into fixations and maps each fixation to the
semantic object under it, because only the front-end knows what it shows:

- **WebUI:** elements that represent semantic objects carry their
  reference (for example a `data-ah-ref` attribute on diff lines, hunks
  and spec sections), and a fixation is mapped by a hit test of the
  viewport point (`Document.elementFromPoint`, see
  <https://developer.mozilla.org/docs/Web/API/Document/elementFromPoint>),
  after converting from screen to viewport coordinates.
- **Editor extension:** the editor maps it, to the line under the point in
  a visible editor.
- **Terminal front-end:** it maps a point to a cell, and the cell to the
  object it draws. Whether that is accurate enough is unmeasured.

Fixations are kept in a ring buffer in memory, long enough to cover the
lead before an utterance, and are discarded as they age out. Only the
records of an utterance's span leave the front-end.

### The gaze record

```typescript
interface GazeRecord {
  start_ms: number; // wall clock, the same clock as the audio
  end_ms: number;
  ref: string; // file:line-range, hunk id, spec#anchor, ui:<id>, or a resource URI
  kind: 'code' | 'diff_hunk' | 'spec_section' | 'report' | 'ui_element' | 'other';
  label: string; // short, for the read-back ("call.rs 120-134")
  dwell_ms: number;
  scrolled: boolean; // the object moved under the gaze (scrolling)
  source: 'dedicated_tracker' | 'webcam' | 'os_gaze' | 'selection' | 'cursor' | 'viewport';
  quality: number; // [0, 1]: P(the record's object is the one looked at)
}
```

A `viewport` record names the object under the viewport's centre line. _Approved 2026-11-26 by ZK (S-1, G16; relayed by voice-mgr)._

**How quality is computed.** It is the source's measured hit rate for an
object of that size, scaled by the record's own evidence:

- **The hit rate:** the share of fixations on a known target that land on
  the right object, by object height in lines. It is measured per source
  (Measurements); until then the class default applies (guesses):
  - `dedicated_tracker` 0.8;
  - `webcam` 0.4;
  - `os_gaze` 0.6;
  - `selection` 0.7, `cursor` 0.5, `viewport` 0.2.
- **The evidence:** the dwell, the sample confidence where the source gives
  one, and the source's expected accuracy in its calibration state (above).

A measured figure replaces a class default as the share of the signal's records whose object is
the right one, not as the share of all items it anchors right. The replacement is approved by name
(VUC-F1). _Approved 2026-11-26 by ZK (S-1, G20; relayed by voice-mgr)._

Agent Harbor refuses a record that carries coordinates or an image, or a
`ref` it cannot resolve for the session or page in question. A request that
carries gaze records names that session and page
(`gazeContext: { session, page }`), and every `ref` is resolved against it.
The records keep the snake*case field names above inside the camelCase REST
API. Records from one gaze source must not overlap in time, and a request
with overlapping records from one source is refused; baseline signals
(selection, cursor, viewport) may overlap each other and the gaze records.
*(approved 2026-11-23 by ZK.)\_

A request with a refused record is refused whole, naming the record's index and the reason
([REST-Service/API.md](REST-Service/API.md#voice-input-tts-and-calls)). The accepted records are
sorted by `start_ms` and delivered with the transcript to the consumers below
([Consumers](#consumers)). _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

### Pairing utterances with gaze

Each utterance's gaze context covers its span plus a **lead** before it,
because people look at a thing before and while they name it. The lead and
the alignment rule are to be measured, not assumed. Words are aligned with
records by the ASR's word timestamps (`word_timestamps: true`), so that
each of these can be matched to the record of its moment:

- a deictic word ("this", "here", "that line");
- an item boundary ("next", "also", "and on the test").

A feedback item's moment is from its first word's start minus the lead to its last word's end.
_Approved 2026-11-26 by ZK (S-1, G15; relayed by voice-mgr)._

## Consumers

Each consumer weights a record by its `quality`, so the same code serves a
tracker, a webcam and the baseline.

1. **ASR prompt.** The identifiers in the span's objects lead the
   transcription prompt, ordered by dwell × quality, followed by the rest
   of the screen's ([Voice Transcription](Voice-Transcription.md), Stage 1).
2. **Correction ranking.** A candidate term that occurs in an object of the
   span ranks above an otherwise equal candidate, by the record's quality
   (Stage 2).
3. **Anchoring.** Each feedback item is anchored to the best-scoring object
   of its moment ([Voice Dictation Intents → Anchoring Feedback](Voice-Dictation-Intents.md#anchoring-feedback)).
   The read-back shows the anchor and its source; an anchor below
   `min_anchor_quality` is offered as a choice instead of applied. An object's score is the sum,
   over the records on it, of each record's overlap with the moment times its quality. The
   highest score wins. An anchor from the viewport alone is offered as a choice, never applied.
   _Approved 2026-11-26 by ZK (S-1, G14, G19; relayed by voice-mgr)._
4. **Context for agents.** In a prepared call, and in what a session
   receives, gaze context is delivered with the transcript
   ([Voice Channel](Voice-Channel.md)).

## Reading estimate `[status:approved]`

Proposed 2026-11-24 and approved by the operator on 2026-11-25 ("Approve the amendment"), for
[FBAL-AREQ12](Fleet-Balance/Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity):
operator capacity estimates how much the operator reads, "slighly more
accurately when gaze tracking hardware is available - there is already a
spec for this" (the operator, verbatim). A fifth consumer, separate from the
four above:

<!-- cspell:ignore slighly -->

- **What it computes.** In the front-end, for each gaze record whose object is
  text: `min(words(object), dwell_ms / 1000 × cap_wpm / 60) × quality`,
  summed per surface per minute
  ([Operator-Capacity.md → S6](Fleet-Balance/Operator-Capacity.md#s6-estimated-reading)).
  `cap_wpm` is a fixed ceiling (default 300), not the user's measured speed.
- **What leaves the front-end.** Only the per-minute word count per surface,
  to the user's local daemon. No `ref`, `label`, timing, dwell or quality
  leaves it, and the records it reads are the ring buffer's, discarded as
  they are today.
- **Consent.** Its own opt-in (`operator_signals.reading.gaze`), on top of
  `eye_tracking.enabled`, disclosed separately; the eye-tracking stop control
  stops it too.

## Privacy and Consent

- Off by default, enabled per front-end and per source by the user, with a
  disclosure of what is captured and what leaves the front-end.
- While enabled, a visible indicator, and a one-click stop separate from the
  microphone's and from screen-context capture's.
- A webcam source reads its frames from the device's camera owner
  ([UI Introspection and Steering Broker → Camera Owner](UI-Introspection-and-Steering-Broker.md#camera-owner))
  and never opens the camera itself. The camera's single indicator and
  stop cover it, and frames are processed in memory and never stored.
- Gaze samples, fixations and coordinates never leave the front-end
  process, and gaze processing never sends a camera frame anywhere.
  Calibration data stays on the device. _Approved 2026-11-30 by ZK
  (notif-routing q6f)._
- Only the gaze records of an utterance's span are sent, and only with that
  utterance. They are retained with the utterance under the
  artifact-retention policy, and deleted with it.
- A source whose licence terms forbid this use is not offered (Platforms
  and Hardware).
- A front-end that cannot meet these rules does not offer eye tracking.

## Platforms and Hardware

What each source class can do, as public sources state it (read
2026-11-20; the visionOS and iOS rows re-checked 2026-11-22, VUC-E5). None of it has been tried in Agent Harbor.

| Source                                      | Platforms                                                                                                                                                             | What it gives an app                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Licence and other limits                                                                                                                                                                                                                                                                                                                                   | Status                                                                                                                             |
| ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| **Tobii Pro SDK** (research-grade trackers) | Windows 10/11 64-bit, macOS 13/14 (x86_64 and ARM64), Ubuntu 22.04 ([Tobii Pro SDK platforms](https://developer.tobiipro.com/tobiiprosdk/platform-and-language.html)) | gaze samples from Tobii Pro trackers, in Python, C and .NET                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | free for analytical use with Tobii Pro trackers; with a consumer Tobii device it needs a special licence key, and medical or high-risk uses need one too ([Tobii Pro SDK](https://www.tobii.com/products/software/applications-and-developer-kits/tobii-pro-sdk))                                                                                          | unverified in Agent Harbor                                                                                                         |
| **Tobii consumer trackers** (gaming class)  | Windows (vendor runtime)                                                                                                                                              | gaze through the vendor's consumer SDKs                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | per Tobii, other SDKs "do not include a license for analytical use" ([Tobii Pro SDK](https://www.tobii.com/products/software/applications-and-developer-kits/tobii-pro-sdk)). Whether pairing gaze with speech counts as analytical use is a **question for Tobii** (Q-C7)                                                                                 | not offered until licensed                                                                                                         |
| **Windows gaze input**                      | Windows 10 and later, with a supported tracker                                                                                                                        | the `Windows.Devices.Input.Preview` gaze input API                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | from memory, **to verify**                                                                                                                                                                                                                                                                                                                                 | unverified                                                                                                                         |
| **Webcam, face and iris landmarks**         | any front-end the device's camera owner serves (browser `getUserMedia`, native)                                                                                       | an estimated gaze point                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | WebGazer.js: about 100 px accuracy, self-calibrating from clicks, client-side only, GPL ([WebGazer](https://github.com/brownhci/WebGazer); [coverage](https://readabilitymatters.org/articles/webgazer-scalable-webcam-eye-tracking-using-user-interactions)). A permissively licensed landmark model is the alternative (Q-C6); which one is to be chosen | unverified; expected accurate to a hunk or section rather than a line (guess)                                                      |
| **visionOS**                                | Apple Vision Pro                                                                                                                                                      | **no continuous gaze**: the system applies hover effects outside the app process, "without your app ever knowing what the user is looking at" ([privacy best practices](https://developer.apple.com/documentation/visionos/adopting-best-practices-for-privacy); [HIG: Eyes](https://developer.apple.com/design/human-interface-guidelines/eyes)). Since visionOS 27.0 an Apple-approved Foveated Streaming provider extension receives a gaze direction for foveating a stream ([`FoveatedStreamingProviderFocusRegion`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingproviderfocusregion)); the host app does not, and other uses are outside the entitlement's purpose | Apple's privacy design                                                                                                                                                                                                                                                                                                                                     | **not available**; re-checked 2026-11-22 against visionOS 27.2.1 and 27.3 beta 2 (VUC-E5); re-checked each visionOS release (Q-C5) |
| **ARKit face tracking** (iPhone, iPad)      | iOS and iPadOS 12+, TrueDepth or Neural Engine devices                                                                                                                | `ARFaceAnchor.lookAtPoint` and the eye transforms: a gaze direction in face space, which the app projects to the screen ([ARKit `lookAtPoint`](https://developer.apple.com/documentation/arkit/arfaceanchor/lookatpoint))                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | developers report that the projection is hard and drifts ([Apple forums 675755](https://developer.apple.com/forums/thread/675755), [803872](https://developer.apple.com/forums/thread/803872))                                                                                                                                                             | no Agent Harbor app on these platforms; deferred (Q-C5); re-checked 2026-11-22 against iOS 27.2.1 and 27.3 beta 2: unchanged       |
| **macOS, Linux**                            | —                                                                                                                                                                     | no platform gaze API is known to this draft (**guess**); trackers through vendor SDKs, webcams through the webcam adapter                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                                          | —                                                                                                                                  |

How accurate each source is on the anchoring and correction measures below
is decided by measurement, one milestone per source.

## Measurements

For each available source (VUC-E2 to VUC-E4) and the baseline (VUC-I4), on the
same utterances and fixture pages:

- **Hit rate by object height:** the share of fixations on a known target
  that land on the right object, for 1, 3, 10 and 30-line objects. This
  gives the source's quality curve.
- **Anchoring accuracy:** the share of feedback items anchored to the
  intended object.
- **Correction accuracy:** exact-identifier WER and identifier recall,
  against the baseline.
- **Timing:** the lead and the alignment window.
- **Cost:** added latency from the end of speech to the read-back, and
  the front-end's CPU while capturing.

## Configuration

```toml
[eye_tracking]
enabled = false                 # per front-end; the user opts in
source = "auto"                 # "auto" | "dedicated_tracker" | "webcam" | "os_gaze" | "off"
min_anchor_quality = 0.5        # initial guess; below it an anchor is offered as a choice
lead_ms = 800                   # initial guess; measured in VUC-E2
```

## Open Questions

- Which source the first front-end supports first (the reference hardware).
- The lead before an utterance (to be measured).
- Whether a terminal front-end's cell mapping is accurate enough.

## Cross-References

- [Voice Transcription](Voice-Transcription.md): the ASR prompt and the correction that consume gaze context.
- [Voice Dictation Intents](Voice-Dictation-Intents.md): anchoring feedback.
- [Voice Read-Back](Voice-Read-Back.md): showing the anchor and its source.
- [Voice Channel](Voice-Channel.md): prepared calls, which may carry gaze context.
- [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md), [Editor-Support/VS-Code-Extension-PRD.md](Editor-Support/VS-Code-Extension-PRD.md): the review surfaces that use it.
- [REST-Service/API.md](REST-Service/API.md): `gaze` on the transcription request.
