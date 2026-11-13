# Harby ranking run: per-setting and per-clip detail

Condensed from the 2026-11-12 run whose summary table is
`rank-harby-harbor-vega-electra-draco-apollo-argus-hermes-onyx-rig.md` (m1, agent-harbor
`1909ba6abc`), for Harby, the failed baseline Harbor, the proposed default Vega and the two
sound-alikes added as confusers, Harvey and Hardy. For each: the spotter settings `rank_names.py`
tried (all of them for Harby, Harbor and Vega, the best one for Harvey and Hardy), with the other
names' clips that fired, grouped by voice (all three phrases unless a phrase is named); the voices
the best setting missed; and, for Harby, Harbor and Vega, what Whisper large-v3-turbo transcribed
for the 16 checked clips (phrases 0 and 2). No audio is kept. The findings are in
`name-selection.md` → "Harby and its sound-alikes (November 2026)".

## Harby

| spotter                    | thr | boost | detected | false alarms | other names' clips that fired                                                             |
| -------------------------- | --- | ----- | -------- | ------------ | ----------------------------------------------------------------------------------------- |
| gigaspeech-3.3M **(best)** | 0.1 | 1.0   | 21/24    | 6            | Hardy ×6 (Daniel, Flo)                                                                    |
| gigaspeech-3.3M            | 0.2 | 1.0   | 18/24    | 6            | Hardy ×6 (Daniel, Flo)                                                                    |
| gigaspeech-3.3M            | 0.3 | 1.0   | 9/24     | 0            | -                                                                                         |
| gigaspeech-3.3M            | 0.1 | 2.0   | 21/24    | 6            | Hardy ×6 (Daniel, Flo)                                                                    |
| gigaspeech-3.3M            | 0.2 | 2.0   | 18/24    | 6            | Hardy ×6 (Daniel, Flo)                                                                    |
| gigaspeech-3.3M            | 0.3 | 2.0   | 3/24     | 0            | -                                                                                         |
| zh-en-3M-chunk16           | 0.1 | 1.0   | 17/24    | 13           | Harvey ×13 (Samantha, Karen, Moira, Rishi p2, Eddy)                                       |
| zh-en-3M-chunk16           | 0.2 | 1.0   | 17/24    | 12           | Harvey ×12 (Samantha, Karen, Moira, Eddy)                                                 |
| zh-en-3M-chunk16           | 0.3 | 1.0   | 9/24     | 11           | Harvey ×11 (Samantha, Karen, Moira p0/2, Eddy)                                            |
| zh-en-3M-chunk16           | 0.1 | 2.0   | 19/24    | 22           | Harvey ×18 (Samantha, Karen, Moira, Rishi, Tessa, Eddy); Hardy ×4 (Daniel p1/2, Flo p1/2) |
| zh-en-3M-chunk16           | 0.2 | 2.0   | 15/24    | 13           | Harvey ×13 (Samantha p0/1, Karen, Rishi, Tessa, Eddy p0/1)                                |
| zh-en-3M-chunk16           | 0.3 | 2.0   | 3/24     | 5            | Harvey ×5 (Samantha p0, Karen, Eddy p0)                                                   |
| zh-en-3M-chunk8            | 0.1 | 1.0   | 15/24    | 18           | Harvey ×12 (Samantha, Karen, Moira, Eddy); Hardy ×6 (Daniel, Flo)                         |
| zh-en-3M-chunk8            | 0.2 | 1.0   | 15/24    | 18           | Harvey ×12 (Samantha, Karen, Moira, Eddy); Hardy ×6 (Daniel, Flo)                         |
| zh-en-3M-chunk8            | 0.3 | 1.0   | 7/24     | 12           | Harvey ×12 (Samantha, Karen, Moira, Eddy)                                                 |
| zh-en-3M-chunk8            | 0.1 | 2.0   | 15/24    | 21           | Harvey ×15 (Samantha, Karen, Moira, Tessa, Eddy); Hardy ×6 (Daniel, Flo)                  |
| zh-en-3M-chunk8            | 0.2 | 2.0   | 15/24    | 15           | Harvey ×9 (Karen, Moira, Tessa); Hardy ×6 (Daniel, Flo)                                   |
| zh-en-3M-chunk8            | 0.3 | 2.0   | 6/24     | 6            | Harvey ×6 (Karen, Tessa)                                                                  |

Best setting missed: Moira (all three phrases).

| voice    | phrase | transcript                           |
| -------- | ------ | ------------------------------------ |
| Samantha | 0      | Harvey, what's on my calendar today? |
| Samantha | 2      | check why the build failed           |
| Daniel   | 0      | Harby, what's on my calendar today?  |
| Daniel   | 2      | Harvey, check why the build failed.  |
| Karen    | 0      | hubby, what's on my calendar today?  |
| Karen    | 2      | harby, check why the build failed    |
| Moira    | 0      | Hubby, what's on my calendar today?  |
| Moira    | 2      | Hubby, check why the build failed.   |
| Rishi    | 0      | Habi, what's on my calendar today?   |
| Rishi    | 2      | Hobby, check why the build failed    |
| Tessa    | 0      | Harbi, what's on my calendar today?  |
| Tessa    | 2      | Hobby, check why the build failed.   |
| Eddy     | 0      | Harvey, what's on my calendar today? |
| Eddy     | 2      | check why the build failed           |
| Flo      | 0      | Harby, what's on my calendar today?  |
| Flo      | 2      | Harvey, check why the build failed.  |

## Harbor

| spotter                    | thr | boost | detected | false alarms | other names' clips that fired |
| -------------------------- | --- | ----- | -------- | ------------ | ----------------------------- |
| gigaspeech-3.3M **(best)** | 0.1 | 1.0   | 23/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.2 | 1.0   | 23/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.3 | 1.0   | 21/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.1 | 2.0   | 23/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.2 | 2.0   | 22/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.3 | 2.0   | 17/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.1 | 1.0   | 12/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.2 | 1.0   | 12/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.3 | 1.0   | 10/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.1 | 2.0   | 14/24    | 1            | Harvey ×1 (Moira p1)          |
| zh-en-3M-chunk16           | 0.2 | 2.0   | 11/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.3 | 2.0   | 8/24     | 0            | -                             |
| zh-en-3M-chunk8            | 0.1 | 1.0   | 16/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.2 | 1.0   | 16/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.3 | 1.0   | 15/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.1 | 2.0   | 17/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.2 | 2.0   | 13/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.3 | 2.0   | 10/24    | 0            | -                             |

Best setting missed: Rishi (p2).

| voice    | phrase | transcript                           |
| -------- | ------ | ------------------------------------ |
| Samantha | 0      | Harbor, what's on my calendar today? |
| Samantha | 2      | check why the build failed           |
| Daniel   | 0      | Haber, what's on my calendar today?  |
| Daniel   | 2      | Harbor, check why the build failed.  |
| Karen    | 0      | Haber, what's on my calendar today?  |
| Karen    | 2      | check why the build failed           |
| Moira    | 0      | Harbor, what's on my calendar today? |
| Moira    | 2      | Harbor, check why the build failed.  |
| Rishi    | 0      | Habba, what's on my calendar today?  |
| Rishi    | 2      | check why the build failed           |
| Tessa    | 0      | Haber, what's on my calendar today?  |
| Tessa    | 2      | Check why the build failed.          |
| Eddy     | 0      | Harbor, what's on my calendar today? |
| Eddy     | 2      | check why the build failed           |
| Flo      | 0      | Haber, what's on my calendar today?  |
| Flo      | 2      | Harbor, check why the build failed.  |

## Vega

| spotter                    | thr | boost | detected | false alarms | other names' clips that fired |
| -------------------------- | --- | ----- | -------- | ------------ | ----------------------------- |
| gigaspeech-3.3M            | 0.1 | 1.0   | 15/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.2 | 1.0   | 15/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.3 | 1.0   | 15/24    | 0            | -                             |
| gigaspeech-3.3M **(best)** | 0.1 | 2.0   | 21/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.2 | 2.0   | 21/24    | 0            | -                             |
| gigaspeech-3.3M            | 0.3 | 2.0   | 19/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.1 | 1.0   | 16/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.2 | 1.0   | 16/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.3 | 1.0   | 9/24     | 0            | -                             |
| zh-en-3M-chunk16           | 0.1 | 2.0   | 18/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.2 | 2.0   | 18/24    | 0            | -                             |
| zh-en-3M-chunk16           | 0.3 | 2.0   | 5/24     | 0            | -                             |
| zh-en-3M-chunk8            | 0.1 | 1.0   | 16/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.2 | 1.0   | 12/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.3 | 1.0   | 9/24     | 0            | -                             |
| zh-en-3M-chunk8            | 0.1 | 2.0   | 18/24    | 0            | -                             |
| zh-en-3M-chunk8            | 0.2 | 2.0   | 9/24     | 0            | -                             |
| zh-en-3M-chunk8            | 0.3 | 2.0   | 6/24     | 0            | -                             |

Best setting missed: Moira (all three phrases).

| voice    | phrase | transcript                         |
| -------- | ------ | ---------------------------------- |
| Samantha | 0      | Vega, what's on my calendar today? |
| Samantha | 2      | Vega, check why the build failed   |
| Daniel   | 0      | Vega, what's on my calendar today? |
| Daniel   | 2      | Vega, check why the build failed.  |
| Karen    | 0      | Vega, what's on my calendar today? |
| Karen    | 2      | Vega, check why the build failed.  |
| Moira    | 0      | Vega, what's on my calendar today? |
| Moira    | 2      | Vega, check why the build failed.  |
| Rishi    | 0      | Vega, what's on my calendar today? |
| Rishi    | 2      | Vega, check why the build failed   |
| Tessa    | 0      | Vega, what's on my calendar today? |
| Tessa    | 2      | Vega, check why the build failed.  |
| Eddy     | 0      | Vega, what's on my calendar today? |
| Eddy     | 2      | Vega, check why the build failed   |
| Flo      | 0      | Vega, what's on my calendar today? |
| Flo      | 2      | Vega, check why the build failed.  |

## Harvey

| spotter                    | thr | boost | detected | false alarms | other names' clips that fired |
| -------------------------- | --- | ----- | -------- | ------------ | ----------------------------- |
| zh-en-3M-chunk8 **(best)** | 0.3 | 1.0   | 24/24    | 0            | -                             |

Best setting missed: none.

## Hardy

| spotter                    | thr | boost | detected | false alarms | other names' clips that fired |
| -------------------------- | --- | ----- | -------- | ------------ | ----------------------------- |
| zh-en-3M-chunk8 **(best)** | 0.1 | 1.0   | 24/24    | 3            | Harvey ×3 (Tessa)             |

Best setting missed: none.
