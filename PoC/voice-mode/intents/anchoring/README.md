# Anchoring without gaze (VUC-I4)

<!-- cspell:words Wilson prereg -->

Milestone VUC-I4 of `milestones/2026-11-21-Voice-Use-Cases.milestones.org`:
how often each baseline signal (the selection, the cursor, the viewport)
anchors a spoken feedback item to the object the user meant, and how often
the spec's combination of them does with today's weights (Eye-Tracking.md
"How quality is computed": selection 0.7, cursor 0.5, viewport 0.2). No pass/fail threshold: each
figure is reported with its 95 % CI (approved 2026-11-25 by Zahary Karadjov). The
figures replace Eye-Tracking.md's guessed defaults only by VUC-F1's approved
rule; this track does not edit the spec.

Results: [2026-11-25-m4-i4.md](../results/2026-11-25-m4-i4.md) (export
`../results/2026-11-25-m4-i4.json`).

Standard library only (Python 3.11 or later); it reuses the E1 gaze harness
in `../../gaze/` (the trace replay, record quality and pairing).

## Running it

```sh
cd PoC/voice-mode/intents/anchoring
python3 i4_corpus.py --check                       # the committed corpus is the generator's
python3 i4_measure.py --prereg-commit <sha> --date 2026-11-25 --host m4
python3 check_i4_results.py ../results/2026-11-25-m4-i4.json
python3 -m unittest discover -s tests              # tests; logs in $I4_TEST_LOG_DIR
```

## Files

| File                      | What it does                                                                                          |
| ------------------------- | ----------------------------------------------------------------------------------------------------- |
| `i4_corpus.py`            | The pre-registered generator: the page, the behaviour model, the traces, the items and their anchors  |
| `corpus/i4-page.json`     | The fixture task-details page: FixtureResolver's format, plus each object's `y` and `height` in lines |
| `corpus/i4-corpus.json`   | 12 sessions: an `ah.gaze.trace.v1` trace of baseline signals each, and 72 items with their target     |
| `corpus/i4-manifest.json` | The hashes of the three files above, the generator's parameters and the metric definitions (`prereg`) |
| `i4_measure.py`           | Replays each trace (gaze/replay.py, eye tracking off), anchors each item, writes the export           |
| `check_i4_results.py`     | The checker of the export                                                                             |

## Why a geometric page and synthetic traces

The baseline signals reach anchoring already mapped to semantic objects:
the front-end's hit test turns the selection, the pointer and the viewport
into a `data-ah-ref`. What decides the object is the page's layout and the
user's scrolling, pointing and selecting, so the fixture is a single
scrolling column of objects with a top line and a height, and a 40-line
viewport. No browser runs, so the browser policy does not arise, and the
traces are exactly reproducible. The traces come from a stated behaviour
model (`i4_corpus.py`'s header) whose probabilities are assumptions, not
measurements of users; the export breaks the accuracy down by behaviour so
that a reader can re-weight it.

## Spec gaps

Found while building this; for the driver to raise, not applied.

- **Two combination rules.** Voice-Dictation-Intents.md "Anchoring
  Feedback" ranks sources by a fixed order (gaze, selection, cursor,
  viewport); Eye-Tracking.md "Consumers" item 3 anchors to "the
  best-scoring object of its moment", weighted by quality. They disagree
  when a stale selection and a fresh pointer differ. The score itself is not
  defined (per record or summed per object, and over which window). This
  track measured three readings: `object_score` (primary), `record_score`
  (the E1 pairing rule) and `preference_order`.
- **An item's moment.** Eye-Tracking.md pairs words with records by a lead
  before each word; it does not say which window anchors a whole feedback
  item. This track used [item start - lead_ms, item end].
- **The viewport's object.** The viewport shows many objects, but a record
  names one. The spec does not say which; this track used the object under
  the viewport's centre line.
- **The last scroll target.** The baseline row of "Source classes" lists
  "the last scroll target", but the record's `source` has no value for it
  and "How quality is computed" gives it no default. Not measured.
- **A stale or off-screen selection.** A browser keeps a selection after the
  user moves on or scrolls it out of view. The spec does not say whether it
  still counts as the selection signal; this track counted it, as a
  front-end that reports the current selection would.
- **The viewport is never applied.** With today's default 0.2 and
  `min_anchor_quality` 0.5, an anchor from the viewport alone is always
  offered as a choice, never applied. That may be intended; the spec does
  not say.
- **What the weight is.** Quality is "P(the record's object is the one looked
  at)", which is the share of a signal's anchors that are right, not its
  accuracy over all items (a signal that is often absent has low accuracy
  but may be right whenever present). The results report both; VUC-F1
  should say which one replaces the default.
