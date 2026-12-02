<!-- cspell:disable -->

# Report: batch x3rbq (reprobuild-specs+runquota)

> Manager-only. It names private repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec change) · STAGE F DONE

## Placement (Stage A)

- All ten findings are about runquota's public docs (`docs/releasing.md`, `docs/ci.md`, `docs/repository-requirements.md`, `docs/book-isonim/content/**`).
- RunQuota's own software and behaviour go to **reprobuild-pm `issues/`** (private). Its `AGENTS.md` table governs `runquota`, and its README deviation register marks `runquota/issues/` as legacy: "file new issues here, not there". Mainline `latest`, direct push.
- The release procedure (F1, F3, F7, F9) is owned by **metacraft-pm** (private): `infrastructure/package-distribution.md` §12 and `infrastructure/gosti-io-mon-runquota-releases.md`, which runquota's `docs/releasing.md` implements. Records go to metacraft-pm `issues/`, mainline `latest`, direct push.
- Nothing was written to the public runquota repository. Admin access was confirmed on all three repositories.
- Full-history clones (`--filter=blob:none`, not shallow) were made in the session scratchpad.
- Searches covered both trackers' open `issues/`, the deletion ledger (`--diff-filter=D --name-only`), and runquota's legacy `issues/` (open and deleted).

## Verdicts (Stage B, two independent checkers, own clones, finding text only)

| ID  | Finding                                                      | Verdict                  | Checked kind / severity | Disposition                                                        |
| --- | ------------------------------------------------------------ | ------------------------ | ----------------------- | ------------------------------------------------------------------ |
| F1  | MSI validation does not exercise installation or the service | holds in part            | gap / medium            | **new record, open** (metacraft-pm)                                |
| F2  | Daemon idle-exits while it owes capacity                     | holds                    | contradiction / medium  | duplicate (reprobuild-pm, restart record path 3)                   |
| F3  | Partial publication across channels, no recovery             | holds in part            | gap / medium            | duplicate (metacraft-pm, io-mon batch record)                      |
| F4  | Launch-to-registration gap; end of process tree              | holds in part            | gap / medium            | duplicate of two reprobuild-pm records                             |
| F5  | Windows static-helper checks run in no CI job                | **does not hold**        | —                       | not filed                                                          |
| F6  | Separate admission passes spend the same headroom            | holds in part, below bar | design / medium         | not filed (approved trade-off RQE-M25)                             |
| F7  | Tag artifacts not bound to the reviewed dry-run bytes        | holds in part, below bar | design / low            | duplicate (metacraft-pm, io-mon batch record); lower reading added |
| F8  | Class-socket compatibility fallback crosses authorization    | **does not hold**        | —                       | not filed                                                          |
| F9  | No trusted Sigstore signing identity specified               | holds, below bar         | gap / low               | not filed; proposed amendment below                                |
| F10 | "Own rows by default" is not an access-control policy        | holds                    | contradiction / high    | duplicate (reprobuild-pm, cross-user read record)                  |

Why the corrected findings were narrowed:

- **F1**: `verify_windows_package.ps1` already asserts one `ServiceInstall` row (demand start, image `runquotad.exe`) and a `ServiceControl` row.
- **F3**: §12.4 already calls a partial publish "a failed release", and a failed upload leaves a draft.
- **F4**: the (pid, start stamp) identity and "starting or running leases MUST be marked `SupervisorLost`" are specified in the Protocol spec.
- **F6**: `daemon.md` states the limit, and `Build-Engine-And-Scheduler.md` records it as the approved RQE-M25 option (b).
- **F7**: the shared spec intends a rebuild, and the tag build passes the full matrix itself.

Why the two findings were rejected:

- **F5**: `docs/ci.md`'s `test` row says "`ci-reprobuild.yml` runs it too". That workflow has Windows x64 and ARM64 legs running `dev-exec just test`. There `static_helper_gate.sh` execs the Windows toolstore authority, and it fails rather than skips.
- **F8**: `ClassesMinor = 12` and `ClassSocketsMinor = 13`. The doc describes a minor-12 daemon accurately. A rolled-back daemon has no enforcement by definition, and the reload rule ("a reload revokes nothing") is stated. What is left is the ambiguous parenthetical "(protocol minor 12)", a wording nit.

Counts:

- Checked: 10.
- Holds: 3 (F2, F9, F10). Holds in part: 5 (F1, F3, F4, F6, F7). Rejected: 2 (F5, F8).
- **Precision: 8/10 = 0.80** if holds-in-part counts as held; 3/10 = 0.30 for "holds as written".
- Cleared the issue bar: 6 (F1, F2, F3, F4, F10, and F7 by the io-mon batch's reading).
- Duplicates: 5 (F2, F3, F4, F7, F10).
- New records filed: 1 (F1). Filed as provisional: 0. F1 was written and committed directly as `open`, because the Stage D search was run before the first commit. Moved to open: 1 (F1).
- Specs changed: 0. Plans filed: 0. Waiting in the ledger: 0 (`ledger-waiting.json` is `[]`; the bound of 10 was never reached).

## Commits (all pushed, each verified with `git ls-remote` equal to the local HEAD)

reprobuild-pm `latest`, tip `379cdc07`. Evidence entries on duplicates:

- `26a42574`: F2 → `issues/2026-11-12-restarting-the-daemon-under-live-builds-over-admits-and-reconnect-is-unspecified.md`
- `806cbea3`: F4 (launch half) → `issues/2026-11-29-a-supervisor-that-dies-between-spawning-its-child-and-leaserunning-releases-the-reservation-under-a-live-child.md`
- `7fbccf18`: F4 (tree half) → `issues/2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-while-the-rest-of-its-process-tree-runs.md`
- `379cdc07`: F10 → `issues/2026-11-12-other-users-executions-are-readable-despite-must-not-be-able-to-read.md`. Adds that the sizing query honours `allUsers` from the request unchecked, and that the book tells operators to grant Users inheritable read by hand.

metacraft-pm `latest`, tip `c1db4bb`:

- `5da23aa`: **new** `issues/2026-11-29-no-release-gate-installs-the-runquota-msi-or-starts-its-service.md` (F1, `open`, gap/medium).
- `6e21195`: F3 evidence → `issues/2026-11-29-after-a-public-github-release-a-failed-package-publisher-run-has-no-recovery-or-abandonment-path.md`.
- `c1db4bb`: F7 evidence (the checker's lower reading) → `issues/2026-11-29-a-tag-release-publishes-rebuilt-bytes-that-nothing-ties-to-the-reviewed-dry-run-artifacts.md`.

markdownlint-cli2 and typos pass on the three metacraft-pm files. The 5 markdownlint errors the run reported are in older, unrelated records. No hooks were installed in either fresh clone, and no `--no-verify` was used. No attribution trailers.

## Confirmation (Stage D)

- **F1 → open.** Searching every release path finds one `msiexec` invocation: `scripts/release/verify-windows.ps1` passes `'/a', $msi, '/qn' …` (administrative extraction). No release script starts or creates a service. The pinned shared workflow, metacraft-github-actions `1ce2a517`, has no `msiexec`, `Start-Service` or `New-Service`. Commands and output are in the record. The expectation is "Not specified. Proposed:". The consequence (a defective install sequence ships) is inferred, and the record says so.
- **F3** has the same kind of evidence: grep over both specs, and runquota's guide printing nothing. It is in the existing record, which stays `provisional (awaiting decision)`; its status was not changed.
- The other duplicates keep their records' status. Each of those needs a running daemon or an owner decision, not a comparison.

## Stage E: no spec edits

F1 is the only record that is open after Stage D, and I am not confident a spec edit is right. The obvious edit is to require an `msiexec /i` install, service start, lease, upgrade and uninstall gate in `gosti-io-mon-runquota-releases.md` §"Payloads and verification". But that section deliberately avoids "granting administrator rights to the shared x64 runner service accounts", so the change is the owner's decision about which runner gets admin rights.

- **Proposed amendment (F1)**: add the installed-service gate to §"Payloads and verification", run in the Windows ARM64 guest that already validates both databases, or in a disposable VM. Assembly depends on it.
- **Gap record**: `issues/2026-11-29-no-release-gate-installs-the-runquota-msi-or-starts-its-service.md` (metacraft-pm `5da23aa`).
- **Duplication noticed (not edited)**: the MSI gate and the publication sequence are written out in full in both the private release spec and the public runquota `docs/releasing.md` (and io-mon's). They can drift, and a public doc may not point at the private one. That is the same open question as reprobuild-pm's 2026-11-17 record on public sources citing private specs. `docs/releasing.md` already links `metacraft-specs/.../gosti-io-mon-runquota-releases.md`, which is a private repository under its pre-rename name.
- **Proposed amendment (F9)**: before any signed release, name in `package-distribution.md` §7.1 the Sigstore certificate identity (release workflow path and ref), the OIDC issuer, and the subject binding (version, source SHA, digests) that verifiers must require. Not filed: signing is off through 0.1.3.
- **Proposed wording fix (F8)**: in `daemon.md` "Who may claim a class", change "older than class sockets (protocol minor 12)" to "older than class sockets (protocol minor 13)", or to "at protocol minor 12". It is a public doc and a one-word change, not an issue; left to the owners.

## What only a live run or an operator decision can settle

- **F1**: whether a real `msiexec /i` of the current MSI starts a working service.
- **F1**: which runner may hold Windows Installer admin rights for that gate.
- **F2, F4**: the restart and idle-exit owner decision, and the supervisor-lost confirmation tests already planned in those records.
- **F3**: decision A, B or C in the io-mon batch's record, which now covers runquota's guide too.
- **F6**: whether to reopen the approved RQE-M25 trade-off.
- **F10**: the host-scope query owner decision. The Windows store-file DACL part has not been attempted.
- **F5**: whether `ci-reprobuild.yml`'s Windows legs are green and are required checks. The checker did not read branch protection or recent runs.

## Notes

- Friction notes are in `friction-notes-x3rbq.md`, 7 entries. They cover the status vocabulary, the owning spec not being named, duplicates that checkers re-derive, partial-clone pickaxes (one failed with exit 119), a parallel batch filing the same release findings, and holds-but-below-bar findings.
- Scratch clones are left in the session scratchpad (`w/`, `c1/`, `c2/`). Nothing was written outside it except this directory's `checks.json`, `ledger-waiting.json`, `friction-notes-x3rbq.md` and `report.md`.
