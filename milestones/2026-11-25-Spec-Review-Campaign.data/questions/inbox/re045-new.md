<!-- cspell:ignore Cardano -->

# New questions (confirm-re045)

Findings that hold, whose report says the design needs its owner's decision, and that no question in
`questions/index.tsv` covers. Each is referenced from `resolutions.json` as `new:<n>`.

## new:1 — Cardano/Fuel hook install interrupted after the dispatcher moved (d044 F2)

- Project: codetracer-pm (+ reprobuild-pm, which owns the reconciler). Documents:
  `spec/Testing/Cardano-Fuel-Canonical-Prek-Execution.md` item 4; `EVM-Canonical-Managed-Hook-Factory-Transition.md`.
- Question: when `just install-hooks` is killed after the dispatcher has moved to legacy and before reconciliation,
  what does the next commit, push or installer run do? Which interrupted states are resumable, and who owns that state set?
- Options:
  1. The installer recognises the one interrupted state it can produce (known dispatcher in legacy, no
     `pre-commit.repro-local`) and completes the reconciliation on the next run; every other state refuses by name
     (the report's proposal).
  2. Journal the transition before the first write and define resumable versus refuse-for-operator states in the
     reprobuild reconciler (the reviewer's fix).
  3. Keep fail-closed refusal only (today's EVM behaviour), and record that there is no resumable path.
- Report (`reports/d044/ledger-waiting.json`, F2): "Proposed amendment to Cardano-Fuel-Canonical-Prek-Execution.md item 4:
  the installer recognises the one interrupted state it can produce (known dispatcher in legacy, no
  pre-commit.repro-local) and completes the reconciliation on the next `just install-hooks`; every other state refuses
  by name. Not made: the reconciler is reprobuild's and the resumable state set needs its owner."

## new:2 — Fuel variable-identity map binds no source digest (d044 F15)

- Project: codetracer-pm. Document: `spec/Testing/Fuel-Pinned-Variable-Identity-Producer.md`.
- Question: a name-only change leaves the bytecode identical, so either map is admitted for the build. Should map v1
  also bind the SHA-256 of each source file it names, and which source set should it cover?
- Options:
  1. Map v1 binds the SHA-256 of each source the map names, checked against the recorded sources before use
     (the report's proposal).
  2. Keep the bytecode-hash plus constructor binding and record the stale-map case as a known limit.
- Report (`reports/d044/ledger-waiting.json`, F15): "Proposed amendment to Fuel-Pinned-Variable-Identity-Producer.md:
  v1 also binds the SHA-256 of each source file the map names, checked against the recorded sources before use. Not
  made: low severity and the source set the map should cover needs the Fuel owner."

## new:3 — `ct-print --json` cannot tell decoded-empty from undecodable values (d044 F19, residual)

- Project: codetracer-pm (contract owned in codetracer-trace-format-nim). Document: `spec/Testing/Known-Test-Failures.md`
  (`assign` records); the stale framing part was fixed in `0b3486b3`.
- Question: `ct-print --json` prints `[]` for a step whose values failed to decode, with only a stderr warning. Should
  the public JSON contract mark the failure, and how?
- Options:
  1. The JSON step carries a `valuesError` field, absent when values decoded; the stderr warning stays (the report's proposal).
  2. Exit non-zero (or fail the step) on an undecodable value in `--json` mode.
  3. Keep the shape and document that `[]` can mean undecodable.
- Report (`reports/d044/ledger-waiting.json`, F19): "Proposed amendment: the JSON step carries a `valuesError` field
  (absent when values decoded) so a machine reader can tell decoded-empty from undecodable; stderr warning stays. Not
  made: the JSON shape is a public CLI contract in codetracer-trace-format-nim and needs its owner."
