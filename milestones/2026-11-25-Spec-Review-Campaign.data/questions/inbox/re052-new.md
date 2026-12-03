<!-- cspell:ignore superadmin -->

# New questions (reconcile re052)

These decisions were raised by confirmation batches d076–d079. No entry in `questions/index.tsv` covers any of them: the
index has no `questions/inbox/d076`–`d079` drop, and a keyword search of every `Q-NNN.md` found no question asking the
same decision. Each finding marked `awaiting-decision` in `resolutions.json` points here as `new:<n>`. The quotes come
from `reports/<batch>/report.md`, or from that batch's `checks.json` where the report is quoted only in part.

## new:1 — How is a Linux portable tarball authenticated? (agent-harbor, d076 F24)

Spec commit `181e4e6e8` now gives the APK and Arch channels their signed object and key. The portable `latest`
tarball still has no authenticated digest, and the operator has to choose how a user verifies it.

- **Options:** (a) a `SHA256SUMS` per release, with a detached signature by the release GPG key (recommended);
  (b) leave the tarball verified only by HTTPS.
- **Report:** "**Q1 (F24):** how does a user authenticate a Linux portable tarball? Recommended: a `SHA256SUMS` per
  release with a detached signature by the release GPG key." Gap table: "Portable-tarball digest: **Q1**."
- **Related but not the same:** Q-817 (how installed clients learn a new package-signing key).

## new:2 — Should `time-to-answer` accept `auto`? (agent-harbor, d076 F1)

FM6 plans to send a draft at once when the specs have settled it. The spec allows only a duration or `off` for
`time-to-answer`, so the operator has to choose which of the two governs.

- **Options:** (a) add `auto` to the spec (recommended); (b) keep duration or `off`, and drop the immediate send from
  FM6.
- **Report:** "**Q2 (F1):** should `time-to-answer` take `auto`, so a draft settled by the specs is sent at once (as
  FM6 plans), although the spec allows only a duration or `off`? Recommended: yes, add `auto` to the spec." Gap table
  (`568270a15`): "The `auto` value of `time-to-answer` is **Q2**."

## new:3 — Does licence verification check the start of a key's validity window? (metacraft-dev-guidelines, d077 F18)

The keyring's entry model says verification checks `valid_from`, but the serialized four-field grammar cannot carry
it, and the Rust and Nim consumers already disagree. The operator has to choose whether the window start is checked.

- **Options:** (a) no: drop `valid_from` from the entry model, keep the four-field grammar, and have `bake.nim` learn
  it (recommended); (b) yes: extend the grammar so it carries `valid_from`.
- **Report:** "**F18**: does licence verification check the start of a key's window? I recommend no: drop
  `valid_from` from the entry model, so the four-field grammar stands and `bake.nim` learns it."
- **Record:** metacraft-pm `issues/2026-11-30-the-licence-keyring-file-cannot-carry-the-valid-from-its-entry-model-says-verification-checks.md`
  (`ceb147b`), open (awaiting decision).

## new:4 — Who renews host-service certificates signed by the development root? (metacraft-dev-guidelines, d077 F19)

These leaves expire every 90 days, and only a superadmin can mint new ones. The policy's only answer to expiry is a
failing health check, so the operator has to name who renews them before they expire.

- **Options:** (a) an agent-run renewal job holding a key limited to the host names already in infra's inventory
  (recommended); (b) a superadmin renews them manually on a schedule.
- **Report:** "**F19**: who renews host-service certificates signed by the development root every 90 days? I
  recommend an agent-run renewal job holding a key limited to the host names already in infra's inventory."
- **Record:** metacraft-pm `issues/2026-11-30-host-service-certificates-from-the-development-root-expire-every-90-days-with-only-a-superadmin-able-to-renew-them.md`
  (`b30b34f`), open (awaiting decision).

## new:5 — Which toolchain builds the shipping Linux x64 launcher? (codetracer-pm, d078 #9)

`Launcher-Native-Install-Verification.md` pins the Debian image by digest but installs from an unpinned apt
universe, while launcher `agents` `9efd352` builds with the Nix toolchain. The operator has to choose the one immutable
input that is both gated and shipped.

- **Options:** (a) the digest-pinned Debian container plus an apt snapshot (recommended; the wording is drafted);
  (b) the Nix toolchain on launcher `agents` `9efd352`.
- **Report:** "**Q1 (#9):** which toolchain builds the shipping Linux x64 launcher: the digest-pinned Debian container
  (with an apt snapshot), or the Nix toolchain on launcher `agents` `9efd352`? I recommend the Debian container plus a
  snapshot; the wording is drafted."

## new:6 — Does x86_64-darwin gate the Marketing promotion while no runner exists for it? (codetracer-pm, d078 #18)

`Marketing-Complete-Original-Build-Test-Graph.md` says unreachable platforms' "required CI results still gate merge".
Its CI section defines no x86_64-darwin result, so the operator has to set that platform's status.

- **Options:** (a) waive it, disclosed as untested (recommended; the wording is drafted); (b) gate on it, as an open
  acceptance item with a named owner; (c) withdraw the platform.
- **Report:** "**Q2 (#18):** does x86_64-darwin gate the Marketing promotion while the fleet has no runner for it?
  Options: waive with disclosure, gate, or withdraw the platform. I recommend waiving with disclosure; the wording is
  drafted."

## new:7 — Narrow CI App tokens to one repository, and pin secret-receiving actions to a commit SHA? (codetracer-pm, d078 #20 and #21)

The org App token used for private fixture checkouts reads every metacraft-labs repository, and
`actions/create-github-app-token@v1` is referenced by a mutable tag. The operator has to decide whether
`Cross-Repo-CI-Integration.md` should require repository-narrowed tokens and SHA-pinned secret-receiving actions.

- **Options:** (a) both rules, in `Cross-Repo-CI-Integration.md` (recommended; the wording is drafted); (b) only one
  of them; (c) keep today's convention (owner-wide `contents:read`, actions at `@v1`/`@dev`).
- **Report:** "**Q3 (#20, #21):** should org CI App tokens be narrowed to the repository they read, and should actions
  that receive secrets be pinned to a commit SHA? I recommend both, in `Cross-Repo-CI-Integration.md`; the wording is
  drafted."
- **Related but not the same:** Q-961 (applied) decided that reusable _lane workflows_ keep `@dev` and record the
  resolved commit. It does not decide SHA-pinning of third-party actions that receive secrets, or token scope.

## new:8 — May the Windows ARM64 production leg accept AMD64 Bash under x64 emulation? (codetracer-pm, d078 #25)

The production ARM64 leg requires "genuine native tool images". The only PortableGit ARM asset identified ships AMD64
Bash, and the spec never says whether emulated Bash counts. The operator has to choose.

- **Options:** (a) accept it as a named compatibility profile, with a probe of the emulation prerequisite before any
  fixture runs (recommended; the wording is drafted); (b) require a native ARM64 Bash source.
- **Report:** "**Q4 (#25):** does the Windows ARM64 production leg accept AMD64 Bash under x64 emulation, as a named
  profile? I recommend the named profile with a pre-fixture probe; the wording is drafted."

## new:9 — Where does the root workspace repository's trust anchor come from? (reprobuild-pm, d079 F01)

Spec commit `f9704f95` now covers verification of refreshes and of each manifest layer. Nothing authenticates the root
repository that holds `[verify]` (the open owner problem of Workspace-Settings-Files §7), so the operator has to choose
its source.

- **Options:** (a) `init --trust <fingerprint>`, or an HL-1 user or system layer, with rotation signed by the set
  pinned before it (recommended); (b) leave the root unauthenticated and disclose it.
- **Report:** "**Q1 (F01).** Where does the root workspace repository's trust anchor come from? Recommended:
  `init --trust <fingerprint>` or an HL-1 user or system layer, with rotation signed by the previously pinned set."
  Gap table: "WTA-M2; root anchor is Q1".

## new:10 — Should a freshly cloned `.envrc` be auto-trusted? (reprobuild-pm, d079 F02)

Spec commit `72bd0842` stops a changed `.envrc` from being re-trusted after a pull. Whether a fresh clone's `.envrc`
is trusted at all is left to the operator.

- **Options:** (a) only for URL prefixes on a user-level allow-list (recommended); (b) never: every fresh clone needs
  an explicit `repro allow`; (c) always, as today.
- **Report:** "**Q2 (F02).** Should a freshly cloned `.envrc` be auto-trusted? Recommended: only for URL prefixes on
  a user-level allow-list." Gap table: "WTA-M3; fresh-clone policy is Q2".

## new:11 — Is the host Reprobuild executor part of the bootstrap's trusted base? (reprobuild-pm, d079 F07)

ReproOS.md presents hex0-seed as the only trusted root, yet the bootstrap runs only through a host Reprobuild
executable that no published trusted base accounts for. The operator has to choose how the spec treats it.

- **Options:** (a) account for it in the trusted base now, and name diverse execution as the way to remove it
  (recommended); (b) bootstrap the executor itself from the seed; (c) leave it out of the trusted base.
- **Report:** "**Q3 (F07).** Is the host Reprobuild executor part of the bootstrap's trusted base? Recommended:
  account for it now, and name diverse execution as the way to remove it." Outcome table: "F07 | … | **Q3** (no
  edit)".
