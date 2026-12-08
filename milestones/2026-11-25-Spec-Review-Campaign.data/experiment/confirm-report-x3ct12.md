<!-- cspell:disable -->

<!-- cspell:disable -->

# Report: spec-review batch x3ct12 (codetracer-specs), 2026-11-29

> Manager-only. It names private paths and a private repository (`codetracer-pm`).

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing filed: bound) · STAGE D DONE (nothing to confirm) · STAGE E DONE · STAGE F DONE

## Counts

| Measure                                     | Count                    | Findings                                                              |
| ------------------------------------------- | ------------------------ | --------------------------------------------------------------------- |
| Checked                                     | 10                       | F1–F10 (`file_first`)                                                 |
| Held as written                             | 0                        | —                                                                     |
| Held in part                                | 5                        | F2, F3, F5, F8, F9                                                    |
| Rejected: already specified, reviewer miss  | 1                        | F1                                                                    |
| Rejected: already specified, spec lags code | 4                        | F4, F6, F7, F10                                                       |
| Rejected: does not hold                     | 0                        | —                                                                     |
| Duplicates of tracker records               | 0                        | (F4 and F7 are the same underlying defect, seen from two specs)       |
| Filed as provisional                        | 0                        | bound reached before the batch started (see below)                    |
| Moved to open                               | 0                        | none was demonstrable by a document comparison and also above the bar |
| Specs changed                               | 5 commits for 4 findings | F4 (2), F6, F7, F10                                                   |
| Plans filed                                 | 0                        | the existing NTR-4 milestone already plans the F4/F7 work             |
| Waiting in the ledger                       | 4                        | F2, F3, F8, F9 (`ledger-waiting.json`)                                |
| Proposed amendments only                    | see below                | F5 and the duplication left-overs                                     |

**Precision.** Strict (held as written ÷ checked): 0/10 = 0.0. Lenient (held + held in part ÷ checked): 5/10 = 0.5. Every finding that held in part was narrowed: every severity fell from CRITICAL/HIGH to medium or low, and every trigger shrank. All ten were filed as CRITICAL or HIGH; none is above medium after the check.

## Preflight (Stage A)

- Owners: every `codetracer-specs` document is in **`metacraft-labs/codetracer-pm`** (renamed from `codetracer-specs` on 2026-10-02 according to `repos/codetracer-pm.toml` `previously`). It is private, its mainline is `latest`, it has `issues/` in the Metacraft Markdown format (`metacraft-dev-guidelines/policies/recording-issues.md`, "CodeTracer and its recorders → `codetracer-pm/issues/`"). `nested-trace-correlation.md` is in **`metacraft-labs/codetracer-trace-format-spec`**, which is **public**, has its own `issues/` folder and mainline `latest`. I have ADMIN on both (`gh repo view`), and the push to codetracer-pm succeeded.
- Clones: `--filter=blob:none` with full history (12,944 and 152 commits, `is-shallow-repository` false), under `work/`. The archive pickaxe was impractical in the partial clone (friction note), so it ran read-only on the operator's full checkout `~/m/codetracer-pm` at `origin/latest` 5819a68dc.
- **Bound:** at preflight, codetracer-pm held **10** `Status | provisional` records (all filed 2026-11-29 by sibling batches of this campaign) and codetracer-trace-format-spec held **3**. The project's bound of 10 was already exceeded, so nothing provisional could be filed. The four findings that passed their check as provisional are in `ledger-waiting.json`.
- Duplicate search (live `grep -il` over `issues/` in both trackers; `git log -i -S<term> --diff-filter=D -- issues/` over the full history). Terms: use-interpose, rc=78, COMPLETE PASS, ct_session, process.run, cross-tenant, tenant, redact(ion), /usr/lib/runquota, empty closure, span-bounded, chokepoint, UI-Bundle-And-Endpoints, Website-IA, Product-One-Pagers, ct/host.md, NTR-4, mcr_record.rs, rpm, meta.json, publish-linux. No duplicates. Related records, none of which covers a finding: resolved `2026-10-20-ct-host-sessions-are-not-isolated-per-client` (56914a1f9, replay ownership, not authority); resolved `2026-10-06-ci-codetracer-com-lets-a-tenant-member-overwrite…` (codetracer-ci storage keys); open `2026-10-03-native-decoder-mode-and-retired-fixture.md` (ct-print fixture uses meta.json, about the test fixture, not F7's claim). reprobuild-pm has no record of the RPM glob (F10).

## Verdicts (Stage B), with the reasons for every rejection

The checkers were two independent sub-agents with their own clones, given only the finding texts. Their full answers are in `checks.json`. I re-verified every decisive defeater myself before relying on it.

- **F1 (CRITICAL, Marketing tenant authorization): already specified, reviewer miss.** The contract is in `spec/Observability-Platform/Threat-Model.md`: C-DIVE-2 says "The tenant is derived from `recording_id` within the user's memberships; missing and foreign recordings answer the same 404"; C-DIVE-1 requires a signed-in user; C-DIVE-11 issues per-replay secrets; §5.10 has the cross-tenant falsifier. The cited files are a website IA and a storyboard. No edit.
- **F2 (`ct host` viewer gets fs and process authority): holds in part, design, medium.** host.md § Admission: "The socket carries the index IPC surface (filesystem reads and writes, searches, process starts), so a client is admitted only when it shows two things" (the secret and the origin). There is no viewer-only grade, while § "Why This Command Exists" endorses "a colleague on the same network". The cross-tenant escalation is overstated: hosted replays are per-replay sandboxed behind an authorizing proxy (C-DIVE-11). Ledger.
- **F3 (MW88q harness reports rc=78 as COMPLETE PASS): holds in part, design, medium.** MW88q §4: `rep rc=78 complete=True … TRIP: <none> … COMPLETE PASS`. MW88r-B §3.3: "Pre-fix the harness runs trapped at the MW88n trampoline alloc and exited 78 BEFORE the replay could consume the divergent slot ⇒ the test surface returned "PASS"". MW88r-B already records the false PASS, and the harness (`mw88m-verify.ps1`) is an off-repo script, so CRITICAL does not hold. The residue: the MW88r-A §3.2 and MW88r-D §4 PASS sweeps also predate the fix, and nothing annotates them. Ledger. It needs an owner answer on which harness (if any in a repository) carries the success rule.
- **F4 (N1 `--use-interpose`): already specified, spec lags code.** codetracer-native-backend `756dc228` "fix(mcr): stop passing ct-mcr the retired --use-interpose flag" (2026-09-08) is an ancestor of `dev` and `agents`. `show dev:src/mcr_record.rs | grep -c '"--use-interpose"'` gives 0 (also 0 on agents; the file does not exist on stable). The NTR-4 milestone `:blocked_on:` says "RE-MEASURED 2026-09-18 — … BOTH FIXED on mainline."
- **F5 (nested-trace-correlation pure-DB fallback): holds in part, contradiction, low, below the bar.** §1.1 "This span-bounded scan is the **format-only fallback**: it needs nothing but the on-disk container" against the same section's "MCR instruments the writer chokepoints during replay". §1.2's "(a pure-DB reader of a standalone materialized trace, §2)" against §2's "A materialized trace recorded **standalone** … carries **no** crossing spans". The promise of a per-step native coordinate to a pure-DB consumer does not hold (§1.3 "MCR only"; the scope note). Proposed amendment only.
- **F6 (UI-Bundle privileged socket): already specified, spec lags code.** host.md § Admission: "**Every socket.io handshake**, polling and WebSocket alike, before a session exists: a refused handshake is answered 403 and never reaches the index." This is implemented in codetracer `3794d9ff9` "feat(host): admit ct host clients only with the session secret". `host_session_guard.nim` and `src/tests/ct_host/test_ct_host_socket_requires_session_secret_and_origin.nim` are on `dev` and `agents` (not yet on `stable`). UI-Bundle §6.7 still said "it authenticates nothing today".
- **F7 (NTR-4 native path unusable): already specified, spec lags code.** Same evidence as F4. The milestone also records N2 (ct-print decoding) as fixed and lists four different current blockers. N2's fix was not verified in code: codetracer-trace-format-nim was not cloned; the milestone is the source.
- **F8 (capture-time redaction promise): holds in part, contradiction, medium.** Pager C3: "**Redaction at capture, not display** — secrets/PII redacted when recorded"; Pager C6: "findings never leak recorded secrets"; `grep -c -i redact Marketing/Ops/Claims.md` gives 0, so there is no GATED row. The engineering gap is already planned: `milestones/Continuous-Server-Recording.milestones.org` ("**A continuous recording of a production server process is a superset of every secret that process ever held.**", unchecked deliverables, `test_a_new_recorded_field_is_redacted_by_default`). Whether to gate the claim is the marketing owner's decision. Ledger.
- **F9 (`ct host` plain HTTP bearer URL on stdout): holds in part, gap, medium.** host.md § High-Level Rules: "`CODETRACER_HOST_URL=http://<bind>:<port>/?ct_session=<secret>` when `ct host` generated the session secret". `grep -c -i 'https\|tls' spec/CLI/ct/host.md` gives 0. Non-loopback binds are allowed, and CI publishing is endorsed. Hosted-session TLS is tracked as SS-M5, for the hosted path only. The supervisor-entropy point does not hold. Ledger, awaiting a decision on a TLS requirement for non-loopback binds.
- **F10 (runquota RPM glob blocks every Linux channel): already specified, spec lags code.** The runbook itself recorded the failure. reprobuild `65c0158bd` "rpm: own the private libdir as a directory, not a glob over its contents" is on stable, dev and agents (`rpmFilesSection`: "Empty, it lists the directory alone"). runquota has no `publish-linux.yml` on any branch: `release.yml` calls `metacraft-github-actions/.github/workflows/release-tools.yml@1ce2a517`.

## Spec changes (Stage E), each with its gap record

All are in `metacraft-labs/codetracer-pm`, pushed to `latest` by a plain fast-forward (4024122e → **090d6543**, confirmed with `git ls-remote`). The plain clone has no hooks; no `--no-verify`; no trailers.

| Commit     | Finding          | File                                                                                                                                                 | Gap record                                                                                                                                                                                             |
| ---------- | ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `3f98b102` | F7               | `spec/Planned-Features/Native-Target-Recognition.md` (§2 call chain, §8 NTR-4 row)                                                                   | Existing plan: `milestones/Native-Target-Recognition.milestones.org`, NTR-4 `:blocked_on:` (four current blockers). The §2 line matches the code: `record_program_mcr_interpose` on native-backend dev |
| `9cd774ca` | F4               | `spec/Testing/Launcher-Recorder-Compatibility-Tests.md` (Implementation Status "Native edge" row, §7 native row and note, removed the N1/N2 account) | Same NTR-4 milestone `:blocked_on:`                                                                                                                                                                    |
| `30d80962` | F4 (duplication) | `spec/Testing/Cross-Repo-Test-Catalog.md` XRC-NATIVE-06 Gap cell                                                                                     | Same NTR-4 milestone `:blocked_on:`                                                                                                                                                                    |
| `fc38725a` | F6               | `spec/Architecture/UI-Bundle-And-Endpoints.md` §6.7                                                                                                  | None needed: the code already matches (codetracer `3794d9ff9`, guard and test on dev and agents)                                                                                                       |
| `090d6543` | F10              | `runbooks/packaging/runquota.md` §3 (removed the RPM "RECORDED GAP" note)                                                                            | None needed: the code already matches (reprobuild `65c0158bd` on stable, dev and agents)                                                                                                               |

No status line was set to Approved. The edited files keep their existing status lines. Checks: `tools/verify-crosslinks.sh` passed. `tools/check-spec-citations.pl` fails identically on unmodified `origin/latest`, in a scope (BlockTracer) none of my files is in. Every link I added resolves. `lychee` and `typos` are not installed, so `just check-links` and `just check-spelling` did not run.

## Proposed amendments (not made: not certain, or out of the findings' scope)

1. **F5, `codetracer-trace-format-spec/nested-trace-correlation.md` §1.1–§1.2:** reword "it needs nothing but the on-disk container" and drop "(a pure-DB reader of a standalone materialized trace, §2)". The scan needs replay with chokepoint instrumentation; standalone traces have nothing to correlate. Not made, because whether the fallback is meant to be replay-based or pure-DB is the owner's intent to state.
2. **The same stale N1/N2 copies remain** in `spec/Planned-Work/Release-Stabilization.md` §6 and in the RS-1 row ("Fix the release blockers | N1 and N2"), and in `spec/Testing/Baseline-Assessment-Protocol.md` (around line 207). They are a plan and a protocol, and they need their owner's re-measurement.
3. **`runbooks/packaging/runquota.md` §1.3, §1.4, §2.4, §3, §4** still name `publish-windows.yml` and `publish-linux.yml`. runquota now releases through `release.yml` → the shared `release-tools.yml`. A correct rewrite needs the shared workflow's behaviour; not attempted.
4. **F3:** whether the MW88r-A §3.2 and MW88r-D §4 sweep tables should carry a pointer to MW88r-B §3.3. They are landing reports, not design specs; this is the owner's call.
5. **F8:** add a GATED row to `Marketing/Ops/Claims.md` for "capture-time redaction / findings never leak recorded secrets", gated on the Continuous-Server-Recording redaction deliverables. This is the marketing owner's decision.

## What only a live run or an operator decision can settle

- F2: whether an admitted `ct host` client can actually call `process.run` and write files (an attack-shaped test against a running `ct host --bind`). And whether a viewer-only grade is wanted: a design decision.
- F9: whether non-loopback `ct host` must require TLS or a trusted terminating proxy, and how a CI job should receive the URL without logging the secret. Owner decision.
- F3: which harness, if any in a repository, decides replay success today, and whether it reads the child's exit status.
- F7: N2 (ct-print decoding an MCR recording) is fixed according to the milestone. It was not verified in code or by a run here.
- The bound: the manager must free places (confirm or close sibling provisional records), or decide that the bound is per tracker, before F2, F3, F8 and F9 can be filed.

## Disclosure

- I ran `git fetch` in the operator's checkouts `~/m/codetracer-pm`, `~/m/reprobuild-pm`, `~/m/metacraft-pm`, `~/m/agent-harbor` and `~/m/metacraft-dev-guidelines`. It updated remote-tracking refs only; no branch, working tree or file changed. I then used `~/m/codetracer-pm` read-only for the archive search.
- I killed one of my own background commands by PID (a pickaxe stuck lazily fetching blobs).
- The clones under `work/` (my own, checkerA and checkerB) are left in place for inspection. Delete them when you are done with them.
- No online review, no `ah ask`, no build, and no test suite was run.
