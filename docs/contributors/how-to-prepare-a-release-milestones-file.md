# How to Prepare a Release Milestones File

Each Agent Harbor release has its own milestones file. The file tracks what
must be true before that release is tagged. This guide holds the steps every
release repeats, so a release file lists only two things: its **dependencies**
(other plans' milestones that must land first) and its **deviations** (where
this release departs from this guide).

**Audience:** release engineers and the agents that drive a release.

The release workflow itself (secrets, jobs, troubleshooting, post-release
checks) is described in the [Release Checklist](../Release-Checklist.md). This
guide does not repeat it. Where the checklist and
`.github/workflows/release.yml` disagree, the workflow is right. See
[Known gaps in the checklist](#known-gaps-in-the-checklist).

## 1. Choose the version and the release ref

1. Read the current version with `just show-version`. That is
   `scripts/bump-version.sh --show`, which reads `[workspace.package] version`
   in `Cargo.toml` on the branch you will release from.
2. Choose the bump. `scripts/bump-version.sh` supports `patch`, `minor`,
   `major` and `--set X.Y.Z`, and nothing chooses one for you. The rule is
   the one the `Justfile` comments on its three recipes state:
   - `just bump-patch` is for "bug fixes, security patches, documentation
     updates";
   - `just bump-minor` is for "new features, backward-compatible
     enhancements";
   - `just bump-major` is for "breaking changes, major API redesigns".

   Decide by the most significant change the release ships, not by habit.
   A release that ships a new user-facing capability is a minor bump even
   when it also carries fixes. The 17 bumps from 0.6.0 to 0.6.17 were all
   patch bumps (`git log --grep='Bump version'`). The release after v0.6.17
   is 0.7.0, a minor bump, because it ships `ah` on Windows as a new feature
   (operator decision of 2026-11-23, Zahary Karadjov). Record the choice and
   its reason in the release file's `* Introduction`.

3. Check that the tag does not exist yet: `git tag --sort=-v:refname | head`.
   `scripts/create-version-tag.sh` refuses to create an existing tag.
4. Read `release-refs.toml` for the branches a release may come from. The
   release workflows build with `AH_BUILD_CHANNEL=release` only when the
   commit is an ancestor of one of those branches
   (`scripts/check-release-ref-ancestry.sh`;
   [Local-State-Channels.md § Release refs](../../specs/Local-State-Channels.md#release-refs)).
   Until the interim list is reduced, releases come from `agents`.

Source: `scripts/bump-version.sh`, `scripts/create-version-tag.sh`, `Justfile`
(release version management), `release-refs.toml`.

## 2. Create the file

- Path: `milestones/YYYY-MM-DD-Version-X.Y.Z-Release.milestones.org`, dated the
  day you create it
  ([Milestones-Files.md § File Naming and Location](../../ah-lib/specs/Milestones-Files.md#file-naming-and-location)).
  The 0.5.0 file (`Version-0.5.0-Release.milestones.org`) uses the legacy
  name without a date.
- Title: `#+TITLE: Version X.Y.Z Release Milestones`. The title must end with
  `Milestones` (schema rule `title.suffix`).
- `* Document` must have `:next_steps:`, `:last_updated:` (`YYYY-MM-DD`) and
  `:current_milestone:`, plus `:executive_summary:`. Add `:status: active`
  while the release is open.
- `* Introduction` must have `:initiative_goals:` and `:related_specs:`. Link
  this guide, [Packaging.md](../../specs/Packaging.md) and the
  [Release Checklist](../Release-Checklist.md) in `:related_specs:`.
- Write no time or effort estimates
  ([Milestones-Files.md § No time/effort estimates](../../ah-lib/specs/Milestones-Files.md#no-timeeffort-estimates-policy)).
- Do not add `* Dependencies`, `* Timeline` or `* Overview` sections. The
  linter rejects them (schema rule `sections.prohibited`).
- Check the file with `ah lint <file>` and `oq validate` before you commit it.

Source: `ah-lib/specs/milestones-file.schema.toml`,
`ah-lib/specs/Milestones-Files.md` § Mandatory Properties and § Allowed
Sections.

## 3. Record the dependencies

Another plan's milestone that must land before the release is an **external
prerequisite**. Don't copy that plan's deliverables into the release file.

1. Put the dependencies in the first milestones of the release file,
   "Dependencies have landed". Group them by area when there are many, with
   one milestone per area.
2. Name each one in `:external_prereqs:`, separated by spaces, as
   `<path relative to milestones/>#<milestone ID>`, for example
   `2026-11-02-Background-Process-Packaging.milestones.org#BPP-M2k` or
   `Browser-Automation/Session-Acquisition.milestones.org#M10`. Name only
   milestones that exist in their plan when you write the line.
3. Link every file named there from `:related_specs:`
   ([Milestones-Files.md § Dependency Validation Rules](../../ah-lib/specs/Milestones-Files.md#dependency-validation-rules),
   rule 3).
4. Give each dependency one deliverable row, saying what the release needs
   from it. Tick the row only when that plan has marked the milestone
   `completed`.
5. When a release blocker has no milestone in any plan yet, link the open
   issue or the decision that creates it in its own deliverable row, and name
   the plan expected to own it. Move it into `:external_prereqs:` once the
   milestone exists.

Source: `milestones/Version-0.5.0-Release.milestones.org`, where M3's Windows
`ah daemon serve` follow-up was a blocker that no other plan owned.

## 4. Record the deviations

A deviation is anything this release does differently from this guide.
Examples: an extra acceptance check, a channel that is added or retired, an
artifact that is expected or no longer expected, a known defect accepted for
this release, or a dry run that also serves as evidence for another plan.

- Write each deviation in a `*** Deviations` subsection of the milestone it
  changes. `Deviations` is an allowed subsection title
  ([Milestones-Files.md § Allowed Sections](../../ah-lib/specs/Milestones-Files.md#allowed-sections)).
- For each deviation, say what changes, cite its source (a spec section, an
  issue, or an operator decision with its date and the person who made it),
  and say which check proves it.
- A step that two releases in a row deviate in the same way belongs in this
  guide. Change the guide rather than keep repeating the deviation.

## 5. Use the standard milestone sequence

Every release file uses these milestones, in this order. IDs are prefixed
`REL-`. Add a fix milestone between 2 and 3 for each new release blocker.

1. **Dependencies have landed** (one or more milestones, step 3).
2. **Release blockers.** Each one names a release job that fails and the
   check in that job that must pass. In 0.5.0 these were: M1, the compile
   errors; M2, the macOS `ah webui` crash; and M3, the Windows compile. A
   follow-up that does not block this release goes to the plan that owns it,
   or to an issue, and is not tracked here. 0.5.0 M3 kept the two apart: the
   Windows sudo-broker follow-up was "not a 0.5.0 blocker", and Windows
   `ah daemon serve` "IS a 0.5.0 blocker".
3. **Version bump.** Run `just bump-<patch|minor|major>` or `just set-version`
   (`scripts/bump-version.sh`), as step 1 chose. The bump also refreshes both
   Cargo locks and regenerates `public-repo/api/openapi.json`. First commit
   the platform lock inside the `platform` submodule, then commit the bump;
   the script prints that order. Check the open issues about bumps before you
   commit:
   - [the platform-pin order](../../issues/2026-11-12-a-release-bump-that-moves-the-platform-pin-has-no-documented-order-that-passes-the-hooks-and-just-repin-webui-deps.org);
   - [the macOS `Info.plist` files](../../issues/2026-11-12-bump-version-sh-rewrites-the-macos-info-plists-that-release-bumps-leave-out.org).

   Record in the release file what you did about each one.

4. **All-green release dry run (acceptance gate).** Dispatch `release.yml`
   with `dry_run=true` on the release ref. Every job that is not skipped must
   be green, including the Verify jobs and the WebUI-serve checks on Linux,
   macOS and Windows. Exercise the Homebrew tap staging and the package
   repository jobs, or defer each with a stated reason. In each Verification
   entry, record the run ID, the commit it ran on, and the result of each
   job. Source: 0.5.0 M4
   deliverables 1 and 2, and the Release Checklist § "Dry-Run Mode".
5. **Tag and publish.** Only after the all-green dry run, run
   `just create-version-tag` on the commit that run passed on, and push the
   tag. The tag names that commit and no other: a release ref that has moved
   since the run needs a new all-green dry run before it is tagged (0.5.0 M4
   deliverable 3; the
   Release Checklist § "Creating a Release"). The release is not done until
   `public-channels-gate` passes
   ([Packaging.md § Release gate and daily check](../../specs/Packaging.md#release-gate-and-daily-check);
   PKG-AREQ3). Then do the Release Checklist § "Post-Release Verification"
   for every channel this release publishes. If it fails, follow the
   checklist's "Rollback Procedure".

   v0.5.0 is the counter-example: its tag was cut without an all-green dry
   run, its release run (35000528407) failed four jobs, and its GitHub
   release was assembled by hand with six assets and no macOS or Windows
   installer. That is why its M4 is still open.

## 6. Record evidence

- Each Verification entry is a command or a release-workflow job. While it has
  not run, its `status` is `pending`. Once it has run, record the run ID and
  the date in it. Source: 0.5.0 M0 to M3, which cite the dry runs on
  `d44f559e1`, 28601034116 and 28739810351.
- A local check that runs on a platform CI does not cover is evidence only
  for that host. Say so in the entry; 0.5.0 M3's local MSVC build did.
- Keep `:next_steps:` and `:executive_summary:` current every session
  ([Milestones-Files.md § Session Update Pattern](../../ah-lib/specs/Milestones-Files.md#session-update-pattern)).

## 7. Close the file

- Close each milestone with `ah milestone complete <file> <ID>`, never by
  editing `:status:` by hand
  ([Milestones-Files.md § Closing a Milestone](../../ah-lib/specs/Milestones-Files.md#closing-a-milestone-ah-milestone-complete)).
- After the release is published and the channel gate has passed, set the
  Document `:status:` to `completed`. Set `:next_steps:` to `None` with the tag
  and the release run ID. The home tree's campaign view treats a plan whose
  Document `:status:` is `completed`, `done` or `retired` as finished
  (`DONE_PLAN_STATUSES` in `crates/ah-areq-ledger/src/initiatives.rs`).
- Rewrite stale text to the current state rather than labelling it
  superseded.

## Known gaps in the checklist

The [Release Checklist](../Release-Checklist.md) disagrees with the release
tooling in these places. Until they are fixed, follow the tooling.

- It says to tag `main`. Releases come from the refs in `release-refs.toml`
  (step 1).
- Its workflow overview and job graph leave out the Windows jobs
  (`build-windows-x64`, `build-windows-arm64`), the Linux arm64 jobs, Homebrew
  staging, `generate-install-script`, `nixpkgs-package-bump` and
  `public-channels-gate`.
- It says nothing about the platform pin, the Cargo lock refresh or
  `just repin-webui-deps` during a bump (see the platform-pin issue in step 5).
