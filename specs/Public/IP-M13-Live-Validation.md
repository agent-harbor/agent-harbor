# IP-M13 Live-Validation Procedure

This document is the **live-run companion** to milestone IP-M13 in
`specs/Public/Iterative-Planning.milestones.org`. It describes a
reproducible end-to-end run of `ah plan --iteration=auto` against a
real goal in the agent-harbor repository, so a future engineer can
execute it once LLM provider credentials are available.

The offline-smoke equivalent of every verification test in this
milestone has already passed (see "Offline coverage" below); the
purpose of this document is to (a) record the gap between offline and
live verification, (b) name a concrete test goal, and (c) lay out the
exact commands the live procedure runs.

## 1. Test goal

**Selected goal**: turn the existing prose spec at
`specs/Public/CLI-FS-Snapshot-Provider-Selection.md` (63 lines) into a
milestone file at
`specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org`.

**Why this goal.**

- The spec is short (63 lines), focused on a single subsystem (the
  snapshot-provider selection algorithm in `ah-fs-snapshots`), and
  does not yet have a milestone file. A live IP-M13 run produces real
  output that contributes to the project, not throwaway test text.
- The supporting context (`crates/ah-fs-snapshots`,
  `crates/ah-fs-snapshots-btrfs`, `crates/ah-fs-snapshots-zfs`,
  `crates/ah-fs-snapshots-git`, the CLI `ah health` /
  `ah agent fs status` commands) is concentrated in a small number of
  files. The discovery pass should fit comfortably within the IP-M9
  token budget.
- The scope is intentionally bounded so the iteration loop has a real
  chance of converging within the default cap of 5 iterations. A
  larger goal would not exercise the convergence path — it would just
  hit the cap.

**Alternate goals** (if the selected goal proves to be too small or
already-done by the time live verification runs):

- `specs/Public/Agent-Anti-Halting.md` — substantially larger
  (2,735 lines) but well-scoped. A good "stress test" goal once the
  primary path is green.
- `specs/Public/Existing-VM-Fleet-Setup.md` — focused on a single
  subsystem, similar size to the primary goal.

## 2. Command

```bash
ah plan --iteration=auto \
  --related-spec=specs/Public/CLI-FS-Snapshot-Provider-Selection.md \
  --directory=specs/Public \
  "Decompose the snapshot-provider selection algorithm documented at
   specs/Public/CLI-FS-Snapshot-Provider-Selection.md into milestones
   for an ah-cli refactor that consolidates the provider-selection
   logic behind a single ah-fs-snapshots facade, with capability
   detection driven from a single registration table."
```

The goal text intentionally cites the spec path (so the discovery
pass treats it as in-scope) and names the consuming crate
(`ah-fs-snapshots`), so the structural and technical reviewers can
ground their findings on real files.

## 3. Expected outputs

| Artefact       | Path                                                                              | Notes                                                               |
| -------------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| Milestone file | `specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org`                  | Inferred from the goal text (kebab-cased per the IP-M3 rule).       |
| Iteration log  | `specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org.iteration-log.md` | Written incrementally by IP-M10; persists the phase transcript.     |
| Exit code      | `0` (clean) or `2` (cap / repeated-finding / known issues)                        | Per the table in `specs/Public/Iterative-Planning.md` "Exit codes". |

A failed live run with exit code `3` (sub-agent dispatch failure)
indicates a provider credential or network problem; rerun after
fixing the underlying issue rather than treating it as a milestone
regression.

## 4. Acceptance criteria

The live run is considered to pass IP-M13 when **all** of the
following hold:

1. **`ah lint` passes** against the produced milestone file with zero
   violations:

   ```bash
   ah lint specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org
   ```

2. **`ah plan` exit code is 0** on a clean convergence, or `2` only
   when the surfaced unresolved findings are documented in the file's
   "Known issues" section and reviewed by the human engineer as
   tolerable. Exit code `3` is a hard failure.

3. **Manual review** by a human engineer confirms:
   - The milestone shape (each `** ID:` heading has a properties
     drawer, deliverables list, verification list) matches
     `ah-lib/specs/Milestones-Files.md`.
   - Cited symbols, file paths, and line numbers are real (the
     technical reviewer's grounding contract held).
   - The decomposition is actionable — a downstream agent could pick
     up an individual milestone and execute it without rewriting the
     scope.

4. **Iteration log review**: the recorded phase transitions match the
   spec's expected phase set (Discovery, Draft, Review N, Fix N,
   Final Review, Report) and the per-iteration verdict trajectory is
   monotone (no oscillation that escaped the repeated-finding stop
   condition).

5. **Round-trip stub**: re-invoking `ah plan` against the same output
   path with the iteration log already on disk reports the v1 stub
   message (`iteration log exists at <path>, resume not yet
supported`) and exits non-zero before any provider lookup. This
   matches the IP-M10 stub behaviour the spec mandates for v1.

## 5. Credential requirements

The live procedure depends on:

- **LLM provider credentials** for the outer agent and the two
  reviewers. Any of the chat services or local agents the
  `provider_discovery` module supports will do; the spec does not
  pin a specific provider.
  - Configure via `ah browser-profiles login` (for browser-backed
    services) or via the credentials manager (`ah credentials add`)
    for direct API access.
- **A running REST server** (`ah daemon` or equivalent) so the CLI
  can POST `/api/v1/tasks` with the `iterativePlanning` bundle. The
  daemon discovery flow is in place; no manual wiring is needed
  beyond having the daemon running on the default port.
- **The Loop Driver attached** (`@agent-harbor/loop-driver` package,
  shipped under `packages/loop-driver/`). The driver subscribes to
  the task event stream and routes `iterativePlanning` sub-session
  POSTs to the IP-M6 dispatcher.
- **A clean working tree** on the branch the run is being performed
  against, so the discovery pass has a stable view of the
  repository.

## 6. Reproducible procedure

The following steps assume the engineer has the credentials,
daemon, and loop-driver set up per section 5.

1. **Switch to a fresh branch** off `main`:

   ```bash
   git switch -c ip-m13-live-validation
   ```

2. **Confirm the target file does not yet exist** (so the live run
   produces the file from scratch — exercising the same code path the
   offline-smoke test covered):

   ```bash
   test ! -e specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org
   ```

3. **Start the daemon** in another terminal (or rely on
   `ah --auto-daemonize` per the Auto-Daemonization status):

   ```bash
   ah daemon start
   ```

4. **Run `ah plan`** with the command from section 2. Tail the
   iteration log in another shell to watch progress:

   ```bash
   tail -f specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org.iteration-log.md
   ```

5. **On completion**, verify the exit code and read the final phase
   entry. The iteration log's last entry should be a `## Report`
   block summarizing the session.

6. **Run `ah lint`** against the produced file (acceptance criterion 1).

7. **Spot-check three citations** in the produced file (acceptance
   criterion 3): pick any three `file:line` references the technical
   reviewer cited and confirm the symbols are present at the cited
   locations.

8. **Re-invoke `ah plan`** against the same output path to exercise
   the v1 round-trip stub (acceptance criterion 5).

9. **Capture the result** on the branch: commit the milestone file,
   the iteration log, and any related changes. Open a PR titled
   `IP-M13: live validation — CLI-FS-Snapshot-Provider-Selection`.

## 7. Offline coverage

The offline-smoke harness in this repository covers the same
verification surface as IP-M13 without LLM credentials:

- `packages/loop-driver/tests/ip-m13-integration.test.ts` —
  exercises the dispatcher (IP-M6), orchestrator (IP-M8), iteration
  log (IP-M10), and known-issues writer against a fixture goal with
  canned reviewer reports.
- `crates/ah-cli/tests/ip_m13_plan_dry_run.rs` — verifies the CLI
  surface: `ah plan --iteration=auto --dry-run` parses, infers a
  kebab-cased path under the configured `--directory`, exits with
  code 0, and reports the parsed `IterationMode`.

These tests are the **substitute** for the live run while
credentials are unavailable. They cover:

- Path inference (IP-M3 kebab-case rule) — full coverage.
- Iteration-mode parsing — full coverage.
- Orchestrator stop conditions (clean / cap / repeated-finding) —
  full coverage with canned `IterationFindings`.
- Iteration log atomic writes and the v1 round-trip stub
  (`detectExistingIterationLog`) — full coverage.
- Known-issues writer — covered via the iteration-log integration
  test.

They do **not** cover (and live verification is required for):

- The LLM-backed sub-agent quality bar — whether the structural and
  technical reviewers actually produce useful findings against a real
  repository. The offline harness substitutes canned findings.
- The `ah lint` round-trip on a real milestone file. The offline
  harness checks an org-mode regex shape only; the lint binary is
  separate and may reject files the regex accepts.
- End-to-end token-budget behaviour. The IP-M9 budget logic runs
  against real LLM token counts during the live run; offline runs
  have no token cost at all.

## 8. References

- `specs/Public/Iterative-Planning.milestones.org` — milestone IP-M13.
- `specs/Public/Iterative-Planning.md` — CLI/REST surface.
- `ah-lib/guides/Iterative-Planning-Pattern.md` — design rationale.
- `ah-lib/specs/Milestones-Files.md` — format the produced file
  conforms to.
- `packages/loop-driver/tests/ip-m13-integration.test.ts` —
  offline-smoke harness for the loop-driver composition.
- `crates/ah-cli/tests/ip_m13_plan_dry_run.rs` — offline-smoke
  harness for the CLI integration.
