<!-- cspell:disable -->

# Independent review 2 of `protocol.md` and `scoring-sheet.md`

Reviewer: one read-only sub-agent, formed without reading `protocol-review.md` or
`protocol-review-resolution.md`. Read: `protocol.md`, `scoring-sheet.md`,
`service-limits.md`, `pilot-bundles.md`, `../master-table.json`, the campaign plan,
`~/ah/dev/platform/specs/Review-Methodology.md`, `specs/CLI/ai-workflow.md`,
`ah ask --help` (installed `ah 0.6.17-dev`). Nothing was submitted, and `ah ask`
was not run. Checks I ran myself are marked **(run)**; everything else is a reading.

## Question and answer

If a competent operator executed this protocol exactly, would its results support
the decision it states?

The decision it states is narrow and honest: "`P` is the default; a format is
dropped only on hard-failure evidence; the size cap is a bracket" (§5.5, §9). For
that decision the results would be **mostly sound for ChatGPT and not sound for
Gemini**, and the hard-failure rule that carries the whole decision is internally
inconsistent (F2, F3, F5). The quality measurements cannot change the decision
whatever they show, so most of the 36-cell matrix buys descriptive context only.
The protocol says so itself; this review agrees.

Nothing here is CRITICAL. No single defect makes the protocol dangerous to run. It
is gated by §10, and a defect found there stops the work before any submission is
spent. Six findings are HIGH because each, left alone, would make a stated
conclusion wrong or undecidable.

## Ranked findings

| ID  | Severity | Title                                                                                                  |
| --- | -------- | ------------------------------------------------------------------------------------------------------ |
| F1  | HIGH     | Gemini cells are not isolated, and the damage is wider than the "variance lower bound"                 |
| F2  | HIGH     | The "unsupported format" rule contradicts itself across §2.4, §5.5, §8 and the sheet                   |
| F3  | HIGH     | `RS-Z-GM` is run although the same vendor cap that cancels `RS-F-GM` applies to the zip                |
| F4  | HIGH     | Today's `ah` silently delivers an `F` command as inline text; nothing detects it                       |
| F5  | HIGH     | Hard-failure definitions are noisy and have no `P` baseline, so "unsupported" can be chance            |
| F6  | HIGH     | Run order breaks the protocol's own same-day, ordering and randomisation rules                         |
| F7  | MEDIUM   | The protocol cannot be executed "without asking anyone": ten unwritten components, D1, D9-D12          |
| F8  | MEDIUM   | Blinding text replacement corrupts domain words; the uncited-file check depends on a resolver          |
| F9  | MEDIUM   | The scoring sheet defeats its own blinding (cell id beside blind id)                                   |
| F10 | MEDIUM   | `P3` exists for one cluster, but §5.5 and sheet 3.2 treat it as three                                  |
| F11 | MEDIUM   | The planted-defect copy: what the validity judge reads is unspecified                                  |
| F12 | MEDIUM   | Size ladder: output-budget confound, an unvalidated token estimator, a predetermined Gemini bracket    |
| F13 | MEDIUM   | Probe inference is wrong (13 files refutes nothing about 9) and the probes are one sample              |
| F14 | MEDIUM   | Retry design: retried failures are re-draws, scored attempt is conditional, budget doubles             |
| F15 | MEDIUM   | Rule 6 and the plan's "no campaign-only script" rule against the join, flat-name and planted scripts   |
| F16 | MEDIUM   | Judge pipeline: pooled union blocks scoring until all runs end; V2 sampling is asymmetric; LD3 context |
| F17 | MEDIUM   | Command check: the prompt-hash claim is not in the code, and several bypasses pass                     |
| F18 | LOW      | Leak test is correlated and has low power                                                              |
| F19 | LOW      | Pilot `P` is not the protocol's `P` (no MANIFEST, backticked headings)                                 |
| F20 | LOW      | Small inconsistencies: token parentheticals, judge `D2` name clash, Gemini tier, `-v` log size         |

## HIGH

### F1. Gemini cells are not isolated, and the damage is wider than stated

Rule 2: "Gemini cells are therefore not isolated unless the operator turns off
Gemini's memory ... If that cannot be done, Gemini run-to-run variance is reported
as a lower bound (§5.4)". §10.4 lets the first Gemini submission proceed when the
operator "has turned off Gemini's memory and history or accepted the lower-bound
statement".

Wrong or missing:

1. The campaign rule is "Every review runs in a fresh incognito chat" (plan, Rules
   of the campaign). §10.4 lets the protocol proceed knowing the rule is unmet for
   half its cells. That is an operator waiver, not a protocol property, and it needs
   to be recorded as one.
2. The stated consequence is only that **variance** is a lower bound. The larger
   effect is on **format comparisons**. §2.4 puts all three formats of a block on the
   same day, adjacent, in the same Gemini account. A memory-on Gemini can carry the
   first format's answer into the second and third. That inflates H5 (overlap between
   formats) and shrinks every paired difference. §5.4's lower-bound sentence does not
   cover either. The Gemini ordering rule (an other-cluster submission between `r1`
   and `r2`) says nothing about formats inside a block.
3. §5.2 item 3 (context bleed) only sees a reference to another cluster. Same-cluster
   bleed between formats is invisible by construction.

Change: make "Gemini memory and past-chat reference off, attested, with the marker
test of `service-limits.md` Q7 (`PLUM-17` style) run once" a **precondition** for any
Gemini cell, not an alternative to a caveat. If the operator will not do it, run
Gemini in one format per block per day (spread the formats over days), and add
"between-format overlap on Gemini is an upper bound" beside the existing lower bound.

### F2. The "unsupported format" rule contradicts itself

Four statements, four rules:

- §2.4 Drop rule: "A format that fails hard on a service in `RQ` is retried once; a
  second hard failure makes it unsupported on that service, it is not run for `RS`
  and `BP`." One cell, two attempts, and the format is gone.
- §5.5: "A format with two or more hard failures in its six cells ... is unsupported".
  Two cells.
- §8: "Retry cap: one per cell. A cell with two failures is recorded as failed". A
  cell failure is two failed attempts, so under §5.5 "two hard failures" is read as
  two failed cells, which is four failed submissions.
- Sheet 3.1: "Supported (fewer than 2 hard failures)?", with `Truncated` and
  `Unreadable` columns that count the first attempt or the final one? Not stated.

The drop rule also makes the matrix adaptive: the `RS`/`BP` cells of a dropped format
are never run, so the evidence for §5.5 is only ever the `RQ` pair. The Gemini `F`
and `Z` columns would then have fewer than six cells, and the "two of six" threshold
no longer means what it says.

Change: state one rule. Suggest: a **cell** fails when both attempts fail; a format is
unsupported on a service when two cells fail for a format-attributable reason (F5).
Delete the "second hard failure makes it unsupported" sentence from the drop rule,
or make it the stop rule only ("stop spending on this format after two failed cells"),
and say that dropped cells are `not-run`, not `failed`, in sheet 3.1.

### F3. `RS-Z-GM` runs although the cap that cancels `RS-F-GM` applies to zips too

§2.1: "`RS-F-GM` (13 files) is predicted to be refused ... not run". §3.3: Gemini's
facts are "10 files, zip up to 10 files". `service-limits.md` §2.3: "ZIP files may
contain up to 10 files". `RS-Z-GM` is a zip of the same 13 flat files, yet R4 runs it
(`RS-Z-GM-r1`) and R8 runs `r2`. `BP-Z-GM` is a zip of 10, on the cap.

Effect: two Gemini submissions are predicted to fail on a vendor-documented limit.
If they do, they count as "refused / failed" in sheet 3.1, and §5.5's "two or more
hard failures in its six cells" is met by `RS-Z-GM-r1` and `-r2` alone. Gemini `Z`
would be declared unsupported by arithmetic, not by evidence about unpacking, even if
`RQ-Z-GM` and `BP-Z-GM` read fine. If the cap does not bind, the same two cells are
the evidence that it does not; either way they should not be silent.

Change: apply one rule to both shapes. Either cancel `RS-Z-GM` as
`predicted-unsupported (13 > 10)` (matrix 32, planned total 42, R4 = 4, R8 = 14), or
run both `RS-F-GM` and `RS-Z-GM` once as the test of the cap and exclude them from
the §5.5 count with a stated reason. Update §2.3, §2.4, §5.4 ("8 on Gemini") and
sheet Part 1 and 3.1 to match.

### F4. Today's `ah` turns an `F` command into inline text, silently

`ah ask --help` **(run)**: `-f, --file <FILE>  Attach one or more files as context
prepended before the question  [aliases: --attach-file]`. §3.1 says the same from
source: each file is `read_to_string` and joined with the prompt. The §7 command for
`F` is one `--attach-file` per flat `.md` file. Every one of those files is valid UTF-8
text. So on the current build an `F` cell would **succeed**: ten files are
concatenated into one blob and sent as `P0` would be. Only the zip would fail loudly.

The protections that exist do not catch this:

- C5 records the hash of `ah ask --help` and "the sentence documenting native
  upload". That is a documentation check. If D10 lands with the same flag spelling
  (the protocol expects that: "the flag spelling ... is set by the amendment"), a
  stale binary or a mis-built one passes the check and still concatenates.
- Appendix A checks flags, not behaviour.
- §8's "Wrong message placement" row checks where the instruction went, not how many
  uploads happened.
- Sheet 3.6 has a row "How `ah ask` delivered `F` and `Z`" but no per-cell pass/fail.

Change: add a **delivery check per cell**, from the `-v` log, as a hard check before
scoring: the number of upload events equals the expected file count (1, N or 1) and
the typed message is the instruction. A cell failing it is `rejected:delivery`, never
scored. Pilot this on `P0` or on a probe before any real cell. Also make `check_cmd`
refuse the `F`/`Z` forms when the recorded `ah` build has no native-upload capability
marker, instead of relying on a help sentence.

### F5. The hard-failure definitions are noisy and have no `P` baseline

§5.2 and §5.5 decide the recommendation from failures: unreadable (no externals
section, under 400 characters), truncated ("the externals section is not the last
section"; "wall-clock within 60 s of `--timeout`"; the `-v` log lacks a completion
line).

Problems:

1. "Externals not last" and "no externals section" are model-behaviour events (a
   model adds a closing note; omits the section because it found no externals). They
   happen with some base rate on `P` as well. There is no step that measures the base
   rate on `P` and subtracts or compares it. With a base rate of, say, 15 percent per
   answer, the chance that a given format has two or more failures in six cells is
   about 22 percent; at 10 percent about 11 percent. The "unsupported" verdict could
   come from this alone, and §9 would then say "no shape works at this size".
2. A failure caused by the service (usage limit, a night-time outage, a captcha) and
   a failure caused by the format both land in the same column. §8 separates them for
   `blocked:*` but not for `truncated`/`unreadable`.
3. The completion line for the `-v` log is "recorded in R0" from adapter code. R0 is
   offline; nothing says the line actually reaches `ah ask`'s stderr. If it does not,
   every answer is `truncated`. `P0` or R1 can show this, but the protocol says no
   such step.

Change: (a) report each hard failure of `F`/`Z` **beside `P`'s failures on the same
service**, and let "unsupported" require a failure type that `P` does not show
(attachment refused, unpack failed, silently dropped); (b) split "truncated" into
"cut by timeout" and "no externals section at the end"; the second is a note, not a
format failure, unless `P` shows none; (c) require the completion-line check to pass
on the first real answer before it can fail anything.

### F6. The run order breaks the protocol's own rules

1. **Same-day rule.** §2.4: "Within a block (cluster, service, rep) the three formats
   run on the same day". `RQ` `r2` is run as `RQ-P` in R5 and as `RQ-F`/`RQ-Z` in R8,
   separated by R6, R7 and most of R8. With any realistic pace (D9) that is days. The
   same is true of `RQ` `r1` if the probes (R2) end a day. Format and date are then
   confounded for exactly the cluster used for the only noise pair.
2. **Randomised order.** R1 is "fixed order, `P` first". That is declared, but on
   Gemini `P` is then always the only uncontaminated first submission of `RQ` `r1`.
3. **Gemini ordering rule.** "Between `r1` and `r2` of one cell at least one Gemini
   submission of another cluster has run." R7 is `BP` `r1`, R8 starts with `BP` `r2`.
   Between `BP-P-GM-r1` and `BP-P-GM-r2` there are only `BP` submissions. "Pass 2
   visits clusters in the reverse of pass 1's order" guarantees this for the last
   cluster of pass 1. The rule is violated by the stated order for `BP`, and (because
   ladder rungs count as `RS`) only barely met for `RS`.
4. **Noise pair is `P` only.** R5 is the "only noise pair per service" in the minimum
   subset; the "larger of the two cells' own ranges" of §5.5 is then undefined for `F`
   and `Z` until R8.

Change: run `RQ` `r2` as one block (all three formats, one day) after R4; interleave
one `RS` or `BP` Gemini cell between every `r1` and `r2` of the same cell (give R8 an
explicit interleave order, not "reverse cluster order"); randomise the R1 order too,
or record that `P` first is a known bias and report `RQ r1` separately.

## MEDIUM

### F7. "Can run without asking anyone" is not true

Line 14: "A session that has read only the campaign's `README.md` can run this protocol
without asking anyone." It cannot:

- D1, D9, D10, D11 and D12 are open, and four of them (D1, D10, D12 and the Gemini
  setting) block any real submission. D10 is a spec amendment plus code that "an agent
  cannot approve". **Without D10 not even the minimum subset's first step can run**:
  §3.1 C2 says `P` itself is delivered natively; only `P0` (unscored, two extra
  submissions outside the 14) runs.
- These are specified in the protocol and not written (checked: `tools/` holds only
  `build_master_table.py`, `gen_bundles.py` and their tests): `check_cmd.py` and
  `ladder_check.py` (both exist only in the appendices; I extracted and ran them
  **(run)** and the appendix tests hold except where noted in F17), `blind.py`, the
  hard-check script of §5.2, the log writer, the prompt generator, the probe-material
  generator, the planted-copy generator and its six-hunk diff, the byte-identity
  check of §3.3, the `RQ` join script, the flat-name generator (`gen_bundles.py` writes
  a tree today), and the leak-test sampler. A session with only the README would have
  to write or request ten components.
- §8 row 7 requires asking the operator whether to proceed without `--incognito` if
  the first ChatGPT temporary chat fails; that is a plan-rule change (see F1 point 1)
  and an operator question.

The gates in §10 are right. The harm is the sentence on line 14 and §2.3's "minimum
viable subset: 14 submissions", which hides that none of the 14 can run before D10 and
D12. Change: replace line 14 with the list above; state the minimum subset as
"14, after D10 and D12; otherwise 2 `P0` cells".

### F8. Blinding replacement corrupts domain words; location resolver biases the uncited check

§5.1 item 3 replaces by `[X]`: "zip, archive, unpack, unzip, extract, attachment,
attached, packed, bundle, member, 'I ran', Python, 'could not open', and a count of
files seen". In specification text these are ordinary words: "archive" (the store),
"extract", "bundle", "member" (a group member), "attached" (an attached volume),
"packed". A finding about "archive entries in the CAS" becomes "[X] entries in the
CAS", and V1, which must decide "the spec already says it" against the real files, now
reads a different claim. "A count of files seen" is not defined.

§5.1 item 2 normalises every `location` to `<path> :: <heading>`. The uncited-file
check (§5.2 item 5) and "files with a valid finding" (§5.6) depend on that resolver.
A `P` answer cites a heading in one long document; an `F` answer cites a file name. If
the resolver is weaker on one shape, that shape shows more uncited files, which is the
H1 hard check, so the result is partly a measurement artefact. Sheet 3.5 treats a
format difference in `UNRESOLVED` as "a resolver defect, not a result", but only after
the fact.

Change: blind by an allow-list of delivery artefacts (file names, `files/`, `review.md`,
"Pasted text", the sentence patterns "I unpacked", "the archive contains", "attached
file N") rather than single common words; test the replacer on the pilot packs for
false hits; test the resolver on a hand-made set of 10 locations per format before R1
and report its resolution rate then.

### F9. The scoring sheet defeats its own blinding

Part 1: "`Blind id` is filled by `blind.py`; the scorer never sees the `Cell` column
next to a blind id." The same table has `Cell` and `Blind id` as adjacent columns.
Part 2's block header is `### <cell id>   blind id: <id>   judges: ...` and §6 says
filled blocks go to `experiment/scoring-results.md`, the file the named judges write
to. A judge reading or appending there sees format and service next to its blind id.

Change: split into two files: a `key.tsv`-class private map (cell to blind id) that no
judge reads, and a results file keyed by blind id only; fill the cell id in by script
after judging.

### F10. `P3` is one cluster, not three

§5.3 defines `P3` "(`RS` and the ladder only)". §5.5: "the paired difference of each
primary measure in each of the 3 clusters ... 3 pairs x 2 services x 3 measures is 18
comparisons"; "A difference larger than the ranges in all three clusters". Sheet 3.2:
"3 rows per pair and measure per service". For `P3` there is one cluster (RS), so the
"all three clusters" test cannot hold and the 18 is wrong (12 + 6 single-cluster
ones). `P3` is also the only measure with ground truth, which makes it the one most
worth a clean rule.

Change: say `P3` is reported per cell for `RS` only, with its own two-rep range, and is
excluded from the "pattern worth repeating" rule; fix the comparison count.

For the rule itself: I simulated pure noise **(run)** (normal draws, 2 reps per
cell). The per-cluster condition "|difference of means| larger than the larger r1-r2
range" passes about 22 percent of the time; all three clusters in the same direction
about 0.3 percent; across 12 comparisons that is about 3 to 4 percent false patterns.
That screen is conservative enough. It is also nearly blind to a real effect of
ordinary size, which §5.5 already says.

### F11. What the validity judge reads for `RS`

§5.3: V1 gets "the cluster's files". For `RS` the reviewers read the **planted copy**
(§3.4). Not stated: which files V1 and V2 read. If V reads the original, every found
planted defect is `INVALID` ("the spec already says it") or `UNCLEAR`, and `P1`/`P2`
for `RS` are depressed in proportion to how well a format reads. If V reads the copy,
planted defects (six, probably rated HIGH) enter the `RS` valid C/H union and move
`P1` by a lot: six of a pool that may be 20 groups.

Change: V reads the planted copy; planted-defect groups are tagged by the key and
**excluded** from `P1`, `P2` and the pooled union (they are scored by `P3` only);
say so in §5.3.

### F12. Size ladder

1. "Counts are per answer ... so the larger rungs are not penalised for spreading the
   same output over more files" (§5.6). That holds for the denominator of a ratio, not
   for "the number of `RS` files with at least one valid finding": a reviewer has a
   bounded answer and more files to cover at `LD3`; the `RS` files' count falls with
   no reading failure. The soft-fall-off signal therefore includes an output-budget
   effect and cannot say "read worse".
2. The estimate is bytes / 4. Specification markdown (tables, identifiers, paths)
   typically costs more tokens per byte than prose. If the real count for `LD2` is
   20 percent higher, "142K ... leaves about 50K" becomes about 22K against a 192K
   window. Nothing in the protocol validates the estimator; the packer's own estimate
   is the same formula (`pilot-bundles.md` item 5). Tokenise one pack with a real
   tokeniser and record the ratio before fixing the rung sizes.
3. `LD3` is "over the window by design" for Gemini, so two Gemini deep-think
   submissions are spent where the outcome is predicted, while `RS-F-GM` is cancelled
   for being predicted. The Gemini cap bracket is therefore (`LD2`, `LD3`) by
   construction. If the aim is the bracket, add one rung between (about 250K) or say
   the Gemini ladder is a window check only. For ChatGPT `service-limits.md` notes the
   Enterprise behaviour of a 110K-token context prefix; `BP` (138K) and `LD2` already
   sit above it, which the uncited-file and planted-recall checks will show, but only
   if the pooled files test (F8) is sound.
4. The plan says the ladder runs "in the format that works best"; the protocol runs it
   in `P` before the matrix has said which works. That is stated in §2.2 but is a
   deviation from the plan text and should be recorded as one.

### F13. Probe design

1. §2.3 minimum-subset step 2 says "the probes decide which `RQ` cells run"; R3:
   "skip a cell a probe has already refuted". `PR-F13-CG` attaches 13 files. If it is
   refused, that says nothing about `RQ-F-CG` (9 files) or `BP-F-CG` (10). The
   inference holds for `PR-Z-CG`, not for the count probe. A single 13-file probe also
   gives a bracket (9 to 13) that the real `BP` cells then have to close at full cost
   ("Do not bisect").
2. One probe is one sample. "Whether ChatGPT unpacks a zip" depends on Data Analysis
   availability in that chat (vendor, hedged), so it can vary between submissions;
   `PR-Z-CG` is n = 1 for `Z` on ChatGPT.
3. The probe prompt is given with an alternative: "(or: the attached archive; unpack
   it first)". There must be two prompt files, one per probe, each with its hash. As
   written a session can paste both variants.
4. The probe reads only the first line of each file. A retrieval index can answer it
   without reading the body; it tests opening, not reading. That matches what the
   protocol claims for it, so only record it as an opening test in §3.2.

### F14. Retries

- "Retries (§8, one per failed cell): up to 44" doubles the worst-case budget; D9 is
  open and `service-limits.md` records a possible Gemini cap of about 10 Deep Think
  prompts a day (M, stale). With 18 planned Gemini submissions plus probes, two or more
  Gemini days is the expected case, and the "same day within a block" rule (F6) then
  breaks for every block that spans a day boundary. §2.3 only says "a day ends when a
  service reports a usage limit"; it gives no rule for a limit hit inside a block
  (finish the block next day? discard?). Add one.
- A retry after a model-behaviour failure (F5) is a re-draw from the same
  distribution. The scored attempt is then conditional on the first having failed;
  the failure is not counted in sheet 3.1 unless both fail. A format that fails half
  the time looks supported. Count first-attempt failures separately and report them.
- `.a2` suffix for the retry, "the index row names the attempt that is scored": say
  that the attempt scored is always the last one, and that the pooled union of the
  cluster contains only scored attempts.

### F15. Campaign rule against campaign-only scripts

Plan: "A defect in `ah bundle` ... is fixed in agent-harbor ... never worked around in
a script that lives only in this campaign." Protocol rule 6: "Nothing is worked
around." Yet §2.1 builds `RQ` `P` with a join "by a script" ("a stated interim"), the
flat-name generator is "a tool defect to record, not a campaign-only script" while no
tool change is planned before R3, and the planted-copy generator and the `RQ` probe
material are campaign-only by nature. The first two are exactly the pattern the rule
forbids; the protocol marks them as interim, which a reader can take as permission.

Change: say in §0 that these three scripts are an operator-approved exception to rule
6 and the plan rule (name who approves, D-number), or land the `ah bundle` fixes
(`--repo` resolution, flat output, MANIFEST) first and run from those.

### F16. Judge pipeline

- D "pools the extracted findings of every answer of one cluster". Scoring of any
  answer of `BP` therefore waits for all twelve `BP` answers and every retry; `P1`'s
  denominator changes with each later run. State that scoring starts after R8 and
  after the last retry, and that the minimum subset yields no scored `P1`.
- Ladder rungs `LD2` and `LD3` are "clusters" for D and `P1`, with four answers each
  against twelve for `RS`. `P1` across rungs is not comparable; §5.6 avoids `P1`, so
  say so.
- V2 "judges every group V1 rated `VALID` with `CRITICAL` or `HIGH`, plus a seeded
  sample of 30 other groups": V2 never sees a V1 `INVALID` C/H group (except by the
  30-group chance), and a disagreement can only lower a rating ("recorded as
  `UNCLEAR`"). Cohen's kappa on a sample that is mostly `VALID` is dominated by
  prevalence; report raw agreement and the 2x2 table, and let V2 also see a seeded
  sample of V1 `INVALID` C/H groups.
- V1 is given "the cluster's files". For `LD3` that is about 398K tokens, more than a
  local judge sub-agent can usually hold with its instructions. Say what V reads
  (the files the group's location names, plus the primer), not the whole cluster.
- A V1 and V2 over hundreds of groups for `BP` has no stated unit size or cap per
  call; "at most two judge sub-agents run at once" is the only throttle.

### F17. Command check

I extracted Appendix A and ran it **(run)**. It passes the listed tests, including the
`--prompt-file` case. Gaps:

- §7 says "The check also verifies that the prompt file's sha256 equals the one in
  `inputs-manifest.md`." The code in Appendix A has no such step.
- Passes: `--no-incognito` appended after `--incognito` (the help lists
  `--no-incognito`), `--temporary`, `--model gpt-4o` (changes the model; the
  deep-think rule is about the level but `--model` is service-dependent), a second
  `--timeout 120` after `--timeout 3600` (only the first occurrence is read), and a
  doubled `--deep-think`. Fails safe but wrongly: `--timeout=3600` and
  `--service=chatgpt` (the `=` form) are rejected, because the value is read from the
  next token.
- §7 builds the string with `"${cmd[*]}"`, which discards quoting; a profile name
  with a space would split. Pass the array through a null-separated or JSON form.
- Flags checked against `ah ask --help` **(run)**: `--deep-think`/`--pro`,
  `--incognito`, `--non-interactive`, `--service`, `--browser-profile`, `--timeout`,
  `--no-stream`, `-v`, `--prompt-file`, `--attach-file` all exist in 0.6.17-dev. Against
  `specs/CLI/ai-workflow.md` **(run, grep)**: `--incognito`, `--non-interactive`, `-v`
  and `--attach-file`/`-f` do not appear in its OPTIONS block (`incognito` 0 hits,
  `non-interactive` 0, `verbose` 0). The spec is behind the binary; the protocol's
  "flag spelling ... set by the amendment" should also list these as spec drift to
  record (§9 mentions only the Gemini incognito gap).

## LOW

### F18. Leak test

15 answers, two judges, 30 guesses; "17 or more is a leak (p about 0.007)". I checked
the binomial **(run)**: P(X >= 17 | n = 30, p = 1/3) = 0.0072, P(X >= 15) = 0.043; both
figures in the protocol are right. Two things the p-value does not cover: the two
guesses on one answer are not independent (same text, same fingerprints), so the
effective n is below 30; and a modest leak (say 50 percent correct, 15 of 30) is
missed with high probability, so "no leak found" is weak evidence. Report the observed
count and its interval rather than a pass/fail only. The service is visible from
style, so run the guess within service, as the cell designs do.

### F19. Pilot `P` is not the protocol's `P`

§4: `P` "contains MANIFEST.md first, then every file ... under a `## <path>` heading".
`pilot-bundles.md` item 3: the pilot's packed file has **no** manifest and no
revision, only an HTML comment header; item 6: each file starts with ``## `path` ``
(backticked) at the same heading level as the documents' own `##` headings, so a
reader "cannot tell a file boundary from a section by level alone". So the token
counts in §2.1 (62,958; 138,141; 49,981) are for a pack **without** MANIFEST (about
1.6 to 2.0 KB, roughly 500 tokens), and §2.1's "byte-identical file contents and the
same MANIFEST in all three shapes" needs a changed packer. The `P` sentence in §4
promises `## <path>`; the real form is backticked. Add a step that builds `P` with
MANIFEST first and re-counts, and reword the `P` sentence to the real form.

### F20. Small things

- §2.1, `RQ` row: "49,981 (31,335 spec + 18,500 primer)". The parenthetical sums to
  49,835 **(run)**. The 146 extra is the packer's per-heading overhead (the `RS` row
  shows the same pattern, 42,553 + 20,255 = 62,808 against 62,958, and §2.2 explains
  it only there). Say so in the `RQ` row.
- Judge names: sheet header "D grouping (D2 for `RQ`)" collides with decision D2
  (skip ledgers) in the same document. Rename judges `JD`, `JD-b`.
- §3 preface: "the campaign's accounts are Pro tier". `service-limits.md` §2.3
  (9to5google) says Deep Think is an Ultra-only level. If the Gemini profile is not
  Ultra the first Gemini submission fails at mode selection. Record the actual tier in
  `preflight.md` in R0 and use it for D9.
- `-v` stderr is committed after every cell (§6). Its size and content (debug logs of
  a browser adapter, possibly page snapshots of the private specs) were not checked;
  look at one before D1 lets anything be pushed.
- Minimum subset: no `RS` `r2`, so §5.6's "more than the `RS` rung's own r1 to r2
  range ... in both reps" cannot be evaluated; the "first size signal" at step 6 is one
  rep of `P3` against one rep. Say it is anecdotal.
- Minimum subset step 3 includes `RQ-Z-GM-r1`, where the Gemini zip behaviour is
  learnt by spending the real cell; accepted in §3.3. Fine; just record it as a probe
  in sheet Part 1.

## Arithmetic and facts checked

Recomputed from `master-table.json` **(run)**:

- `RQ`: 1 + 5 = 6 spec files, 2 primer files, 8 paths, 9 files in `F` with MANIFEST;
  31,334 spec tokens (protocol 31,335), 18,500 primer. Correct.
- `RS`: 7 spec + 5 primer, 4 ledgers of 23,947 tokens left out, 13 files in `F`. 42,553
  \+ 20,255 = 62,808. Correct. `BP`: 9 files, 138,007 table, 138,141 pilot pack, 10 in `F`.
- Ladder (Appendix B, extracted and run): `RS` 62,808, `LD2` 18 + 5 = 23 paths 141,667,
  `LD3` 99 + 5 = 104 paths 398,288. The protocol's three lines match exactly.
  Tolerance ranges (127.5K to 172.5K; 340K to 460K) contain `LD2` and `LD3`.
- Submission counts: matrix 3 x 3 x 2 x 2 = 36, less 2 = 34; ladder 2 x 2 x 2 = 8;
  probes 2; total 44. R1 to R9: 2 + 2 + 4 + 5 + 2 + 2 + 6 + 15 + 6 = 44, equal to the
  sheet's count. Minimum subset 2 + 2 + 4 + 2 + 2 + 2 = 14. All correct (before F3).
- `Review-Methodology.md` §2: the Role, four lenses, output format and mandatory
  closing text in §4 match the template word for word; the added **Material**
  paragraph is declared.
- Chance of three same-sign differences, 0.25; correct. Leak-test p-values, correct.

## What is solid

- Honest about power. The protocol does not claim a quality ranking at n = 3 clusters
  x 2 reps, withdraws H3, and makes `P` a default stated as one. The "pattern worth
  repeating" screen is a reasonable false-positive guard (F10).
- Hard failures are scripted from the raw answer before blinding; judges never see
  the key, the raw answers or the log; the planted-defect idea gives the one piece of
  ground truth and uses a copy, not the repository.
- The `--pro` substring trap in the command check is real and fixed by token matching;
  it is tested.
- Pre-flight facts carry an evidence status (`established`, `operator-attested`,
  `claimed-not-confirmed`, `unknown`) and the Gemini `--incognito` no-op is stated
  rather than hidden.
- Every number I recomputed from `master-table.json` matches; the ladder check is
  reproducible; the order of runs puts the cheap, high-information cells first and
  holds `LD3` until `LD2` is read.
- Failure handling distinguishes defect from cell and forbids fallback to a weaker
  modality and any credential handling, in line with the plan's rules.

## The three changes to make first

1. **Fix the failure rule as one definition (F2, F5, F3).** One cell-failure
   definition (both attempts), one "unsupported" rule that needs a failure type `P`
   does not show, a split of "truncated", and the same 10-file treatment for
   `RS-F-GM` and `RS-Z-GM`. This is the rule §9 stands on.
2. **Make Gemini isolation and delivery verification preconditions (F1, F4).** Memory
   off plus the marker test before any Gemini cell, and a per-cell delivery check from
   the `-v` log (upload count, typed message) that rejects an `F` cell that arrived
   as inline text. Without these, half the matrix can be invalid with nothing in the
   log to show it.
3. **Re-order the runs and rewrite the opening claim (F6, F7).** Run `RQ` `r2` as one
   same-day block, interleave another cluster between every Gemini `r1` and `r2` (BP
   included), randomise R1, and replace line 14 with the real list of what a session
   needs from the operator and what is still unwritten.
