<!-- cspell:ignore CPATH ctfs -->

# New questions (confirm-re054)

These are findings that hold and need an operator decision that no entry in `questions/index.tsv` covers. I matched by
the decision asked, using keyword searches over every `Q-*.md`, and found no match. The batch question files
(`questions-d088.md`, `questions-d089.md`, `questions-d090.md`, `questions-d091.md`, and d083's
`questions-d083.md`) never reached the index: its inbox stops at d059. Those files are not in this directory, so
the options below come from the batch reports and `checks.json`. Where a report names a recommendation, the entry
gives it. Each entry's `ref` in `resolutions.json` is `new:<n>`.

## new:1 — reprobuild-pm: refuse an undeclared host in `repro infra apply`?

A host the registry does not declare skips the managed-elsewhere refusal and the os-release base check, and plans a
full apply. A typo in `--host` or `$REPRO_HOST` therefore turns off the protection instead of failing. Should an
undeclared host be refused, and should the base check run for every host?

- Options (the d088 report says three are drafted in `questions-d088.md` and recommends option 3): keep today's
  backward-compatible behaviour and only report it on the `registry:` line; refuse an undeclared host unless the
  caller acknowledges it; refuse an undeclared host and run the base check for every host.
- Record: reprobuild-pm `issues/2026-11-30-an-undeclared-host-identity-skips-the-managed-elsewhere-refusal-and-the-base-check.md`
  (`9995581f`), status `provisional (awaiting decision)`.
- Report (d088): "**(F04)** Should `repro infra apply` refuse a host its registry does not declare, and run the base
  check for every host? Recommended: option 3."
- Quoted spec: `spec/CLI/infra/apply.md`: "No registry, or a host the registry does not declare, plans as before";
  "A host the registry does not declare is not checked." `spec/ReproOS-Add-On-Mode.md` §8.1: "Writing system objects
  on a distribution host must be declared, never inferred."

## new:2 — reprobuild-pm: refuse a Nim package whose `.nimble` has hooks, or run the hooks?

Nim.md makes NimScript tasks, before/after hooks and `exec()` the triggers for Mode B. But Mode B is a plain `nim c`
that never runs them, so the fallback drops the very behaviour that selected it. Should such a package be refused,
or should Mode B run its hooks?

- Options: refuse it, as the Nimble catalog already does for third-party packages (NPC-AREQ23, recommended); or run
  the hooks in Mode B.
- Record: reprobuild-pm `issues/2026-11-30-a-nim-package-whose-nimble-hooks-select-the-fallback-is-built-without-running-them.md`
  (`ba1cd41a`), status `provisional (awaiting decision)`.
- Report (d088): "**(F20)** Should a Nim package whose `.nimble` has build/install hooks or a top-level `exec()` be
  refused (recommended), or should its hooks run in Mode B?"

## new:3 — codetracer-pm: what does a scoped direnv authorization bind after it is granted?

The tracked tree and the tracked `.envrc` are verified. But the locked Nim `.envrc` also sources an untracked `.env`,
the sibling flake-overrides plugin and automatic sibling flake overrides (`NIX_FLAKE_OVERRIDE_AUTO=1`), and nothing
binds any of them. A later `direnv exec` in build-decoder is not verified again. Must the authorization bind these
inputs, or are they accepted as outside it?

- Options (from the check; d083's drafted options are in `questions-d083.md` Q1): bind every sourced input into the
  authorization; re-verify at each later `direnv exec`; or state that these inputs are outside the trust boundary.
- Report (d089): "#0 ... outcome: question Q1; no edit". Check summary: "the locked Nim .envrc also sources an
  untracked .env, the sibling flake-overrides plugin and auto sibling flake overrides (NIX_FLAKE_OVERRIDE_AUTO=1) that
  nothing binds; build-decoder's later `direnv exec` is not re-verified."

## new:4 — codetracer-pm: what freshness contract does runner-availability evidence carry?

The runner census has no time, revision or freshness bound. The label-set half was filed as a record. Which
freshness rule (age, revision binding, re-check at scheduling time) governs the census?

- Options (d083's Q2): give the census a timestamp and a maximum age; bind it to a fleet revision; or leave
  scheduling-time preflight to fleet tooling and say so. The check found "Scheduling-time preflight belongs to fleet
  tooling."
- Record for the measured half: codetracer-pm
  `issues/2026-11-30-the-runner-selector-guard-checks-each-runs-on-label-alone-and-passes-a-label-set-no-runner-carries.md`
  (`ccc6bfd9`, open).
- Report (d089): "#4 ... outcome: record ccc6bfd9 + failing arm branch; freshness = Q2".

## new:5 — codetracer-pm: what concurrency contract does the constant Repro Cargo target slot have?

A slot is retired by `mv`, with no lock and no in-use check, so two concurrent builds can race. The sequential
compiler-transition half was settled in spec `911975ac`. Must retirement take a lock or check for use, or is
concurrent use of one slot unsupported?

- Options (d083's Q3): a lock around slot use and retirement; an in-use check before `mv`; or declare concurrent use
  unsupported and refuse it.
- Report (d089): "#5 ... outcome: sequential half in spec 911975ac; concurrency = Q3". Check: "Concurrency: slot
  retire by mv with no lock/in-use check."

## new:6 — codetracer-pm: does the native-header provenance boundary admit the inherited `CPATH` suffix?

GCC searches an inherited `CPATH` suffix before the system headers; a decoy header was measured. The suffix is kept
on purpose, while the spec states a provenance boundary it defeats. Should the suffix be dropped, or should the
boundary be restated to admit it?

- Options (d083's Q4): drop the inherited suffix; keep it and restate the boundary; or move to `--passC -I` only,
  which the code already uses. That makes it partly a "spec lags code" case.
- Report (d089): "#7 ... outcome: question Q4". Check: "GCC searches inherited CPATH suffix before system headers
  (decoy measured); suffix retention is deliberate; code uses --passC -I, not CPATH (spec lags code)."

## new:7 — codetracer-pm: what is the approval state of producer interfaces that are already implemented?

The interfaces are implemented while their governing spec is still proposed, and its status line says it is
unapproved. Should the owner approve the spec as implemented, or record the implementation as provisional?

- Options (d083's Q5): approve the spec as it stands; or keep it proposed and mark the implementation as ahead of
  approval.
- Report (d089): "#11 ... outcome: question Q5". Check: "Implemented-yet-proposed status; status line already says
  unapproved."

## new:8 — trace-format: is an incomplete decode status a mandatory acceptance decision?

It is unclear whether forward-compatibility skips count as partial-success publication. Making rejection mandatory
would contradict the forward compatibility in `trace-events.md`. Which rule governs?

- Options (d083's Q6): every incomplete decode is a rejection, which conflicts with forward compatibility; skipped
  unknown kinds are a stated success class and other gaps reject; or the acceptance decision is left to the consumer.
- Report (d089): "#22 ... outcome: question Q6". Check: "Ambiguity whether forward-compat skips count as
  partial-success publication; mandatory rejection would contradict trace-events.md forward compatibility."

## new:9 — trace-format-spec: under what condition does the 69 µs pause budget hold?

`ctfs-keyed-families.md` §8.1 and OQ-4 state the 69 µs budget without a condition. DR-11, however, records that
`w2hf` cannot meet it on a host with no spare core. Should the budget be conditioned on spare cores, or should the
design keep it unconditional?

- Options: state the budget for hosts with a spare core and name the saturated-host behaviour; keep it
  unconditional and treat the saturated case as an open defect; or revise the number.
- Report (d089): "#23, holds in part, low. §8.1 and OQ-4 state the 69 µs budget without a condition, while DR-11
  records that `w2hf` cannot meet it on a host with no spare core ... The budget is the owner's decision, so this is
  Q7 and I made no edit."

## new:10 — trace-format-spec: are the conformance non-vacuity checks a release gate?

The remedies in `conformance-testing.md` are SHOULD or advisory, and there is no writer×reader gate. Should they be
MUST-level release gates?

- Options: make "assert the resolved entry" and "prove the test bites" MUSTs, with a writer×reader matrix gating
  release; or keep them advisory.
- Report (d089): "#24, holds in part, low. The remedies in `conformance-testing.md` are SHOULD or advisory, with no
  writer×reader gate ... Whether this becomes a release gate is policy, so it is Q8."

## new:11 — trace-format / codetracer-pm: what do the `meta.dat` totals mean when the file is written once at open?

`meta.dat` is "written once, at open ... never rewritten", but its MCR block carries `total_threads`,
`total_events` and `total_checkpoints`, which are not known at open. The two writers disagree: one writes zeros, the
other writes real totals at close. Which rule governs?

- Options: reserve the fields (written 0, ignored), derive the counts from the members, and drop §4.1's duplicate
  layout (recommended); or allow a rewrite at close.
- Report (d090): "**Q1 (#1).** `meta.dat`'s `total_threads`, `total_events` and `total_checkpoints` cannot be known
  when the file is written once at open. Recommended: reserve them (written 0, ignored), derive the counts from the
  members, and drop §4.1's duplicate layout."

## new:12 — trace-format-spec: add a "not observed" return value for the Bash recorder?

The Bash recorder records a definite return status in cases where it knows it cannot reproduce it: `return $(cmd)`,
`$RANDOM` and `++`. The fix needs a "not observed" value in `trace-events.md`, distinct from `VoidReturn`. Should
the format gain that value?

- Options: add a "not observed" return value and have the recorder emit it when it can tell from the argument text;
  or keep definite integers and document the limit.
- Report (d090): "In Shell-Recorder.md, where the Bash recorder can tell from the text of a `return` argument ... that
  it cannot reproduce the returned status, it should record the status as not observed instead of an integer. This
  needs a 'not observed' value in codetracer-trace-format-spec `trace-events.md`, distinct from `VoidReturn`. The
  format addition is not mine to choose alone." The ledger (d090 `ledger-waiting.json` #10) says: "Needs the format
  decision first".

## new:13 — trace-format-spec: must a trace carry its filter files' bytes?

`Trace-Filters.md` §2 promises that post-trace tooling "can audit which filters were applied", but §7 records only a
path and a sha256. Must an uploaded trace embed the filter bytes?

- Options: embed them as `filters/<sha256>` (recommended); or keep the hash only and weaken the audit promise.
- Report (d090): "**Q2 (#17).** Must a trace carry its filter files' bytes, so that an uploaded recording can be
  audited? Recommended: embed them as `filters/<sha256>`."

## new:14 — codetracer-pm: does `ct shell` promise every build system?

`CodeTracer-Shell.md` §1 says it "extends this to arbitrary build systems", but it intercepts only `execve`, `execv`
and `execvp`. Does it promise every build system, or only launchers that are dynamically linked?

- Options: list the intercepted entry points (including `posix_spawn*`) and report any compiler run that was not
  instrumented (recommended); or narrow the promise to dynamically linked launchers.
- Report (d090): "**Q3 (#18).** Does `ct shell` promise every build system, or only launchers that are dynamically
  linked? Recommended: list the intercepted entry points (including `posix_spawn*`) and report any compiler run that
  was not instrumented."

## new:15 — metacraft-pm: how does a partner-link click reach the checkout, and how long does it count?

The portal records clicks in `link_clicks`, but nothing reads them, and no path from `/l/{link}` to a
`partner_checkout_link` signal is specified. Which carrier and lookback window apply?

- Options: the redirect adds `mcl_ref=<link id>`, the product keeps it for 30 days (last click wins), it is passed as
  billing `metadata.partner_link` and recorded as a `partner_checkout_link` signal, and `link_clicks` stays evidence
  only (recommended); or another carrier or window.
- Report (d091): "**Q1 (F22):** how does a partner-link click reach the checkout, and how long does it count?
  Recommended: the redirect adds `mcl_ref=<link id>` ..." The ledger (d091 `ledger-waiting.json` F22) says: "waits on
  Q1".
