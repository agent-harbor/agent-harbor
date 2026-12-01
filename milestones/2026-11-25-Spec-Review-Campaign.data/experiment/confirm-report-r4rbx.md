<!-- cspell:disable -->

# Filing report, batch r4rbx (reprobuild + reprobuild-specs), 2026-11-29

> Manager-only. It names private paths. Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing to file) · STAGE D DONE (nothing to confirm) · STAGE E DONE (no edit; one proposed amendment) · STAGE F DONE

## Preflight

- **Owners.** Every cited document (`spec/…`, `Notes/m11-fs-snoop-audit.md`) is in **reprobuild-pm**. It is private (`gh repo view`: PRIVATE, ADMIN), was formerly named reprobuild-specs, and its mainline is `latest` (direct push). Following the precedent, the records go in reprobuild-pm `issues/`. Nothing in this batch touches reprobuild (public).
- **Clones.** Fresh `--filter=blob:none` clones with full history: reprobuild-pm (`11a22a48` when cloned, `fd69d5aa` after a pull), reprobuild, and io-mon (`dev` `f91b9e0`, `agents` `46b6db2`).
- **Drift.** All 8 cited files are byte-identical between the bundle commit `01ef6fb7` and head. `git diff --stat` printed nothing for each.
- **Duplicate search.** I grepped the open records under `issues/` for each finding's terms, and the names of all 1880 deleted records (`git log --no-renames --diff-filter=D --name-only -- issues`). Before any checker ran, this matched F1, F2, F4, F7 and F10 to open records, and F8 to a record that 7edc6fdc resolved by rewriting the spec. Checkers then matched F6 to a record too.
- **HOLD.** I made no push to agent-harbor or platform. Neither is involved in this batch.

## Counts

|                       |                                                                                                                                  |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Checked               | 10 (all of `file_first`). I checked 5 duplicates myself against the record and the spec at head. 5 went to independent checkers. |
| Holds                 | 5 (F1, F2, F4, F7, F10). All are duplicates.                                                                                     |
| Holds in part         | 2 (F5, below the bar; F6, a duplicate)                                                                                           |
| Rejected              | 3 (F3 does not hold; F8 and F9 are `already specified: reviewer miss`)                                                           |
| Duplicates            | 6 (F1, F2, F4, F6, F7, F10). Each existing record already covered the finding's scenario, so I added no evidence.                |
| Filed as provisional  | 0                                                                                                                                |
| Moved to open         | 0                                                                                                                                |
| Specs changed         | 0                                                                                                                                |
| Plans filed           | 0                                                                                                                                |
| Waiting in the ledger | 0 (`ledger-waiting.json` is `[]`)                                                                                                |

**Precision** = (holds + holds in part) / checked = **7/10 = 0.70**. Counting full holds only, it is 5/10. Counting only what the tracker did not already hold, it is **0/10**. Of the 4 non-duplicates, 3 were rejected and one is below the bar. The tracker already held every finding of this cluster that clears the bar, from the 2026-11-11 review (R01-01, R17-14, R01-04, R01-14, R17-12) and the minimal-TLS work.

## Verdicts (details in `checks.json`; checker answers in `checks-raw/`)

- **F1 (CRITICAL), `pokInlineExecCall` versus the closed broker set: holds, duplicate** of `2026-11-12-the-closed-typed-broker-runs-command-lines-supplied-by-the-parent.md`. The record also makes the same-user-injection point. Its companion `2026-11-18-elevation-broker-same-user-code-can-drive-the-parent` holds the residual. Both wait on an owner decision.
- **F2 (CRITICAL), the LF-7 window: holds, duplicate** of the LF-7 torn-insert record. Monitor-Hook-Shim §Event Mapping Boundary already requires that the window "be detected as event loss". The open part is the detection mechanism, which is that record's owner decision. On the soundness claim this is `already specified: reviewer miss`.
- **F3 (HIGH), multi-tenant confinement: does not hold.** Threat model §3a: a Linux lease always runs in "a NEW ROOT of only the closure and the lease". The hardened profile is required for shared pools, with a microVM per action between mutually untrusted tenants. Shim bypass is already tracked as T9/G42. What is left is a completeness note on the draft backend abstraction, below the bar.
- **F4 (HIGH), the drift window between plan and apply: holds, duplicate** of `2026-11-12-planner-apply-refresh-model-…`. The Elevation spec states both unguarded windows openly. That record's option 2 is this finding's fix.
- **F5 (HIGH), Windows hook coverage: holds in part, below the bar.** The install audit does check only that each patch is present. But the scenario does not hold: io-mon `dev` and `agents` inline-detour `NtCreateFile` and the NT query and read APIs in ntdll. The Notes citation is about LastError, not coverage. See the proposed amendment below.
- **F6 (HIGH), the durable control word: holds in part, duplicate** of `2026-10-22-linux-syscall-hook-crashes-clone-children-with-minimal-tls.md`, which is in progress with a staged plan. Both specs label the mechanism "Draft design … pending" and keep the existing failure semantics in force.
- **F7 (HIGH), `@FILE:` secrets in argv: holds, duplicate** of `2026-11-12-file-puts-secrets-into-the-command-line-of-elevated-processes.md`.
- **F8 (HIGH), `netDenied` enforcement: rejected, already specified: reviewer miss.** "a namespace alone is not enough", and a mechanism that cannot meet the conditions must be reported as unenforced. 7edc6fdc wrote this text and closed the earlier record. The open mechanism questions are listed in §Open Design Questions.
- **F9 (HIGH), environment enumeration: rejected, already specified: reviewer miss.** The spec calls it "a known residual". Edge-Derived-Identities §3.4 item 5 allows publication only from a closed environment. The finding says that document is missing; it is in the repository.
- **F10 (MEDIUM), shared-memory growth: holds, duplicate** of `2026-11-12-the-evidence-set-grows-without-bound-and-lives-in-tmpfs.md`.

## Commits

None. No record was filed or changed, and no spec was edited. Nothing is pending a push, so there is no `pending push to agents` list.

## Stage E: no edit; one proposed amendment

No finding is `open`, so I made no spec edit. Proposed amendment (from F5, `already specified: spec lags code`, in part). It is for whoever owns `spec/Monitor-Hook-Shim.md`:

1. §"Windows Hook Surface" says "A later higher-fidelity profile may hook NT Native APIs directly", and §"NT Native APIs" says "The higher-fidelity Windows profile SHOULD support". The shipping shim already inline-detours an NT file subset in ntdll as a backstop: `NtCreateFile`, `NtReadFile`, `NtQueryAttributesFile`, `NtQueryFullAttributesFile`, `NtQueryDirectoryFile(Ex)`, `NtQueryInformationByName` (`windows_hook_registry.nim`, io-mon `dev` and `agents`). The text should describe that profile and its layer-deduplication rule.
2. The Windows section has no rule for direct system calls that skip ntdll: an inlined syscall stub, or a private copy of ntdll. The Linux section has one (the raw-syscall scan). Whether such code must make the capture `mcIncomplete`, or is out of scope, is a design choice.

I did not make this edit. I was not sure the hooked list and the deduplication rule are the whole design, and point 2 is the owner's decision. Its gap record would be a new milestone item under `milestones/Monitor-Hook-Shim.milestones.org` M73.

DRY check on the confirmed duplicates: the closed-set claim (F1) is stated three times in `Elevation-And-Privileged-Operations.md`: §The Broker Executes…, §Security Properties, and §What the channel does not defend against. `Windows-System-Resources.md` §2.1 contradicts it. Keeping one owning statement is part of the closed-typed-broker record's owner decision, so I did not edit it. For F2, the LF-7 rule already has one owner, with a pointer from Monitor-Hook-Shim.

## What only a live run or an operator decision can settle

1. F1: whether elevated arbitrary `argv` (`pokInlineExecCall`) is accepted, which replaces the closed-set claim, or removed. This is the owner decision in the closed-typed-broker record.
2. F2: the LF-7 detection mechanism (owner decision in its record) and a kill-injection test.
3. F4: guard the plan-to-broker window or accept it (planner-apply-refresh record, options 1–4).
4. F7 and F10: delivering secrets other than through argv, and a byte budget for the evidence set. Both are owner decisions in their records.
5. F5 point 2: the Windows rule for direct syscalls.
6. **A lead, not filed and not checked independently.** F06's checker noticed that `ct_linux_report_uninjectable_exec_frame` (io-mon `agents` `46b6db2`, `src/io_mon/hooks/linux_preload_runtime.nim` around line 2157) discards the result of `ct_write_loss_frame` with `(void)`. The other callers check it. I confirmed that the cast is there. I did not check whether a failed write is accounted for somewhere else. A later batch or the minimal-TLS record's owner should look at it.

## Process notes

- Checkers: 5 fresh general-purpose sub-agents, at most two at a time. Each worked in its own fresh clones (`c1`, `c2`) of reprobuild-pm, reprobuild and io-mon. Each got only its finding's problem and scenario, the cited documents and the check.md template, with no answers and no other finding. They used 3–15 tool calls and about 37k–56k tokens each. I re-read every quote a verdict rests on at head before recording it. The checker clones are deleted. My own clones remain under the session scratchpad (`w/`).
- Friction notes: `friction-notes-r4rbx.md` (3 entries). The main one: as in r2rbx-b1, a later round over the same cluster mostly re-finds records the tracker already holds, and a dedup pass before the batch is cut would save the checks.
