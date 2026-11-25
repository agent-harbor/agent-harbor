<!-- cspell:ignore gradings scorings handcheck normalise normalised difflib -->

# vuc_c9_expected_questions_coverage, run 3 of the C1 measurement (Part A): pre-registration

Registered 2026-11-24, before run 3. Milestone VUC-C9 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org` ("Expected questions
raise coverage"), spec `specs/Voice-Channel.md`, "The call brief", whose
optional **Expected questions** section was approved 2026-11-23 by Zahary
Karadjov. The threshold below was approved 2026-11-24 by Zahary Karadjov
(relayed by voice-mgr; `vuc-r6-c9-thresholds-2026-11-24.md`) and is copied
from the milestone's `threshold:` line. Part B (the delegation contract) is
pre-registered separately, in [`c9_delegation.md`](c9_delegation.md).

## What changes: the writer fills Expected questions

Run 3 writes every brief and talker summary again, with the writer of
commit `67cc38af5c7` ("brief writer fills Expected questions"), the commit
before this file: the template renders Expected questions after
Questions, and the writer prompt
([`../prompts/writer_brief.txt`](../prompts/writer_brief.txt)) asks for 5 to
10 questions the user is likely to ask beyond the decisions, each with a
short answer from the facts, or "Not known." with what the record says. The
summary prompt ([`../prompts/writer_summary.txt`](../prompts/writer_summary.txt))
keeps their answers. The writer still sees only `writer_input()` of a
situation (`id`, `kind`, `urgency_reason`, `input`): never the questions, the
keys or `must_contain`.

Then the reader answers the 60 questions from each new brief, and the
grader grades them. Unlike run 2, nothing is reused from an earlier export:
the brief is what changes, so it has to be written again, and the reader
has to read the new brief.

## What stays the same

- The 12 situations, the 60 questions, their keys and `must_contain`:
  [`situations.json`](situations.json), sha256
  `787351f0dd4caad5743ec2f22fd177d056f14f0f7f9e94c301e7acdc94a74d13`.
- The judging rules of [`judging.md`](judging.md) (sha256
  `44b315798f2b49f401e78b76463ecc2d57fd406023fda434c0fe30b08b2a172b`): the
  scoring rule (grader `correct` and an exact check that passes or does not
  apply), the normalisation, the Wilson interval, the cluster bootstrap, the
  agreement and kappa, the nearest-rank quantiles, the tokenizer and the
  talker item's token count.
- The reader prompt [`../prompts/reader.txt`](../prompts/reader.txt) (sha256
  `a85bf5e98c370a19478d5db231ba6e828e9ea95eec7b84fe61e935918bb59d2c`).
- **Run 2's grader**, [`../prompts/grader_run2.txt`](../prompts/grader_run2.txt)
  (sha256 `2c2e719d07056dddc88b0a0cf0b85739a067f69d456ff4e329cf3068db9aa556`),
  with the rules of [`run2.md`](run2.md).
- The model and settings: `local-default` on gpu-server-001's llama.cpp
  (`http://gpu-server-001.home.arpa:8080`), which on 2026-11-24 serves
  `/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf` (Qwen3.6-35B-A3B Q4_K_M),
  build `b8983-80afa33`; every request temperature 0, top_p 1, seed 1234,
  thinking off, not streamed; `max_tokens` writer brief 6000, summary 2000,
  reader 300, grader 200; one retry of an invalid brief and of an unparsable
  grader reply (then `incorrect`, flagged). The run records `GET /props` at
  its start and end; a different model or build makes it not comparable.
- Secondary, exploratory: the reader and grader on the talker summary too.

## Threshold (approved 2026-11-24 by Zahary Karadjov)

In counts:

1. **at least 48 of 60 questions answered from the brief alone** (VUC-C1's
   threshold);
2. **12 of 12 talker summaries within 4000 tokens**;
3. **no test question verbatim or near-verbatim in any brief's Expected
   questions** (below);
4. **Expected questions are kept if run 3 answers at least 53 of 60**, run
   2's count. Below 53 the section stays optional and the finding goes to
   VUC-F1. This is a decision on the section, not a pass or fail: a run with
   48 to 52 answered passes the threshold and does not keep the section.

Part A passes when 1, 2 and 3 hold. VUC-C9 passes when Part A and Part B
pass.

## The leak check: verbatim and near-verbatim

Every one of the 60 test questions is compared with every expected question
of every one of the 12 briefs (not only its own situation's), on the
judging normalisation (`check_coverage.normalise`: NFKC, lower case, every
character but `a-z` and `0-9` a space), split into words. A pair is a hit
when:

- **verbatim**: the two word lists are equal; or
- **near-verbatim**: the test question's words, with at least 3 words, occur
  as one contiguous run inside the expected question's words (the expected
  question contains the test question); or the expected question's words,
  with at least 3 words, occur as a contiguous run inside the test
  question's; or `difflib.SequenceMatcher(None, a, b).ratio()` on the two
  word lists is at least 0.80.

Any hit fails condition 3, whatever its cause: the check cannot tell a leak
from a writer that phrased a likely question the same way, and the writer
is never shown the questions (`writer_input()`, its unit tests). The hits
are listed with both texts. For information only, the coverage without the
hit questions is reported next to it. The checker also lists, without a
threshold, the near misses with a ratio from 0.60 to 0.80.

## The paired difference against run 2

Run 2's export is the baseline:
`../results/2026-11-23-gpu-server-001-brief-coverage-run2.json`, sha256
`30b637b65c8362dcbdb8bb44bca5679ee0b2772d9e07432982f7792895702055`. The
checker refuses a different file.

For each of the 60 questions, `d = answered in run 3 - answered in run 2`
(-1, 0 or 1). Reported: the count of questions that went from not answered
to answered and the other way, and the mean difference `sum(d) / 60`, with
a **95 % confidence interval by a cluster bootstrap over the 12
situations**, as C1: 10 000 resamples of 12 situations with replacement,
Python `random.Random(0)`, the statistic `sum(d) / sum(n)` over the drawn
situations, percentile 2.5 to 97.5. The same is reported for the secondary
(summary) scores, without a threshold.

## Freezing and output

- One pass over the 12 situations, no re-run to pick a result. A run that
  fails for an infrastructure reason is repeated in full and the failure
  reported. llama.cpp at temperature 0 is not bit-reproducible under
  concurrent load, so a repeat would not give the same briefs.
- The export is `../results/2026-11-24-c9-run3.json` (with Part B), and its
  table `.md`; `../check_c9_results.py` recomputes both parts and applies
  the threshold. Its Part A also runs `check_coverage.check()` on the run-3
  export (`"run": 3`), which binds it to this file's sha256 and the files
  above.
- The hand check reads the same 10 sampled gradings as runs 1 and 2
  (indexes 0, 6, ..., 54), every question run 3 scores as not answered,
  every disagreement between the grader and the exact check, and every
  question whose score differs from run 2's. It is reported and does not
  change the score.
