# Gaze: the gaze record, source detection and trace replay (VUC-E1)

<!-- cspell:words Tobii visionOS tomllib -->

The PoC of [Eye Tracking](../../../specs/Eye-Tracking.md) for milestone VUC-E1
of `milestones/2026-11-21-Voice-Use-Cases.milestones.org`: the gaze record and
its validation, its quality, source detection and selection, a trace replay
harness and the pairing of an utterance with its gaze. No camera, tracker or
real gaze is used; traces are synthetic fixtures (the plan's measurement
rules).

Standard library only (Python 3.11 or later, for `tomllib`); no dev shell needed.

## Running it

```sh
cd PoC/voice-mode/gaze
python3 -m unittest discover -s tests            # every suite
python3 -m unittest discover -s tests -p test_trace_replay.py   # one suite
python3 replay.py tests/fixtures/trace-review.json --pages tests/fixtures/page-review.json \
  --words tests/fixtures/words-review.json       # replay a trace and pair an utterance
```

Each test writes its own log to `$GAZE_TEST_LOG_DIR` (default
`~/.cache/agent-harbor/voice-poc/gaze/test-logs/<test id>.log`).

## Files

| File                               | What it does                                                                                                                |
| ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `gaze_record.py`                   | The `GazeRecord`, exactly the spec's interface; `validate_record`, `validate_context`; the `FixtureResolver`                |
| `quality.py`                       | The class-default hit rates, the measured curve by object height, the evidence scaling, `expected_quality` for detection    |
| `sources.py`                       | The `[eye_tracking]` configuration, `FixtureAdapter`, `detect` (lists the sources, picks one or the baseline), anchors      |
| `replay.py`                        | The trace format (`ah.gaze.trace.v1`) and `replay`: detection over time, samples to fixations to records, the baseline      |
| `pairing.py`                       | An utterance's gaze context (span plus `lead_ms`) and the record of each deictic word and item boundary, by word timestamps |
| `tests/fixtures/page-review.json`  | Two pages of one session with their semantic objects: the resolver refs are validated against                               |
| `tests/fixtures/trace-review.json` | The synthetic review trace; `trace-review.expected.json` holds its expected segments, records and pairing                   |
| `tests/fixtures/words-review.json` | Word timestamps for an utterance spoken over that trace                                                                     |

## The gaze record and its refusal

`validate_record(obj, resolver, context)` accepts exactly the nine fields of
Eye-Tracking.md § The gaze record and refuses, with a reason code:

- any other field. A field whose name looks like a coordinate (`x`, `gaze_x`,
  `screenY`, `point`, `bbox`, `lookAtPoint`, …) is refused as `coordinates`,
  one that looks like an image (`image`, `frame`, `thumbnail`, `screenshot_url`,
  …) as `image`, and anything else as `unknown_field`;
- a coordinate or an image inside the record's own fields: a `data:` URI or an
  image file URL as the `ref` or `label`, binary data, `x=512` or `512px`
  in a label, an array where a number belongs;
- a `ref` the resolver cannot resolve for the given session and page
  (`unresolvable_ref`), or whose resolved kind differs from `kind`;
- missing fields and values out of range (`quality` outside [0, 1], `end_ms`
  before `start_ms`, `dwell_ms` longer than the span, a non-boolean
  `scrolled`, an unknown `kind` or `source`, an empty or over-long label).

`validate_context` also refuses two overlapping records from one gaze source
(see Spec gaps).

## Quality

`quality = clamp(hit rate × f_dwell × f_confidence × f_calibration, 0, 1)`,
rounded to 4 places so replays compare exactly.

- The hit rate is the source's measured curve by object height, as a step
  function over the measured heights (1, 3, 10, 30 lines), else the class
  default: tracker 0.8, webcam 0.4, OS gaze 0.6, selection 0.7, cursor 0.5,
  viewport 0.2.
- The evidence factors are an **initial guess**, to be replaced by what
  VUC-E2 to VUC-E4 measure: `f_dwell = 0.5 + 0.5 × min(1, dwell_ms / 500)`;
  `f_confidence` is the mean sample confidence, or 1 when the source gives
  none; `f_calibration` is 0.5 when the source needs calibration and it is
  stale, else 1. Each factor is in [0, 1], so evidence only lowers the hit
  rate. `scrolled` is not a factor: the spec does not list it.

## Detection and selection

`detect(adapters, config)` probes every adapter (available, class,
calibration needed and current, permission, expected quality), lists them
best first, and chooses:

- `source = "auto"`: the available source with the highest expected quality;
  ties go to the class order tracker, OS gaze, webcam, then to the name;
- a pinned class (`"dedicated_tracker"`, `"webcam"`, `"os_gaze"`): the best
  available source of that class, else the **baseline**;
- `"off"`, or `enabled = false` (the spec's default): the baseline.

The expected quality is the measured hit rate at 10 lines (a hunk), else the
class default, times `f_calibration`. `min_anchor_quality` does not exclude a
source; each candidate reports whether its anchors would be applied or
offered as a choice.

## The trace and its replay

A trace holds semantic samples only: each sample names the `ref` the
front-end's hit test found under the gaze, or `null`. Points never appear,
and a trace event with a coordinate- or image-like field is refused. The
format is in `replay.py`'s header. The replay:

1. runs detection at the start and whenever a source appears or disappears,
   and uses only the chosen source's samples; a calibration event changes the
   quality of later records but does not re-run detection (the spec's
   triggers are start-up, a device change and the settings);
2. turns samples into fixations: a run on one ref with no gap over 100 ms,
   at least 100 ms long; a return to the same object within 150 ms after an
   excursion (or a blink) continues the fixation, and the excursion is not
   dwell. These three numbers are initial guesses;
3. while no gaze source is in use, emits the baseline signals' records
   (selection, cursor, viewport, each over the span it holds an object);
4. validates every record it emits against the page fixture.

The same trace gives the same records every time, whatever the order of its
events in the file (ties: device changes, then baseline signals, then
samples, then file order).

**Pairing** (`pairing.py`): an utterance's gaze context is every record
overlapping `[start_ms − lead_ms, end_ms]`, kept whole. Each deictic word
(this, these, that, those, here, there) and item boundary (next, also, "and
on") is matched to the record with the highest quality × overlap with
`[word start − lead_ms, word end]`, the initial alignment rule, and marked
`apply` or `offer_choice` against `min_anchor_quality`.

## What FES-M16 would carry (not done)

FES-M16's REST delivery is product code in `crates/ah-rest-server`, depends on
FES-M5 and FES-M13 (not done), and this track may not build Rust. It is
**not implemented**. The interface this PoC fixes for it:

- `POST /api/v1/voice/transcriptions/json` (REST-Service/API.md) takes
  `gaze`: an array of records exactly as `GazeRecord.to_json()` gives them
  (snake_case fields, as the spec's interface).
- The server refuses the request with 400 when any record fails
  `validate_record`, naming the record's index and the reason code, and
  refuses overlapping records of one gaze source (`validate_context`).
- The resolver is the server's view of the session and page the utterance
  was spoken on: the request must say which (see Spec gaps).
- The records are delivered with the transcript, sorted by `start_ms`, to the
  ASR prompt, correction and anchoring steps (Consumers), and retained and
  deleted with the utterance.

Its verification, `test_gaze_context_reaches_manager_with_transcript`
(`crates/ah-rest-server/tests/gaze_context.rs`), can reuse
`tests/fixtures/trace-review.expected.json` and the refusal cases in
`tests/test_gaze_record.py`.

## Spec gaps

Found while building this; proposals for Eye-Tracking.md, not applied.

- **The resolution context.** § The gaze record refuses "a `ref` it cannot
  resolve for the session or page in question", but neither the record nor
  the REST `gaze` field says which session or page. Proposal: the request
  carries `gazeContext: {session, page}` beside `gaze`.
- **Field case.** The REST API's fields are camelCase (`audioBase64`,
  `promptContext`); the gaze record is snake_case. Proposal: state that
  `gaze` records keep the spec's snake_case.
- **Overlapping records.** The spec does not say whether records of one
  source may overlap. Proposal: "Records of one gaze source do not overlap
  in time; baseline signals may."
- **Expected quality and calibration.** § Source detection and selection
  does not say whether a stale calibration lowers a source's expected
  quality. This PoC halves it. Proposal: say so, with the factor marked as a
  guess.
- **A pinned source that is missing, and `off`.** The spec does not say what
  happens. This PoC uses the baseline in both cases and says why in the
  settings. Proposal: "A pinned source that is not available is not
  replaced by another; the front-end uses the baseline and says so."
- **Permission.** An adapter reports the permission it needs, but the spec
  does not say whether a source whose permission is not yet granted counts
  as available. This PoC leaves that to the adapter's `available`.
- **The evidence scaling and the fixation thresholds.** The spec names the
  evidence (dwell, confidence, calibration) but no formula, and no
  fixation thresholds. This PoC's are above, marked as guesses; VUC-E2 to
  VUC-E4 measure them.
