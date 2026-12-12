# Spec deep review: review-ah-p6 (planned specs), 2026-12-10

<!-- cspell:ignore unfiled uninvestigated -->

Session `review-ah-p6@audit-mgr`. Reviewed at `origin/agents` =
`85225edc199bd793ca6ec6db4e1463d5612666dd` (cited `@85225edc19`). The ReproOS
protocol was read in reprobuild-pm at `latest` =
`56b9e70eba159f23d7759e84dc2a228448e80680`.

Rechecked at `origin/agents` = `e7c67102079b` before filing. None of the
reviewed specs, cited documents or plans had changed, and no overlapping
issue had landed. Code citations are at `85225edc19`:
`crates/ah-cli/src/rest_branch_cmd.rs`, cited in deferred item 11, moved by
18 lines at `e7c67102`.

Method: [Provisional-Issues.md](../../ah-lib/guides/Provisional-Issues.md)
§ "Check it before you file it", light mode. Nothing was built or run.

- **Review:** two reviewer sub-agents read the specs in full, with the
  specs they depend on and the code for feasibility.
- **Check:** two fresh readers re-read each candidate's citations at the
  tip. They were given the claim and its citations, not the reasoning.
- **Filing:** only upheld findings were filed, as `provisional` issues, capped
  at 6. The rest are in "Deferred".
- **De-duplication:** against `issues/` at the tip and audit-mgr's claim
  ledger, under area `review-review-ah-p6`.

## Specs reviewed

| Spec                                             | Status line                                         | Findings filed | Deferred                                     |
| ------------------------------------------------ | --------------------------------------------------- | -------------- | -------------------------------------------- |
| specs/Agentic-Issue-Tracking.md                  | Draft, Needs-Implementation                         | 4              | 6                                            |
| specs/Remote-Test-Execution.md                   | proposed                                            | 2              | 3                                            |
| specs/SC15-NixOS-Incus-E2E.md                    | design (partly implemented under tests/sc15-incus/) | 0              | 2                                            |
| specs/E2E-Orchestration-SDK-Testing-Design.md    | Draft                                               | 0              | 1 (stale)                                    |
| specs/Using-Agent-Harbor-for-CI-Purposes.md      | Draft                                               | 0              | 1                                            |
| specs/ReproOS-Integration.md                     | Draft                                               | 0              | 0 (consistent with the protocol at 56b9e70e) |
| specs/Fleet-Balance/Backlog-Remedies.md          | Proposed                                            | 0              | 2 (1 more rejected)                          |
| specs/Fleet-Balance/Inference-Remedies.md        | Proposed                                            | 0              | 2                                            |
| specs/Live-Upgrades-M3-Snapshot-Attach-Design.md | Proposal                                            | 0              | 1                                            |
| specs/Implementation-Order.md                    | Draft                                               | 0              | 1                                            |

## Filed (provisional)

| #   | Severity | Kind          | Issue                                                                                                                                                                                                                                                                   |
| --- | -------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | medium   | design        | [A cloned repository or the calling agent can switch on fix-now and raise its loop bound](../../issues/2026-12-10-a-cloned-repository-or-the-calling-agent-can-switch-on-fix-now-and-raise-its-loop-bound-through-the-ordinary-config-merge.org)                        |
| 2   | medium   | gap           | [ah agent issue new must push every filing to a hard-coded latest branch, which a default sandboxed session cannot do](../../issues/2026-12-10-ah-agent-issue-new-must-push-every-filing-to-a-hard-coded-latest-branch-which-a-default-sandboxed-session-cannot-do.org) |
| 3   | medium   | contradiction | [Remote Test Execution launches executor jobs from a session commit that the sandbox-job API can never resolve](../../issues/2026-12-10-remote-test-execution-launches-executor-jobs-from-a-session-commit-that-the-sandbox-job-api-can-never-resolve.org)              |
| 4   | medium   | contradiction | [Remote Test Execution names platforms by an arch feature no executor advertises](../../issues/2026-12-10-remote-test-execution-names-platforms-by-an-arch-feature-no-executor-advertises.org)                                                                          |
| 5   | medium   | contradiction | [Fix-now launches on an uninvestigated filed record, though the spec refuses it for a provisional one](../../issues/2026-12-10-fix-now-launches-on-an-uninvestigated-filed-record-though-the-spec-refuses-it-for-a-provisional-one.org)                                 |
| 6   | medium   | design        | [Fix-now bounds depth only, so its fan-out grows exponentially](../../issues/2026-12-10-fix-now-bounds-depth-only-so-its-fan-out-grows-exponentially-with-the-number-of-filings-per-session.org)                                                                        |

The checks corrected five of the six records; #5 was upheld unchanged.
Corrections are listed under each issue's `* Evidence`:

- #1 changed from contradiction to design;
- #2, #3, #4 and #6 had citations added or corrected and wording narrowed.

Severity for #1 to #4 was set to medium at the check (high in the first
draft).

## Deferred (ranked)

### Confirmed by the checker, but over the cap of 6

1. **medium, stale.** Agentic-Issue-Tracking.md § "The capacity oracle" and
   the plan's M7 describe two incompatible oracles.
   - The spec asks whether "this computer, right now" has room (:864-866) and
     reads Fleet-Capacity's per-executor host-room verdict (:868-869).
     Fleet-Capacity windows CPU over 6 hours (Fleet-Capacity.md:64, :74-76,
     :239), and today the verdict is `unknown`, which the spec answers "no"
     (:883-884). Following the spec, fix-now never launches today.
   - The burn source differs: the spec says "the LLM proxy's reconciled
     usage" (:878); Fleet-Capacity uses the Account Limits Dashboard store
     (:124).
   - The plan builds a resource-intent ledger with a RunQuota client
     (milestones/2026-10-07-agentic-issue-tracking.milestones.org:1248-1258,
     :1310) and claims it is what the spec describes (:1326-1329).
2. **low, contradiction.** Backlog-Remedies.md § "6. Hunt" ends the remedy
   `done` when the operator settles with "reasons for none" (:157-162).
   Remedies.md:273-275 (and :252-253) makes a decline `dismissed`, as
   Away-Hours.md:415 and :420 do. Under Backlog-Remedies a refusal re-runs
   after 7 days as `unverified` and lowers the hunt's ranking.
3. **low, contradiction.** Backlog-Remedies.md:78-79 says unblock "usually
   outranks every other backlog action", and its test expects actions 1-6 in
   that rank order (:351-353). Remedies.md § Ranking orders by cost class
   first (:378-379; unblock named at :379-382).
   - `assign` and `intake` (`execute`, no decision) outrank unblock.
   - `intake` (#5) outranks `parallelize` (#4).
   - Unblock's cost class is inferred, not stated.

### Not sent to the checker (reviewer-only, unconfirmed)

4. **medium.** RTX § Events: the SSE `id` is per test run, and the server
   numbers it. `resume(platform_run, after)` is handed that id, which the
   backend never saw. Reprobuild's reattach delivers "remaining events", not
   a replay from a cursor (reprobuild-pm spec/Distributed-Execution.md:663-668
   @56b9e70e). Define a per-platform-run backend cursor.
5. **medium.** RTX-AREQ1 forbids test CPU on the front-end's machine, but
   selection and placement (RTX:204-208, :224) never exclude the front-end's
   host. specs/CLI/executor.md:174 shows a laptop enrolled as an executor.
6. **medium.** Agentic-Issue-Tracking.md:675-682 reports an unfiled finding to
   the parent, but no notification kind exists for it.
   Agent-Notification-Channel.md:481-490 is default-deny, and adding a kind
   is a spec change (:1350-1351).
7. **medium.** Agentic-Issue-Tracking.md:569-573: `ah agent issue new` has no
   input for the `* Observed`, `* Expected`, `* Evidence` and `* Related`
   sections that Issue-Files.md:677-680 requires to be non-empty. "Quick
   capture is that command with only `--title`" (:517).
8. **medium.** Agentic-Issue-Tracking.md:124-130 claims an abstraction over
   GitHub, Linear and beads. The filing process (:699-717), however, is
   defined only for `files` records (filed state, delete, `--issue <FILE>`).
9. **medium.** SC15:129-130 says an `all` meta-scenario prints a summary, and
   :149-150 claims a "6 × 2 = 12 PASS" matrix over 4 listed scenarios.
   `tests/sc15-incus/run.sh` has no `all` (`run_scenario "$1"`, :376 → "not
   found", :267), lists `lib.sh` as a scenario (:61-62), and falls back to
   `images:nixos/unstable` instead of SKIP 77 (:188, :214).
   Linux-Build-Host-Required-Work.md:121-122 expects `all` → 6/6 PASS.
10. **medium, gap.** Inference-Remedies.md:108-131 is "capped for a
    workspace", yet its conditions are paying-scope, org and fleet-wide, and
    the snapshot reports one `inference.acquisition` value. Sizing may still
    offer a larger plan past a "hard" limit (Remedies.md:369-370).
11. **low.** Agentic-Issue-Tracking.md:738, :751-754 reads the working-copy
    mode via `ah branch show "$AH_BRANCH_ID"`, but launcher branches are not
    recorded (`crates/ah-cli/src/rest_branch_cmd.rs:1632-1636`). The resolved
    mode is on the session row (specs/CLI/README.md:199).
12. **low.** Agentic-Issue-Tracking.md § "Proxy Interception of `TodoWrite`"
    (:991-994, :1040-1046) uses an LLM fork and a corpus search to rewrite.
    Active-Proxy.md:266-267 forbids rules that depend on network lookup or
    mutable state.
13. **low, undecided.** RTX `record: "failing"` (:107) is never defined
    (whether to rerun under the recorder, or record all and drop passes).
    Reprobuild RTR-M0 copies the enum.
14. **low.** Inference-Remedies.md:32, :174-177: the release remedy's
    "windows" is undefined (5-hour or weekly).
15. **low.** SC15:137, :143-145 says "Rootless" with no host setup. The
    profiles are privileged (tests/sc15-incus/incus-profiles/k3s-nixos.yaml:22,
    :26-27), and run.sh sets `kernel.panic` and edits `nixos-fw` via sudo
    (:101, :106).
16. **low, unapproved decision.** Using-Agent-Harbor-for-CI-Purposes.md:150
    "(decided 2026-10-05)" names no approver. R1/R5 reap by an undefined
    "campaign tag" (:84, :122), while Direct-Sandbox-Launch.md:313, :333 scope
    by deployment id.
17. **low, unapproved decision.** Live-Upgrades-M3-Snapshot-Attach-Design.md:167
    "OD-M3-2 (settled 2026-11-07)" names no approver, in a document still
    marked "Proposal for review" (:3). The milestone marks the deliverable
    done against it (milestones/Live-Upgrades.milestones.org:274-278).
18. **low, stale and unapproved.** Implementation-Order.md:16 calls itself "the
    authoritative sequencing" in a Draft with no approver. Its reviewer runs
    the full suite (:105), against AGENTS.md:74-75, :84-85. Every milestone it
    orders is completed.
19. **low, stale.** E2E-Orchestration-SDK-Testing-Design.md:206 says
    "M17 (budget). Blocked on gap 1", but M20 closed gaps 1-3
    (milestones/ah-workflow-commands.milestones.org:4039-4043).

### Rejected by the checker

- Backlog-Remedies.md § "The low-backlog condition": the claim was that the
  hunt's own sessions clear the alert and lock it out for 7 days. The model's
  arithmetic defeats it. Every supply counts running sessions, and compute
  counts them in full (Balance-Model.md:96-98, :121). A hunt that fills the
  room brings cover to about 1.0, short of the 1.2 clear threshold
  (Backlog-Remedies.md:367-368). A narrower edge remains: a clear as
  `room_gone` (:240) has no "no hunt running" exception, unlike Away-Hours'
  `capacity_gone`. It was not filed.

### Additions to existing records (not filed here)

- `issues/2026-11-27-the-fleet-balance-and-fleet-capacity-config-keys-cannot-be-written-under-the-fleet-array.org`:
  `[fleet-balance]` is host-scope only (specs/Configuration.md:3780-3786). So
  it cannot hold the per-workspace `fleet.balance.hunt.enabled` that
  Backlog-Remedies.md:131-134 sets in `.agents/config.toml`.

## Could not check

- Runtime behaviour of anything: light mode, no builds or tests. Includes
  `run.sh` and the SC15 CI job, `nix build .#sc15-base` (`nix/` and
  `flake.nix` were not read), and whether `ah branch show <cleanup-token>`
  errors or returns null.
- `platform/specs/Platform-Analytics.milestones.org` (submodule not checked
  out).
- `milestones/2026-11-30-Issue-Records-To-PM-Repository.milestones.org`, which
  the platform-pm plan cites and which is absent at 85225edc.
- External documents named by the specs: reprobuild-specs'
  Sovereign-CI-Fleet-And-GOSTI-Substrate, vivafolio, metacraft-dev-guidelines
  policies, and the branch setup of agent-harbor-pm and platform-pm.
- The CV12 research document (exists at HEAD; not read).
- docs/research/Beads-Issue-Tracker-Comparison.md beyond confirming it exists.
- Whether the proposed max-flow inference assignment (☐ 2026-11-30) can cap a
  pool's inference at its own backlog, which would make `cover` ≥ 1 always.
