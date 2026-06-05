# IP-M13 Live-Validation Procedure

This document is the **live-run companion** to milestone IP-M13 in
`specs/Public/Iterative-Planning.milestones.org`. It describes a
reproducible end-to-end run of `ah plan --iterations=auto` against a
real goal in the agent-harbor repository, so a future engineer can
execute it once LLM provider credentials are available.

Architecture note (2026-06-05): the iterative-planning feature is a
*prompt generator* driving a single agent invocation — the agent runs
once with the substituted outer-agent prompt and orchestrates the
Discovery → Draft → Review → Fix → FinalReview → Report flow itself
using its built-in tools (Read, Edit, Write, Bash, Task). There is no
TypeScript-side dispatcher, orchestrator loop, or iteration-log
writer; the agent decides when to stop iterating.

The offline-smoke harness in `crates/ah-cli/tests/ip_m13_plan_dry_run.rs`
covers the CLI surface (flag parsing, path inference, dry-run
short-circuit); the purpose of this document is to (a) record the gap
between offline and live verification, (b) name a concrete test goal,
and (c) lay out the exact commands the live procedure runs.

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
  files. The discovery pass should fit comfortably in one agent
  context.
- The scope is intentionally bounded so the agent has a real chance of
  judging the milestone file clean within a handful of internal review
  rounds.

**Alternate goals** (if the selected goal proves to be too small or
already-done by the time live verification runs):

- `specs/Public/Agent-Anti-Halting.md` — substantially larger
  (2,735 lines) but well-scoped. A good "stress test" goal once the
  primary path is green.
- `specs/Public/Existing-VM-Fleet-Setup.md` — focused on a single
  subsystem, similar size to the primary goal.

## 2. Command

```bash
ah plan --iterations=auto \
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
(`ah-fs-snapshots`), so the agent's structural and technical review
rounds can ground their findings on real files.

## 3. Expected outputs

| Artefact       | Path                                                                              | Notes                                                                                |
| -------------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Milestone file | `specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org`                  | Inferred from the goal text (kebab-cased per the IP-M3 rule).                        |
| Exit code      | `0` when the agent reports a clean milestone file                                 | A non-zero exit indicates the agent itself failed (provider error, abort, or crash). |

If the agent decides to record outstanding concerns it does so in the
produced milestone file's `Known issues` section; that decision lives
inside the prompt instructions, not the CLI.

## 4. Acceptance criteria

The live run is considered to pass IP-M13 when **all** of the
following hold:

1. **`ah lint` passes** against the produced milestone file with zero
   violations:

   ```bash
   ah lint specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org
   ```

2. **`ah plan` exit code is 0**. A non-zero exit indicates the agent
   crashed mid-session; rerun after fixing the underlying issue.

3. **Manual review** by a human engineer confirms:
   - The milestone shape (each `** ID:` heading has a properties
     drawer, deliverables list, verification list) matches
     `ah-lib/specs/Milestones-Files.md`.
   - Cited symbols, file paths, and line numbers are real (the
     agent's grounding contract held).
   - The decomposition is actionable — a downstream agent could pick
     up an individual milestone and execute it without rewriting the
     scope.

## 5. Credential requirements

The live procedure depends on:

- **LLM provider credentials** for the planning agent. Any of the
  chat services or local agents the `provider_discovery` module
  supports will do; the spec does not pin a specific provider.
  - Configure via `ah browser-profiles login` (for browser-backed
    services) or via the credentials manager (`ah credentials add`)
    for direct API access.
- **A running REST server** (`ah daemon` or equivalent) so the CLI
  can POST `/api/v1/tasks` with the substituted outer-agent prompt.
- **A clean working tree** on the branch the run is being performed
  against, so the agent's discovery pass has a stable view of the
  repository.

## 6. Reproducible procedure

The following steps assume the engineer has the credentials and
daemon set up per section 5.

1. **Switch to a fresh branch** off `main`:

   ```bash
   git switch -c ip-m13-live-validation
   ```

2. **Confirm the target file does not yet exist** (so the live run
   produces the file from scratch):

   ```bash
   test ! -e specs/Public/CLI-FS-Snapshot-Provider-Selection.milestones.org
   ```

3. **Start the daemon** in another terminal (or rely on
   `ah --auto-daemonize` per the Auto-Daemonization status):

   ```bash
   ah daemon start
   ```

4. **Run `ah plan`** with the command from section 2. The agent
   streams its progress through the standard task event stream.

5. **On completion**, verify the exit code and confirm the milestone
   file appears at the expected path.

6. **Run `ah lint`** against the produced file (acceptance criterion 1).

7. **Spot-check three citations** in the produced file (acceptance
   criterion 3): pick any three `file:line` references the agent
   cited and confirm the symbols are present at the cited
   locations.

8. **Capture the result** on the branch: commit the milestone file
   and any related changes. Open a PR titled
   `IP-M13: live validation — CLI-FS-Snapshot-Provider-Selection`.

## 7. Offline coverage

The offline-smoke harness in this repository covers the CLI surface
of IP-M13 without LLM credentials:

- `crates/ah-cli/tests/ip_m13_plan_dry_run.rs` — verifies the CLI
  surface: `ah plan --iterations=auto --dry-run` parses, infers a
  kebab-cased path under the configured `--directory`, exits with
  code 0, and reports the parsed `IterationMode`.

This test is the **substitute** for the live run while credentials
are unavailable. It covers:

- Path inference (IP-M3 kebab-case rule) — full coverage.
- Iterations-flag parsing — full coverage.

It does **not** cover (and live verification is required for):

- The LLM-backed planning quality bar — whether the agent actually
  produces a useful, well-grounded milestone file.
- The `ah lint` round-trip on a real milestone file. The offline
  harness does not invoke `ah lint` at all.

## 8. References

- `specs/Public/Iterative-Planning.milestones.org` — milestone IP-M13.
- `specs/Public/Iterative-Planning.md` — CLI/REST surface.
- `ah-lib/guides/Iterative-Planning-Pattern.md` — design rationale.
- `ah-lib/specs/Milestones-Files.md` — format the produced file
  conforms to.
- `crates/ah-cli/tests/ip_m13_plan_dry_run.rs` — offline-smoke
  harness for the CLI integration.
