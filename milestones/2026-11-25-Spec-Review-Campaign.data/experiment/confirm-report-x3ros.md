<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch x3ros (reproos, cluster `cov-reproos-misc`)

> **Manager-only document. It names private paths and specifications. Do not paste it into a public tracker.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec change) · STAGE F DONE

## Placement (Stage A)

- `docs/anywhere.md` and `docs/anywhere-compatibility.md` are in **reproos** (public). Its mainline is `dev` @ `add7d42`, which does not contain them. They exist only on `agents` @ `531916a`, which is the bundle commit and the branch tip today. No other reproos branch has Anywhere commits beyond `agents`.
- The tracker is **reprobuild-pm/issues/** (private, mainline `latest`, direct push). reprobuild-pm `AGENTS.md` lists `reproos` in its governed table and says "Our own software, including every repository in the table above, goes in `issues/` here". That matches the reprobuild precedent. Push access was verified (ADMIN). No hooks are installed in a fresh clone. The records cite private specs, which is allowed because the tracker is private. Nothing was written to reproos.
- The owning specs are private: `spec/ReproOS-Anywhere-Safety-Contract.md`/`.json` and `spec/ReproOS-Anywhere-Preflight.md`. `docs/anywhere.md` is the public runbook of the tool.
- Clones were blob-less with full history. `git backfill` was needed before the pickaxe search was usable (see friction).

## Counts

|                                               | n                                               |
| --------------------------------------------- | ----------------------------------------------- |
| Checked                                       | 10                                              |
| Held (in full)                                | 0                                               |
| Held in part, clears the bar                  | 3 (#2, #5, #8)                                  |
| Held in part, below the bar (not filed)       | 3 (#3, #4, #6)                                  |
| Rejected                                      | 4 (#1, #7, #9, #10)                             |
| Duplicates                                    | 0                                               |
| Filed as provisional                          | 3                                               |
| Moved to open (tracker spelling: `confirmed`) | 3                                               |
| Specs changed                                 | 0                                               |
| Plans filed                                   | 0 (the three issue records are the gap records) |
| Waiting in the ledger                         | 0                                               |

**Precision.** Findings that held, in full or in part, divided by checked: 6/10 = 0.60. Findings worth filing (clearing the bar) divided by checked: 3/10 = 0.30. All six that held needed a correction; none held as written. In all three filed ones the reviewer called it a spec gap, but the private spec already required the behaviour and the code diverges from it. The reviewer had seen only the public runbook.

## Records (reprobuild-pm `latest`, pushed; tip `6985c7da`, equal to `git ls-remote`)

| #   | File under `issues/`                                                                                                                         | Filed (provisional) | Confirmed  |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- | ---------- |
| 2   | `2026-11-29-anywhere-accepts-any-well-formed-enrollment-file-although-the-preflight-design-requires-it-signed-by-an-enrollment-authority.md` | `34818080`          | `7f3fe2bb` |
| 5   | `2026-11-29-anywhere-applies-a-conversion-with-no-evidence-sink-which-the-safety-contract-makes-mandatory.md`                                | `864f31ec`          | `a6f9bd82` |
| 8   | `2026-11-29-anywhere-declares-a-machine-installed-without-the-sudo-health-and-network-checks-the-safety-contract-requires-of-readiness.md`   | `77e9d211`          | `6985c7da` |

All three are DIVERGENCE, Medium. Each is confirmed by a comparison script, with the script and its output in the record: the spec passage is present, and the check is absent from the code at reproos `531916a`. Each script exits 0 while the defect stands. #5 is also shown by behaviour already on record: the e2e gate converts all 12 matrix rows with no sink. Each record keeps its behaviour-test plan, and the Status row says the behaviour test is still owed.

Correction to a published commit message: the body of `6985c7da` says the VM probe checks "all of which except DNS and MTU". That is wrong. The VM probe (`tools/reproos-vm.py installed_health_probe`) checks hostname, health-status and `enrollment.complete`, not sudo or ownership. The record's own text is correct. History was not rewritten.

## Verdicts and reasons (full detail in `checks.json`)

- **#1 kexec takeover: rejected.** This is an owner decision: milestones "Operator answers -- 2026-11-19", Q7, "plans take rescue media whenever the enrollment offers it; kexec stays available as an explicit choice". The plan printout names the takeover method.
- **#2 enrollment authentication: held in part, filed.** The spec does specify signed enrollments (Preflight §2, §5.2). The defect is that the code ignores this, and it is not a recorded deviation. The reader added an impact: the enrollment's `boot_command`/`restore_command` run on the controller. Severity lowered from High to Medium.
- **#3 revocation: held in part, below the bar.** `contain` deletes the controller's key copies rather than revoking anything externally. The keys are per plan and authorized only on the contained machine, which is powered off, and the contract accepts that a compromised source can "steal its own credentials". Proposed wording correction to `docs/anywhere.md` §Compromise: "deleted from the controller and no longer accepted by it" rather than "revoked".
- **#4 write detection: held in part, below the bar.** The audit sees only device-node write-opens, so retained descriptors and filesystem writes are uncovered, and the runbook overstates what halts an apply. The trigger as written is excluded because the rules are locked at installer init. The open question is already scheduled as MS-3 Audit Packet §5 strategy 3. Proposed wording correction to `docs/anywhere.md` §"The takeover environment's boundary": say "a write-open of a target disk device", not "a disk write".
- **#5 evidence sink: held in part, filed.** The contract §5 makes the sink mandatory. The finding's claim that sink-unavailable behaviour is undefined does not hold: a configured sink that fails stops the apply.
- **#6 controller key lifecycle: held in part, below the bar.** The key has no lifecycle. It is an auto-created, passphrase-less file key, and changing it strands resumable plans. But a compromised controller already holds every credential, and MS-3 break B6 covers exfiltration. Worth one design note in the contract when M7 production closeout resumes. Not filed.
- **#7 state machine: rejected.** The trigger is answered by "(sooner if the enrollment expires first)", by resume-after-expiry, and by the Recovery table's preconditions.
- **#8 readiness: held in part, filed.** The contract §1 and the `.json` `installed-proof` require sudo, ownership and network health. Two parts of the trigger do not hold: the proof already authenticates as the configured user, at the enrolled address.
- **#9 machine identity: rejected.** The machine-id is random per plan, and the generation is a content digest. Cloning is covered by KG-11 in `ReproOS-Cloud-Image-Threat-Model.md`.
- **#10 compatibility matrix: rejected, already specified (reviewer miss).** The bold header already says the conversions are FIXTURE, protocol-only, not a release.

Count of "already specified" verdicts: reviewer miss 1 (#10); spec lags code 0.

## Stage E (spec improvement)

No spec edit was made. For all three confirmed findings, the owning spec already describes the intended design and the code lags behind it, so the gap record for each is its issue record (table above). The DRY check found no drift. The rules appear in the contract `.md` and `.json`, in matching words, and the JSON is the digest-pinned condensation verified by `tools/verify_reproos_anywhere_safety_contract.py`. `docs/anywhere.md` describes the tool as it is built, as a runbook should.

Proposed amendments, not made:

- The two `docs/anywhere.md` wording corrections under #3 and #4 above. They belong in reproos via `agents` and `repro check`, and should be offered to the owner as a single edit.
- An optional sentence in Safety Contract §4 on the custody and rotation of the controller plan-signing key (#6).

## Observations outside the batch (not filed)

1. **The compatibility matrix is stale against the runbook.** `docs/anywhere-compatibility.md` (last changed `7ed44da`, 2026-10-22) lists `debian | ... | nvme | ... | 64 | e2e-1792641640.json` under "Converted end to end". `docs/anywhere.md` (`b6ba841`, 2026-11-21) §Preflight now refuses "every QEMU NVMe disk, whose namespace identifiers Linux ignores", and checkpoint 5 agrees. This is a contradiction that a comparison settles, and it is a candidate for the next batch. The matrix says "Do not edit by hand: rerun the gates and regenerate".
2. `reproos-anywhere apply --name X --acknowledge Y` with no artifact flags ends in a Python `TypeError` traceback, exit 1. `docs/anywhere.md` documents exit 64 for a usage error. Seen in a scratch copy at `531916a`. Minor; not filed.

## What only a live run or an operator decision can settle

- Behaviour tests for all three records (plans in each `## Confirmation`). #2 needs only a unit test. #5 and #8 need the fixture supervisor (QEMU) and were not run on this host.
- #5: whether the owner wants an explicit, labelled fixture mode without a sink. In that case the contract has to say so.
- #8: whether the fixture payload should gain `sudo`, or the verdict should name the unmet check. That is the owner's choice of remedy.
- The bound interpretation (friction note): reprobuild-pm already holds about 47 provisional ReproOS records.

## Files

`checks.json`, `ledger-waiting.json` (empty), `friction-notes-x3ros.md`, and the comparison scripts with their outputs under `work/` (`anywhere_{enrollment,sink,readiness}.py`/`.out`). The checker working copies and the scratch copy were deleted. The `work/reproos` and `work/reprobuild-pm` clones were kept.
