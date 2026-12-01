<!-- cspell:disable -->

# Gap fix 3: report

No spec was edited. Everything landed by fast-forward push to metacraft-pm `latest`. It holds the issues and milestones for back-office, CI infrastructure and the metacraft-dev-guidelines policies, as earlier records show. No product repository was changed, so nothing went through a landing queue. The fresh clones in this directory have no installed git hooks, so no commit needed or used `--no-verify`. I ran `markdownlint-cli2` and `typos` on each new file by hand: both were clean, apart from five markdownlint errors already in other issue files. No online review. No attribution trailers.

## 1. metacraft-pm `81f6abb` (r6mc F3)

I recorded two issues, both in metacraft-pm commit **`fc46780`**:

- `issues/2026-11-29-back-office-a-replayed-erasure-request-is-recreated-without-its-scope-so-what-it-retained-must-be-destroyed-before-readiness-passes.md`
  - Status: `open`, measured on the pinned PostgreSQL 18.3.
  - The journal entry does not carry the request's `scope`. When the restore predates the request, replay recreates it with `scope = '{}'`.
  - `verify_and_advance_erasure_watermark` then requires that payload fragments retained under obligation be gone: "entry 1: 1 payload fragment(s) … are readable again". Against a restore that kept the request, the same entry verifies.
  - `journal_entry_fields()` also refuses a `scope` field, so the entry cannot carry it today.
  - The legal-hold carve-out is lost the same way. That part was inferred from the code, not run.
- `issues/2026-11-29-back-office-privacys-erasure-journal-entry-schema-lists-fields-the-journal-refuses.md`
  - Status: `open`. This is the schema divergence, and it is real but narrower than the report said.
  - privacy.md's entry lists `subject_lookup_hmac` and `index_key_version`. The code refuses both (measured), and privacy.md's own retention table forbids keeping that pseudonym for ever.
  - The `suppressed_identifiers` element shape also differs.
  - The report was wrong that the spec lacks `journal_epoch` and `destroyed_shred_handles`: privacy.md adds both in its later "The Erasure Journal" section.

The report's third remainder item was "no test over an epoch-wrapped key". There is one. `db/harness/erasure-custody.sh` restores `bo1` from before the request, replays, and asserts "the replay took the resurrected wrap with it". This is noted in the first issue's Evidence section.

I could not read the r6mc report or its `ledger-waiting.json` on this host: no `F3-remainder` exists in any ledger under `~/spec-review-filing`. I worked from the quotes in `gap-audit-5.md`.

## 2. metacraft-pm `e3771d2`, STP4 (r6mdg 9)

I corrected the milestone in `milestones/Single-Tool-Pins.milestones.org` STP4, metacraft-pm commit **`155129c`**.

- **Why the old check fails:** the last four pins all carry `version` 0.2.38 (`c018221c`, `e6c41d0a`, `54c7afea`, `89a3b0f5`). `report-installed-repro.sh` confirms that `repro --version` carries no commit.
- **Host check:** the deliverable now compares commits. The `repro` on a host's `PATH` must resolve to the `bin/repro` of the pin's own output path, `nix eval --raw "<flakeRef>#packages.<system>.<attrs.repro>.outPath"`. devops-modules builds the fleet's `repro` from `getFlake pins.reprobuild.flakeRef`, so the two are the same store path.
- **It tells same-version pins apart:** `89a3b0f5` gives `/nix/store/a8pjisml…-reprobuild-0.2.38` and `54c7afea` gives `/nix/store/gq3f9x6g…-reprobuild-0.2.38` (measured).
- **CI check:** `setup-dev-env`'s `repro-commit` must equal the pin's `rev`, with `repro-origin` `pin`.
- **Test:** renamed to `stp4_fleet_runs_the_pinned_commit`.
- **New deliverable:** STP4 now also owns removing the dated "checked 2026-11-28" fleet-status paragraph from ci-shared-dev-env § 3.3 once the check passes (the audit's amendment-5 note). That edit is for whoever may change the policy.

## 3. metacraft-github-actions / metacraft-dev-guidelines `f4d481f` (r6mdg 4)

The gap is real. I recorded one issue: `issues/2026-11-29-the-ci-policies-name-clone-siblings-the-one-sibling-cloner-while-setup-dev-envs-repro-lock-strategy-provisions-siblings-without-it.md`, metacraft-pm commit **`222813d`**.

- **Status:** `open (awaiting decision)`. It has a Decision needed section:
  - A: the policies document the second mechanism (proposed).
  - B: retire `repro-lock` from setup-dev-env.
- **The code:** at metacraft-github-actions `agents` = `dev` = `dd913dd`, `sibling-strategy: repro-lock` skips the "Clone cross-repo siblings from the workspace lock" step and provisions through `repro develop` (`provision-siblings-from-lock.sh`). `clone-siblings` runs only for leftovers.
- **The `siblings:` input:** on that path it is reconciled against the lock, so § 3.2's "replaces that list … not merged" does not hold.
- **Measured:** `decide-sibling-strategy.sh` picks `repro-lock` when forced, for isonim-tui and codetracer-trace-format.
- **In use:** the path is forced on isonim-tui `agents`, codetracer-trace-format `agents` and `dev`, and codetracer `dev`.
- **Search:** I found no earlier record, open or resolved, of the policies omitting this path.
