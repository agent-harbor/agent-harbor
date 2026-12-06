# New questions (confirm-re062, 2026-11-30)

No entry in `questions/index.tsv` asks these decisions. Each is referenced from `resolutions.json` as `new:<n>`.

## new:1 — Must a ReproOS image pass a mandatory release-qualification target before it is published?

`repro test` is the fast developer collection, and every layer that builds, boots, writes carriers, switches generations or compares image bytes is opt-in and skips visibly, so a broken boot or carrier path does not stop a release. Should reproos define a mandatory release-qualification target, whose evidence is bound to the published artifact digests and checked by publication?

- Project: reprobuild-pm (tracker) / reproos (`AGENTS.md`). Batch ros-b1 F7, cluster `reproos-product-docs`.
- Record: reprobuild-pm `issues/2026-11-29-no-mandatory-release-qualification-target-runs-the-opt-in-boot-attestation-and-byte-reproducibility-layers-before-a-reproos-image-is-published.md` (status `confirmed`, GAP, Medium; filed `4ad7beea`, evidence added `3b04a9eb`). Its § Expected reads "Not specified. Proposed".
- Options:
  1. **Mandatory `release-qualification` target** (the report's proposal). It runs every opt-in layer as required on the exact image to be published, plus `attestation-local-vm`; its evidence names each artifact's SHA-256; `incus-publish` and the image release refuse an artifact without matching evidence; `AGENTS.md` stops calling `repro test` "complete".
  2. **Scheduled gates only.** Keep the opt-in layers and the planned scheduled runs (Campaign-Completion M12/M15/M16, Attestation-Validation M3), with no publication-side check; correct the "complete" wording only.
  3. **Defer** until an attested image is published at all (none is today).
- The report (`reports/ros-b1/report.md`, § "Proposed amendments (not made: each is a design choice for the owner)"):

  > 4. **F7**, reproos `AGENTS.md`: name a mandatory `release-qualification` target, bind its evidence to the artifact digests, and stop calling `repro test` "complete". This is not edited, because `AGENTS.md` describes targets that exist and the target does not.

## new:2 — Which harness decides that a CodeTracer MCR replay succeeded, and does it read the child's exit status?

The MW88q harness reported `rep rc=78 complete=True … COMPLETE PASS` for a replay that exited 78 before consuming the divergent slot; MW88r-B §3.3 records that false PASS, but the harness (`mw88m-verify.ps1`) is an off-repo script and no repository document states the success rule. Should a repository harness own a success rule (normal child termination, replay-worker status, complete consumption of the expected event stream, no divergence), and should the pre-fix PASS sweeps in the landing reports be annotated?

- Project: codetracer-pm. Batch x3ct12 F3, cluster `cov-codetracer-specs-spec-recording-backends-part-3`. Held in part (design, medium); not filed, waiting in `reports/x3ct12/ledger-waiting.json` (bound reached).
- Related, not covering: Q-006 (whether landing memos such as `MCR-Stage0-MW88*-Landing.md` are specifications) decides only the annotation half.
- Options:
  1. **A repository harness owns the success rule** (the finding's fix): success is normal child termination, successful replay-worker status, complete consumption of the expected event stream and no divergence; a spec names that harness.
  2. **Keep the off-repo harness**, add the exit-status check there, and annotate MW88r-A §3.2 and MW88r-D §4 with a pointer to MW88r-B §3.3.
  3. **No change**: the landing reports are records (Q-006 option 1) and MW88r-B already records the false PASS.
- The report (`reports/x3ct12/report.md`):

  > MW88r-B already records the false PASS, and the harness (`mw88m-verify.ps1`) is an off-repo script, so CRITICAL does not hold. The residue: the MW88r-A §3.2 and MW88r-D §4 PASS sweeps also predate the fix, and nothing annotates them. Ledger. It needs an owner answer on which harness (if any in a repository) carries the success rule.
  >
  > - F3: which harness, if any in a repository, decides replay success today, and whether it reads the child's exit status.

## new:3 — Should CodeTracer's "redaction at capture" and "findings never leak recorded secrets" claims be gated?

The one-pagers promise "Redaction at capture, not display" (C3) and "findings never leak recorded secrets" (C6), but `Marketing/Ops/Claims.md` has no GATED row for them while the engineering work (Continuous-Server-Recording redaction deliverables) is unchecked. Should the claims be gated on those deliverables, or reworded to a verified coverage statement?

- Project: codetracer-pm. Batch x3ct12 F8, cluster `cov-codetracer-specs-marketing`. Held in part (contradiction, medium); not filed, waiting in `reports/x3ct12/ledger-waiting.json` (bound reached).
- Options:
  1. **Add a GATED row** to `Marketing/Ops/Claims.md` for both claims, gated on the Continuous-Server-Recording redaction deliverables (the report's proposal).
  2. **Reword the pagers now** to a verified coverage statement (the finding's fix: replace the unconditional no-leak claim).
  3. **Keep the claims as written.**
- The report (`reports/x3ct12/report.md`):

  > The engineering gap is already planned: `milestones/Continuous-Server-Recording.milestones.org` (…). Whether to gate the claim is the marketing owner's decision. Ledger.
  >
  > 5. **F8:** add a GATED row to `Marketing/Ops/Claims.md` for "capture-time redaction / findings never leak recorded secrets", gated on the Continuous-Server-Recording redaction deliverables. This is the marketing owner's decision.
