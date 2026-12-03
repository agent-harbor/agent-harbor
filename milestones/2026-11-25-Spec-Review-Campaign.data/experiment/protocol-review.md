<!-- cspell:disable -->

# Independent review of the experiment protocol

Reviewed: `protocol.md`, `scoring-sheet.md`, `service-limits.md`, the plan's
objectives, rules and M3 to M5, `platform/specs/Review-Methodology.md` (read from
`/Users/zahary/ah/dev/platform/specs/`, because `platform/` is empty in this
worktree), `master-table.json`, `ah ask --help`, `crates/ah-cli/src/ask.rs` and
the two adapters' split heuristics. Nothing was submitted and `ah ask` was run
only with `--help`. Findings quote the protocol and say what to change.

Question: if a competent operator ran this exactly, would the results support
the decision rule (§5.5, §9)? Short answer: the hard-failure results (a format
refused, unreadable, a size that errors) would be sound. The quality ranking
would not: the rule is miscounted, the noise estimate is too thin, Gemini is not
isolated, and the scoring is only weakly blinded. The likely outcome is "tie,
use P", which the protocol already allows for. The danger is a spurious win or
a spurious fall-off size.

## Ranked findings

### CRITICAL

**C-1. §5.5 counts 6 blocks per service; there are 3.**
Quote: "Format A beats format B on a service when all hold over the 6 blocks ...
the same sign in at least 5 of the 6 blocks". A block is cluster x service
(§5.3, scoring sheet 3.1). Per service there are 3 clusters, so 3 blocks. The 6
comes from pooling both services, which contradicts "on a service". The "5 of 6"
test cannot be evaluated as written: with 3 blocks the only options are 2 of 3
and 3 of 3. The same slip is in sheet 3.3 ("Same sign in blocks (of 6)"). Change:
state the unit. Either "same sign in all 3 clusters (both reps pooled)", or use
the 6 cells (cluster x rep) as a count of paired differences. Say that 3 of 3
agreeing has probability 0.25 under no effect, so it is a consistency check, not
evidence.

**C-2. Gemini `--incognito` is a no-op, so "every review is a fresh, incognito
chat" (Rule 2) is false for Gemini, and reps of the same cluster can see each
other.**
`service-limits.md` §2.1 item 10 and §3 item 6 (code): only ChatGPT has a
temporary-chat URL. Gemini falls back to the normal chat with a stderr
diagnostic ("memory/history are NOT isolated"). The protocol never says this. §3.2
plans to find out by "look at the profile's history after the first cell". The
code already answers it, and offline. Worse, the bleed check (§5.2.12) only
catches content from another cluster. Reps r1 and r2 of the same cell use the
same files and prompt on the same account, so carry-over from r1 into r2 is
invisible to it. That lowers apparent run-to-run variance (§5.4) and makes every
"within noise" verdict too easy on Gemini. Change: record the fact in §3.1 as
`established (code)`. Before R2 the operator turns off Gemini's personal context
and activity/history for the profile, or the protocol states that Gemini
isolation is unmet and treats Gemini variance as a lower bound. A planted marker
test (service-limits Q7) is the way to check it. It costs submissions, so do it
only if the setting cannot be disabled.

### HIGH

**H-1. n = 2 cannot support any numeric "real difference" threshold, and the
rule combines it badly.**
Quote: "at least the larger of 2 findings and 25 percent of B's mean", "exceeds
that service's noise floor", where the floor is "the mean range over the 18
cells". Problems:

- LLM finding counts routinely vary by more than 25 percent between identical
  runs, so a 2-finding or 25 percent bar is probably inside the noise it is
  supposed to exceed. No pilot data supports either number. Both are invented.
- The mean absolute range of two runs is about 1.13 sigma. Comparing a
  difference of means to a floor made from raw ranges mixes units. It is
  neither a standard error nor a confidence bound.
- The tests are an any-of or all-of mix across 3 pairs x 2 services x about 6
  metrics (valid, C/H, upheld, coverage, false externals, retries). Some will
  pass by chance.
- §5.4 says it is "an estimate, not a test"; §5.5 then uses it as a gate.
- Cluster size is not normalised. Mean valid findings pooled over RQ (31K), RS
  and BP (138K) is dominated by BP.

Change: replace the rule with a descriptive one. Report, per service, the paired
difference in each cluster (both reps pooled) next to that cell's r1 to r2
range. Make the only decidable claims the hard ones: unreadable, refused, failed
and truncated counts; probe pass or fail; coverage collapse. Say that quality
ranking at this n has no power, that "indistinguishable" is the expected
outcome, and that the §9 default to `P` is a default and not a finding. Divide
each cluster's counts by that cluster's pooled valid-union size before averaging.
If H3 is kept, state it as an observation, not a test, since it is circular with
the rule.

**H-2. The Rule 1 mechanical check can pass a non-deep-think command.**
Quote (§7): "check mechanically that the command line contains `--deep-think` or
`--pro` ... and none of `--instant`, `--think`, `--xthink`, ...". As substring
tests, `--pro` matches `--prompt-file`, which every command carries, so a command
with no `--deep-think` passes. `--think` is a substring of `--deep-think`, so a
substring check rejects every valid command. `--session` is a substring of
`--continue-session`. Change: specify token-exact matching (split the argv, test
membership), and add a test for it. Also add `--non-interactive` (see M-5).

**H-3. Fixed run order confounds format with time, drift and quota state.**
§2.4 runs steps in order and does not say that format order within a block is
randomised. As laid out in the scoring sheet it is P, F, Z in every block. Z is
always last, so any drift, any approaching usage cap or time-of-day effect is
aligned with one format. R6 and R7 also put r1 and r2 of all cells in one
stretch, while P0 cells (R2) and the first native F and Z cells may be weeks
apart. Change: randomise the order of formats within each (cluster, service, rep)
from a recorded seed, run a rep's three formats the same day, log the order,
and report time of day. State that a model update between r1 and r2 is a
confound the 48-hour rule only reduces.

**H-4. Blinding does not work in practice, and the leak test cannot detect a
leak.**
Quote: "these words ... are replaced by `[X]`: `zip`, `archive`, `unpack`, ...
`MANIFEST`", and "each judge guesses the format of five answers". Formats leave
fingerprints the word list misses:

- The mandatory `location (file + section)` field is a fingerprint. P answers
  cite `## <path>` headings and "section of the packed document". F answers cite
  bare file names. Z answers cite `files/<name>` or "archive member". The
  scoring script that resolves locations (§5.2.7) also resolves them against the
  headings of the cluster files, so the resolution rate depends on the format.
  Normalise locations to the cluster's canonical paths before judging, and score
  `bad_location` with a format-neutral resolver.
- Words not listed: "extracted", "unzipped", "contents of", "member", "the
  document" vs "the files", "page", "I ran", "Python", "could not open"; the
  file names `packed.md`, `archive.zip`, `files/`; counts of files seen.
- `[X]` itself marks where a sentence mentioned the delivery, and the redaction
  can change meaning for the V judge.
- Answers that say `CANNOT_OPEN`, are empty, or truncated are visibly a failed
  format.
- Five guesses per judge is not a test: 3 right out of 5 happens by chance
  about 21 percent of the time. "Clearly above one third" is undefined at this
  n.

Change: have a script (not the manager) normalise locations and strip the file
names, not just a keyword list. Run the leak test on at least 30 answers pooled
over judges, and state in advance what rate counts as a leak. The service is
visible from style, which is acceptable because comparisons are within
service; say so.

**H-5. The "valid findings" count is the sole quality measure and the LLM
judges are not validated.**

- It rewards volume. A format or run that produces a longer answer scores
  higher. The protocol reports answer bytes but never normalises by them, and
  `Upheld` (valid / distinct) is not in the decision rule.
- It weights a typo-class finding and a CRITICAL finding equally; C/H is only a
  secondary column and relies on the reviewer's own severity.
- Judge V decides "the spec already says it" by reading up to 138K tokens of
  spec (BP is dominated by one 356 KB file), the same long-context reading the
  experiment is testing. Its error rate is unmeasured. Nothing calibrates the
  three judges: no second V on a sample, no agreement figure, no judge model
  named, and the judge may be the same model family as a reviewer.
- D groups findings across the pooled answers of a cluster. Group granularity
  moves both `distinct` and the overlap statistics J and retention.
- `UNCLEAR` counts as not valid, which biases toward whichever format yields
  less ambiguous text.

Change: name the judge model and settings. Double-judge a fixed sample of
groups and report agreement. Make C/H valid findings and upheld rate the primary
measures, with total valid secondary and normalised by length. Add ground truth
where possible: plant 5 to 10 known defects (a contradicting number, a missing
state) in one cluster copy, identical across formats, and score recall of those
alongside the judged count. It also gives a read-depth signal that does not rely
on a judge.

**H-6. The size ladder does not isolate size from content, and its tests fire
on noise or on the answer-length cap.**

- Rungs are not one family or one repository (§2.2: "one repository"). From
  `master-table.json`, `rb-distributed-cache-and-peer-cache`,
  `rb-sandbox-and-io-monitor` and `rb-platform-monitoring-backends` all draw
  files from `reprobuild` as well as `reprobuild-specs`. Rungs add unrelated
  topics (cache, sandbox, macOS monitoring, lock files, workspaces), and
  single files vary a lot (Named-Lock-Files.md is 207 KB). Content difficulty
  and density change with size.
- Retention (§5.6.3) is confounded by the output budget. An answer to a 3x
  larger cluster spreads about the same number of findings over more files, so the smaller
  rung's findings are lost even if every file was read. That is not fall-off.
  Fall-off needs a per-file or per-section measure (for example, findings per
  file, or recall of planted defects in the RS files only).
- The four fall-off tests are any-of, so with n = 2 the chance that one fires
  from noise is large. Test 2 (20 points of coverage) on RS-sized clusters is
  one or two files (6 files: 17 points per file). Test 3 uses self-overlap J
  minus 15 points, where J from two reps is itself very noisy.
- A fixed cap bracket is vacuous: §9.4 says to propose another rung if the
  bracket is wider than 2.5x. 150K to 400K is 2.67x and 43K to 169K is 3.9x, so
  the rule always fires.
- Gemini Deep Think's reported window is 192K (service-limits, confidence M).
  LD3 (about 420K) exceeds it by design and LD2 sits near it, so for Gemini the
  ladder measures "over the window or not", and at LD2 there is no room for
  thinking or output. Say this.

Change: add at least a planted-defect recall in the RS files as the retained
signal; make fall-off require two tests, or a hard failure; restate the 2.5x
rule as informational; keep the same prompt but note that the rungs differ in
topic.

**H-7. Input sizes and file counts in the protocol disagree with
`master-table.json`, and the ladder arithmetic depends on a choice the protocol
does not make (ledgers and primer).**

- `RS` is described as "43K, 11 files". In the JSON `rb-store-and-local-caching`
  has 11 files and `est_tokens` 66,500; `est_review_tokens` 42,553 excludes 4
  ledger (`.milestones.org`) files (7 files). The 43K and 11 files are different
  inputs.
- Without ledgers and without primer: LD2 = 42.5K + 52.9K + 73.4K = 168.8K and
  LD3 = 168.8K + 60.9K + 109.2K + 83.1K = 421.9K. Both lie inside the 15 percent
  window of 150K (127.5K to 172.5K) and 400K (340K to 460K). With ledgers
  (`est_tokens`): LD2 = 294.0K and LD3 = 640.6K, far outside. With the 20,255
  token primer once and no ledgers, LD2 = 189K, outside the window, which
  triggers the swap rule. The protocol says "Primer included once" but then the
  token targets and the pilots' sizes ignore it (RQ: 31K review tokens, 49.8K
  with primer; the primer is "excluded" from coverage). State which is in each
  cell.
- Attachment count differs from the narrative: §2.4 R7 says BP bites on "attachment
  count (9 files)". RS has 11 (12 with `MANIFEST.md`); BP has 9 (10 with it).
  Gemini accepts 10 files per prompt (vendor, service-limits §1), so `RS-F-GM` is
  predicted to hit the count limit and BP is at it. Two RS F cells on Gemini
  would be spent to confirm a documented fact.
- RQ has four `README.md` files in different directories. A flat `files/` tree
  (§3.3) needs a naming rule; otherwise names collide or paths are lost in F and
  Z but not in P (a format difference in what the reviewer sees).

Change: pin ledger and primer handling in §2.1 and §3.3, correct RS to 7 files
and 43K (or 11 files and 66.5K), restate the ladder from measured token counts,
define flat file names, and move the "attachment count bites" argument to RS.

### MEDIUM

**M-1. The probes duplicate offline knowledge and the cells.** Four probes
(8 percent of the plan) are first in order. Vendor facts already in
`service-limits.md` answer much of them: Gemini zip yes, 10 files per prompt;
ChatGPT unknown. A 20-file probe for Gemini will fail at 10 as documented. The
`RQ-F` and `RQ-Z` r1 cells (7 attachments) test unpacking and reading under real
conditions anyway. Probe only ChatGPT zip and ChatGPT file count (count that
bisects 10 and 12, not 20), and probe Gemini at 10 and 11 files only if the
vendor page is not trusted. Drop the rest.

**M-2. The minimum 14-submission subset is wrong in count and order.** It sums
correctly (6 + 2 + 2 + 4 = 14) but omits the R1 probes, and R2 depends on R1
("These probes need the native upload of C1"). The real minimum is 18, or 14 if
probes are dropped (M-1). Also, 2 of 14 spend deep-think quota on ladder cells
(LD2-P and LD3-P r1, both services) that are not informative until a native-
upload P exists, and the r2 cells that give any noise estimate are a single
pair on RQ-P. Better order: RQ F and Z first (the hard-failure information), RQ-P
r2 on each service, then RS r1 in the formats that survived, then LD2 only. LD3
can wait until the LD2 result, because the 190K to 400K step is a known
by-design overflow for Gemini.

**M-3. Interim arm `P0` spends quota on data that is thrown away.** §3.1 C2:
today's path is not the experimental path. §7: "Never pooled with `P`". On Gemini
the instruction sits inside `review.md`, because the adapter types the file's first
paragraph as the message (`service-limits.md` §3 item 4); on ChatGPT it is typed.
So P0 differs between services, and it is not an estimate of anything the matrix
will use. Use it as a pipeline smoke test only (one submission per service), or
do not run it.

**M-4. A truncated answer cannot be recognised from the output alone.**
`service-limits.md` §2.1 item 9: on timeout the adapters return the last snapshot
as `completed`, and ChatGPT settles after 15 s without change, so a long Pro
pause can end the read early. A clean cut at a finding boundary passes §5.2.2.
Gemini can return the "check back later" placeholder. Change: add checks that
do not depend on judgement: wall-clock compared to `--timeout`, a minimum
completion signal from the `-v` log, the externals section last, and an explicit
rule that an answer ending without it is `truncated` whatever it looks like.

**M-5. `--non-interactive` is missing.** It exists (`ah ask --help`): "never fall
back to an interactive login surface ... fails fast with a `not_authenticated`
error". The failure table row "Login required" assumes a fast failure. Without
the flag, a logged-out Linux profile may launch a login surface and wait for the
whole 3600 s timeout. Add it to every command and to the §7 mechanical check.

**M-6. Driver mixing.** §8: "Retry once with `--browser chrome`". That changes
the driver (Electron vs real Chromium) mid-matrix, so format effects can be
confused with a driver effect. The log records `driver` but §5 never stratifies
on it. Decide the driver per service before R2 and use it for all that service's
cells, or rerun the cells already done.

**M-7. Noise-floor definition is inconsistent.** §5.4: "mean range over the 18
cells". Scoring sheet 3.2: "mean range over its 9 cells" per service. §5.5 uses
"that service's noise floor". Pick per-service (9 cells) and say so.

**M-8. The Material sentences differ by more than the delivery.** The `P` sentence
adds structure ("MANIFEST.md first, then ... under a `## <path>` heading"); `F`
and `Z` do not. The instruction "read every file listed in MANIFEST.md before
answering" is in all three and nudges toward reading everything, which may mask
exactly the retrieval-skip H1 is about. Both are defensible, but state the
trade-off, and note that `Z` also instructs an action ("unpack it").

**M-9. ChatGPT temporary chat plus Pro Extended is unverified.**
`service-limits.md` §3 item 9 and Q7: nothing shows Pro Extended and uploaded
attachments work in `?temporary-chat=true`. The protocol assumes they do. A first
cell failing here is a defect to report, not a P/F/Z result. Put it in
`preflight.md` as `unknown` and decide before R1 whether to spend one probe on it.

**M-10. The coverage metric is insensitive and verbosity-sensitive.** "Share of
the cluster's files named by at least one `location`". On a 6-file cluster nearly
any answer names all files, and a one-file gap is 17 points. A longer answer
names more files. Treat coverage as a binary hard check (did any file go
uncited), not as a graded rate.

### LOW

- **L-1.** The Role line says "multi-tenant cloud platform" for runquota and
  reprobuild specs. The constancy argument is fair, but it invites generic
  multi-tenant findings that V will mark INVALID, adding noise that varies by
  service. Consider recording it in the Notes column or using a neutral line
  before R2, as §11 already allows.
- **L-2.** Wall-clock for a deep-think run is dominated by service queueing and
  reasoning budget, not format. Keep it descriptive.
- **L-3.** The `H3` hypothesis ("variance is smaller than the format effect") is
  worded as a result of the experiment, not a hypothesis with a falsifier
  independent of the decision rule.
- **L-4.** `--attach-file` repeated is supported by the current clap definition
  (`files: Vec<_>`), but today it concatenates. §7 acknowledges this; keep the
  "edit this section" rule and add a check that `ah ask --help` text for the
  installed build mentions native upload before F or Z runs.
- **L-5.** The post-hoc ordering within a judge pool is not randomised; E, D and V
  should see answers in a seeded random order.

## What is solid

- Rule 1 and the failure table never fall back to a weaker modality; usage
  limit leads to "stop that service", not downgrade.
- Explicit `--timeout 3600` is correct: `--deep-think` does not raise the 120 s
  default (code and `ai-workflow.md`), and the protocol says so (C3).
- Flags verified against `ah ask --help`: `--deep-think` (alias `--pro`),
  `--incognito[=BOOL]`, `--timeout <SECONDS>`, `-f/--file` with alias
  `--attach-file`, `--browser <NAME_OR_PATH>`, `--browser-profile`, `--no-stream`,
  `-v`, `--prompt-file`, `--service chatgpt|gemini`, `--non-interactive` all
  exist. `--attach-file` text-only concatenation and `\n\n---\n\n` joining,
  and the ChatGPT and Gemini split heuristics in §3.1, match `ask.rs`,
  `service-limits.md` and the adapter code I checked (12,000 characters;
  tail up to 2000 or first paragraph up to 500 for ChatGPT; first paragraph up to
  1000 for Gemini). The attachment order is files, then prompt file, then
  question, so the prompt is the tail, as the protocol's P0 relies on.
- The prompt matches `Review-Methodology.md` §2 (Role, four lenses, output
  format, mandatory closing instruction) as read side by side; the one addition,
  the `Material` paragraph, is declared. I did not diff by script.
- Arithmetic: 36 matrix + 8 ladder + 4 probes = 48; R-step sums (4 + 6 + 6 + 4 +
  12 + 12 + 4) = 48; the minimum subset is 6 + 2 + 2 + 4 = 14 (but see M-2); 18
  cells for 3 clusters x 3 formats x 2 services (but see M-7).
- Honest limits: "indicative", "indistinguishable at this n", logging every
  attempt, keeping rejected answers, retry cap, no `--allow-login`, one
  submission at a time per profile, path-limited commits.
- Raw, un-blinded and blinded answers are kept separately with a key, and judges
  are never told the expected share of valid findings.

## Pre-flight steps that need no live submission

Answerable now from code and vendor pages, so do not spend or plan a
submission for them: Gemini `--incognito` is a no-op (C-2); `ah ask` cannot send
F or Z (C1, already stated); the default timeout; the message split rules;
Gemini's 10-file limit and zip support (vendor, claimed-not-confirmed); the
ChatGPT 2M-token-per-text-file cap (vendor). Genuinely live: ChatGPT file count
and zip unpacking under Pro Extended, whether temporary chat keeps Pro and
attachments, the usable context of each mode, and whether Gemini reads
`review.md` in full.

## The three changes to make first

1. **Rewrite §5.5 and §9.2 as a descriptive, paired rule with a correct
   unit** (C-1, H-1): 3 clusters per service, per-cluster paired differences
   beside each cell's r1 to r2 range, hard-failure counts as the only decidable
   result, `P` as the stated default on a tie, and size-fall-off needing more
   than one noisy test (H-6).
2. **Fix isolation and the Rule 1 check before any cell** (C-2, H-2, M-5): record
   that Gemini is not isolated and have the operator disable its memory and
   history or treat its variance as a lower bound; make the §7 check token-exact
   and add `--non-interactive`; randomise and log format order within a rep
   (H-3).
3. **Make the scoring measurable and blind** (H-4, H-5, H-7): a script that
   normalises locations and strips file names, a 30-answer leak test, a named
   and cross-checked judge, C/H valid and upheld rate as primary, planted
   defects in one cluster for ground truth, and corrected input sizes (ledgers,
   primer, RS 7 vs 11 files, flat file names) before the ladder is built.
