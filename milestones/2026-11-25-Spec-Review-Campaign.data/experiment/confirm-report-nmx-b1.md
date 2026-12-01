<!-- cspell:disable -->

# Report: nmx-b1 (nixos-modules + reprobuild + reprobuild-specs), cluster vm-harness-and-multi-os-automation

> Manager-only. It names private repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no edit) · STAGE F DONE

## Counts

|                                                                  | n                                   |
| ---------------------------------------------------------------- | ----------------------------------- |
| Findings checked (`file_first`)                                  | 10                                  |
| Held                                                             | 1 (7)                               |
| Held in part                                                     | 6 (2, 3, 4, 5, 9, 10)               |
| Rejected (does not hold)                                         | 3 (1, 6, 8)                         |
| Duplicates                                                       | 0                                   |
| Filed as provisional                                             | 4 (3, 5, 7, 9)                      |
| Moved to open / confirmed (by comparison or measurement)         | 2 (5, 9)                            |
| Specs changed                                                    | 0                                   |
| Plans filed                                                      | 0                                   |
| Waiting in the ledger                                            | 1 (10; not a bound wait, see below) |
| Held in part but below the bar, not filed (proposed corrections) | 2 (2, 4)                            |

Precision: held or held in part over checked = 7/10 = 0.70. Counting only what cleared the bar: 5/10 = 0.50 (3, 5, 7, 9, 10). Severity was lowered from HIGH to medium for every finding that held.

## Where the records belong

- `tools/multi-distro-harness/README.md`: owned by `reprobuild` (public, no `issues/`); tracker `reprobuild-pm` (private), as in the reprobuild precedent.
- `Research/*.md`: owned by `reprobuild-pm` (the renamed `reprobuild-specs`); cited files unchanged between `c40c09c3` and the tip.
- `docs/gosti-serve.md`, `docs/virtualisation/*`, `packages/vm-automation/*`: owned by `nixos-modules`, now GitHub `metacraft-labs/devops-modules` (public). No pm repository names it (the sidecar `~/m/repos/nixos-modules.md` is one line; no `*-pm/AGENTS.md` lists it). Under `metacraft-dev-guidelines/policies/recording-issues.md` "Finding the governing pm repository" step 3, records go in `metacraft-pm/issues/` (private). The sidecar defect is already recorded in `2026-10-07-manifest-sidecars-name-no-governing-pm-repository.md`, which lists `nixos-modules`. Existing devops-modules records are already in metacraft-pm. Each record's Area row says the governor could not be named.
- Push access was checked (`gh api ... permissions.push = true`) for all four repositories. Both trackers are private, so nothing private reached a public repository. Nothing was written to `reprobuild` or `devops-modules`.

## Records (all pushed by fast-forward to `latest`; no hooks in the clones; no `--no-verify`; no trailers)

| Finding | Tracker       | File (`issues/`)                                                                                                                                | Status                                                                       | Commit     |
| ------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- | ---------- |
| 3       | reprobuild-pm | `2026-11-29-destructive-gate-harnesses-reuse-fixed-instance-names-with-no-exclusive-lease-so-a-second-run-resets-the-first.md`                  | provisional                                                                  | `04a6a113` |
| 5       | reprobuild-pm | `2026-11-29-destructive-gate-routing-sends-existing-service-configuration-to-the-developer-host-that-the-document-forbids.md`                   | confirmed (reprobuild-pm's spelling of open), group F half awaiting decision | `80874f54` |
| 7       | metacraft-pm  | `2026-11-29-the-gosti-serve-watchdog-counts-a-saturated-handler-pool-as-a-failure-so-a-busy-daemon-is-restarted.md`                             | provisional                                                                  | `467aa13`  |
| 9       | metacraft-pm  | `2026-11-29-the-vm-automation-ssh-health-check-ignores-its-configured-host-port-and-credentials-source-and-the-darwin-builder-never-runs-it.md` | open                                                                         | `0df5041`  |

`git ls-remote` equals local HEAD after each push: reprobuild-pm `80874f54f5f5`, metacraft-pm `0df504116f42`.

Lint: these trackers use Markdown records, so `ah lint` (for `.org`) did not strictly apply. Run anyway, it reports `Invalid Status 'provisional'` (and `'confirmed'`) on three of the four. It fails the existing campaign records the same way, and it passes record 9 apart from the Markdown-deprecation warning (friction note). `markdownlint-cli2`, `prettier` and `typos` are not installed here and were not run.

## Verdicts (details and word-for-word quotes in `checks.json`)

1. **Does not hold.** The M4 sentence ("action-cache keys MUST hash the same on Alpine as on Arch/...") is there. But `milestones/Linux-Distro-Recipe-Validation.milestones.org` M5 "corrected 2026-06-11" records that cross-distro misses are correct, and `actionFingerprintFor` keys on `resolvedExecutableDigest`. What is left is one stale README line. Proposed correction: delete or reword that sentence in reprobuild `tools/multi-distro-harness/README.md` M4.
2. **Holds in part, below the bar.** `teardown-all.ps1` does remove `repro-m69-posix-<pid>`. But it is run by hand behind a confirmation prompt, the victim is a throwaway, and its results folder survives. Its substance is folded into record 3.
3. **Holds in part.** Filed with a corrected trigger: no CI runs these harnesses, so the path is concurrent manual or agent runs. Severity medium.
4. **Holds in part, below the bar.** "Always stops the VM" overstates `try/finally`, but both harnesses reconcile at the start of the next run. Proposed correction to the Research doc §3–4 wording.
5. **Holds in part.** The group B half (existing-service configuration routed to the developer host) is a contradiction, shown by comparison. Group F is only a missing requirement; the record asks the owner a question.
6. **Does not hold.** The gate contract says the driver does not reboot. Host-side `Restart-VM` and a poll-until-ready reconnect are specified and implemented. VNC belongs to the hypervisor, and the example waits on text, not on a timer.
7. **Holds** (medium). The doc promises "a busy daemon is never restarted" and counts a 503 as a failure; the module implements the latter. The darwin module admits a restart kills legitimate creates, and creates carry a 12 h timeout.
8. **Does not hold.** The provider code (`garm-provider-gosti/.../remote.go`) fails the create when labelling fails, fails closed on enumeration, uses GARM-unique names, and alerts on orphans.
9. **Holds in part, mechanism corrected.** The engine ignores `host`/`port`/`command`, and the credentials don't match the builder's. Measured: the darwin builder's `--vnc` call fails argparse (exit 2) and the failure is swallowed.
10. **Holds in part.** Per-instance credentials, guest identity and peer network isolation are not specified. Dropped: private writable state. Narrowed: key-only SSH is planned (M18). **Not filed:** the owning design is Agent Harbor's VM sandboxing specification and campaign plan, outside this batch, which the checker could not read. It is in `ledger-waiting.json`.

## Duplicates searched

- Live `issues/` greps in both trackers, for terms per finding: `multi-distro-harness`, `teardown-all`, `repro-m69-hyperv`, `hyperv-m69`, `wsl-m69`, `Destructive-Gate`, `softnet`, `tart clone`, `admin/admin`, `windows.service`, `watchdog`, `ephemeral-label`, `ownership record`, `health_check`, `2225`, `golden image`, `teardown`.
- The deleted-file ledger of each tracker: `git log --diff-filter=D --name-only` over `origin/latest`, 104 names in metacraft-pm and 1854 in reprobuild-pm, grepped by name.
- No duplicate. Related, not duplicate: `2026-10-23-gosti-libvirt-cleanup-can-target-a-replacement-domain.md` (gosti code; near finding 8, which was rejected); `2026-11-05-gpu-server-001-hangs-...` (cited from record 7).
- Limitation: a full `git log -S` pickaxe over history was started and stopped after 300 s (blob-less clone). Deleted records whose file name does not match the terms would be missed (friction note).

## Stage E: no spec changed. Proposed amendments for the owner

- **Record 5** (reprobuild-pm `Research/Destructive-Gate-Test-Environments.md`):
  - In "The destructive surface, partitioned", move `windows.service` (configure existing service) out of group B, whose requirement is "a sandboxed registry subkey is sufficient".
  - In "What new drivers should do", route it to Hyper-V or Sandbox, keeping on the developer host only writes contained under `HKLM\SOFTWARE\Reprobuild-Tests\`.
  - Not made, for three reasons. The document calls itself a "Current-state document" (research, not spec). The group F half needs an owner decision. And I did not establish whether any current host-run gate (`tests/fixtures/m83/system_windowsservice_phaseb.nim` and the m83 tests that use it) configures a host service, which decides whether an edit leaves a code gap to file.
- **Record 9** (devops-modules): the documents already describe the right behaviour and the code diverges, so no spec edit is needed. The fix is code. A small clarification would help: say in `configs/README.md` how the builder's forwarded port and credentials reach the runner.
- **Record 3** and **record 7**: the expected behaviour is "Not specified. Proposed:" in each record. An exclusive-lease rule, and liveness probes answered outside the handler pool, are design choices for the owner.

## What only a live run or an operator decision can settle

- **Record 3:** two concurrent `run-hyperv-m69-system.ps1` (and `run-wsl-m69-posix.ps1`) runs on a Windows Hyper-V host.
- **Record 7:** a NixOS VM test that saturates `serveThreads` with a slow backend stub and counts restarts. Also whether gosti answers `/v1/info` outside the pool (gosti source, a separate repository, was not read).
- **Record 9:** a live VM run of the health check reaching the build host's sshd. The check was run only on a copy of the runner's argument parser (a substitute, named in the record).
- **Record 5, group F:** the owner's choice of host or disposable guest (the record's `Decision needed`).
- **Finding 10:** where to file it (the Agent Harbor tracker, or reprobuild-pm against the Tart research doc).
- **Findings 1, 2, 4:** whether to apply the proposed README and Research corrections.

## Notes

- All quotes were checked at the tips: reprobuild `dev` `fc789981f` (equal to the snapshot; the cited README passages are identical on `agents` `44e0edae0`), reprobuild-pm `latest` `4d957984`/`4ad7beea`, and devops-modules `dev` = `agents` `bfcf6b9` (cited files unchanged since the snapshot `e9e8a3ff`).
- Two checkers ran, each in its own clone, given only the finding text and the repositories. Their clones are deleted. My tracker clones remain under the session scratchpad (`.../scratchpad/w`).
- No online reviews were run, and nothing was built.
