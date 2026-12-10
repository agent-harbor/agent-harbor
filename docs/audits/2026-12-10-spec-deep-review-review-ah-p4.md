# Spec deep review review-ah-p4 (2026-12-10)

<!-- cspell:ignore CHAKM RSCI minters falsifiable runelevated devtools Grok SQLCipher passkeys shareable unconfirmed -->

A deep review of eight planned or research specifications that are not yet
implemented, run before work starts on them. Read at `agents` 6f500b6726 and
filed at `agents` e7c6710207. None of the reviewed specs, nor the cited code,
changed between the two commits. Nothing was built or run, and no spec was
edited.

## Method

- **Review.** Two independent reviewers each read a group of specs in full
  and cross-checked them against the specs they link to and against
  `crates/`.
- **Check.** A second pair of readers re-read every cited quote at the
  commit, without the reviewers' reasoning, and upheld, corrected or rejected
  each candidate.
- **File.** Upheld findings are filed as `provisional` issues
  (`ah-lib/guides/Provisional-Issues.md`). The cap for this part is 6; the
  rest are deferred below, ranked.
- **De-duplicate.** Searched `issues/` at the tip, ran `audit-claim check`,
  and claimed each filed finding under area `review-review-ah-p4`.

## Specs reviewed

| Spec                                                           | Status line at the tip    |
| -------------------------------------------------------------- | ------------------------- |
| `specs/Negotiated-Access-Standard.md` (NAS)                    | Approved 2026-12-01 by ZK |
| `specs/Restricted-Sessions-and-Credential-Isolation.md` (RSCI) | Draft                     |
| `specs/Agent-Subscription-Auth.md` (ASA)                       | Draft                     |
| `specs/Hub-Trust.md` (HT)                                      | Proposed 2026-11-09       |
| `specs/Credential-Automation-Discovery.md` (CAD)               | Draft                     |
| `specs/Privileged-Session-Prerequisites.md` (PSP)              | Draft                     |
| `specs/Login-Surface-Lifecycle.md` (LSL)                       | Draft                     |
| `specs/Chat-History-Account-Key-Migration.md` (CHAKM)          | Planned (HBR8)            |

## Filed (upheld by the independent check)

All six are `provisional`: nothing has been demonstrated by a test yet.

| #   | Severity | Kind                              | Issue                                                                                                                                                                                                                                                                                                 |
| --- | -------- | --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | high     | mistake                           | [Negotiated-access tokens delivered by environment variable can be neither refreshed nor re-issued](../../issues/2026-12-10-negotiated-access-tokens-delivered-by-environment-variable-can-be-neither-refreshed-nor-re-issued-so-a-re-run-stock-tool-sends-a-dead-token.org) (NAS § Path B, NS5; DSC) |
| 2   | medium   | design                            | [Hub Trust endorses an enrollment key the untrusted hub generates](../../issues/2026-12-10-hub-trust-endorses-an-enrollment-key-the-untrusted-hub-generates-and-nothing-binds-it-to-the-attested-boot.org) (HT § Executor endorsement; Compute-Remedies § Attestation)                                |
| 3   | medium   | gap                               | [The account-key migration learns only at apply that a newer ah opened the store](../../issues/2026-12-10-the-account-key-migration-learns-only-at-apply-that-a-newer-ah-opened-the-store-and-names-no-way-back.org) (CHAKM §3, §11)                                                                  |
| 4   | medium   | contradiction (awaiting decision) | [PSP forbids RunElevated on the snapshot daemon, while the Sudo Broker is built on it](../../issues/2026-12-10-privileged-session-prerequisites-forbids-runelevated-on-the-snapshot-daemon-while-the-sudo-broker-is-built-on-it.org) (PSP BP-6, §7.1; Sudo-Broker.md; Privileged-Daemon.md)           |
| 5   | medium   | stale                             | [PSP gates Agent Harbor sessions on the per-worktree test snapshot daemon](../../issues/2026-12-10-privileged-session-prerequisites-gates-agent-harbor-sessions-on-the-per-worktree-test-snapshot-daemon.org) (PSP BP-6; Configuration.md; `.agents/config.toml`; FS-Snapshots-Overview.md)           |
| 6   | medium   | mistake                           | [The restricted browser's kiosk lock names the DevTools policy value that leaves DevTools enabled](../../issues/2026-12-10-the-restricted-browser-kiosk-lock-names-the-devtools-policy-value-that-leaves-devtools-enabled.org) (RSCI § Restricted session)                                            |

## Security

Three filed records are security-relevant and carry `:class: security`. Each
is a design or specification defect in a planned spec; none describes a live,
unfixed hole on a hosted server or a live credential or root path in
exploit-ready detail, so all three land.

| #   | Record                      | Built or live at `e7c6710207`                                                                                                                                        | Decision |
| --- | --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------- |
| 2   | Hub Trust enrollment key    | Hub-Trust is Proposed and has no code (no endorsement type, no `verify_executor` request). The hub-generated SVID key is live, and correct while the hub is trusted. | Land     |
| 4   | PSP vs `RunElevated`        | `RunElevated` is shipped (Sudo Broker M7) and token-authorized; PSP has no code. The record is a disagreement between specs, not an exploit.                         | Land     |
| 6   | Kiosk DevTools policy value | RSCI M1 and M2 are planned; no code sets `DeveloperToolsAvailability` or a restricted-browser policy.                                                                | Land     |

## Deferred (ranked)

### Confirmed but over the cap

| #   | Severity                                           | Kind                | Specs                                                            | Finding and the checker's corrections                                                                                                                                                                                                                                                                                                                                                                                                                               |
| --- | -------------------------------------------------- | ------------------- | ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 7   | medium                                             | contradiction + gap | HT § Executors without a TEE; HTRUST-AREQ2                       | (a) A non-TEE managed executor can still be endorsed for `sessions.place` even with `allow-non-tee-managed` off, so it gets a session, contrary to the operator's AREQ2. (b) No endorsement form exists without the `tee` and `report_digest` fields. (c) "Owned executors endorse themselves", but an `ah login --no-sync` host has no vault device key. (d) `pending_endorsement` is in no Remedies lifecycle (low on its own). The exception needs the operator. |
| 8   | medium (high once the M16 GitHub/AWS minters ship) | gap                 | NAS § Path V; CCM GitHub and AWS rows; DSC § Path V              | NAS never says whether a Path V credential minted for a grant includes `hold` entries. Including them lets merges and deletes run with no hold; excluding them leaves them unreachable through the stock tool. The path-selection part overlaps the ah-top-2 claim (CCM:103 vs NAS:217).                                                                                                                                                                            |
| 9   | medium                                             | contradiction       | NAS Summary, Goals and NM4 test; DSC § allow; ILR cancel windows | Under default policy an in-scope write after approval gets `428` and must be re-sent after `runs_at`, though NAS promises "no per-call gate". The 600 s window is approved (APR-AREQ9), so the "no per-call gate" wording and the NM4 test text are the outliers. Writes of class `read` and `local` are exempt.                                                                                                                                                    |
| 10  | medium                                             | contradiction       | PSP BP-6, BP-8, §3, invariant 5; Configuration.md                | The preparation-state key is defined three ways: by entry and target generation, per worktree, or by project/workspace/branch. Configuration.md's digest field list differs from BP-5's. (The BP-5/BP-6 digest conflict itself reconciles.) Overlaps filed issue 5 at PSP 301-304.                                                                                                                                                                                  |
| 11  | medium                                             | gap                 | RSCI privileged tier and disclosure contract                     | No rule says who admits code to the privileged ("first-party/trusted") browser tier or limits what its artifact returns. The disclosure "cannot read your session cookie" is therefore falsifiable even by operator-written code. (Corrected: RSCI never says agent-written code runs privileged.)                                                                                                                                                                  |
| 12  | low (borderline)                                   | gap                 | PSP BP-4, BP-5a                                                  | PSP names no approval authority or key custody on any platform. (Corrected: the "hostile developer-UID process" test belongs to the test-substrate broker; Linux does have passkeys or an admin authority.)                                                                                                                                                                                                                                                         |

### Not sent to the independent check (reviewer-only; unconfirmed)

| #   | Severity | Specs                                        | Finding                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --- | -------- | -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 13  | medium   | LSL; ILR                                     | LSL describes PID-reuse protection (start time, boot id, pidfd), a spawn lock and spawn-on-create. The code records a bare PID (`crates/ah-rest-server/src/handlers/login.rs`), takes no lock, has auto-provisioning off by default, and answers 204, not 409, for a terminal request. A hand-started surface is half-reaped (VNC killed, Chromium left). ILR says spawn-on-view.                                                                                                            |
| 14  | medium   | NAS; DSC                                     | NAS's "vendor-neutral" normative text uses Agent Harbor internals (capability model, "service profile", decision values). Its held-request states differ from DSC's (an expired request gets 403 in NAS but is a new request in DSC). "Fails closed for `write`, `money`" leaves the newer `send`, `publish`, `delete` and `admin` tags uncovered.                                                                                                                                           |
| 15  | medium   | RSCI; ILR                                    | RSCI's reject-with-note needs a terminal `LoginRequest` state that ILR (and the contract types) lack: only `Pending`, `Completed`, `Expired` and `Withdrawn` exist.                                                                                                                                                                                                                                                                                                                          |
| 16  | medium   | ASA; Grok-Build.md; Credential-Automation.md | ASA counts Grok's metered `XAI_API_KEY` as subscription-backed, so Grok is missing from the "hard" rotating list. The supported/planned legend is stale against `credential_capable_variants`.                                                                                                                                                                                                                                                                                               |
| 17  | medium   | DSC; NAS                                     | Agent-proposed rules are labelled approved. DSC's ceiling default is called "approved with DI9" although the DI9 record says it is agent-proposed. An Always exclusion (`outward`/`spend`/`binding`) and NAS:391's tag clause were added two minutes after the approval commit. NAS's token rules are marked "agent-proposed" inside a document "approved as a whole". Same class as `issues/2026-11-29-a-spec-change-approval-outlives-later-commits-that-change-the-spec-it-approved.org`. |
| 18  | low      | CHAKM; HBR8 milestone                        | Decisions with no named person: "a design choice of session-search-mgr" (an agent) for ChatGPT reading, and "operator decision, 2026-10-25" with nobody named. The HBR8 milestone still lists §10 q13/q14 as open, though §7 says it records the decision.                                                                                                                                                                                                                                   |
| 19  | low      | CHAKM §3 step 1                              | Step 1 says both "keep the daemon from starting again until step 9" and "may run again ... until step 8". Noted inside filed issue 3.                                                                                                                                                                                                                                                                                                                                                        |
| 20  | low      | CHAKM §3 step 4, §6; CLI/chat-history.md     | Repair candidates are "status kinds 2 and 3 of HBR7", which no step produces; today those numbers mean other kinds.                                                                                                                                                                                                                                                                                                                                                                          |
| 21  | low      | CHAKM §11 `list`                             | A listing truncated by the page cap returns `state: 'ok'`, which `overlap` accepts as complete. The known accounts are under the caps.                                                                                                                                                                                                                                                                                                                                                       |
| 22  | low      | CAD; Credential-Automation.md                | CAD design implication 1 excludes non-rotating OAuth from shareable credentials, against its own D3 and Credential-Automation.md. Stale line and section pointers; open questions already answered.                                                                                                                                                                                                                                                                                          |
| 23  | low      | NAS (several)                                | NS8 is missing from "ruled on NS1 to NS5 and NS7"; `last_updated` predates the 2026-12-03 approval. Nothing covers a token over the 4 KiB bound. Loopback HTTP has no peer credentials to verify "as the sudo broker verifies its peer". Scope entries are called "caveats" in one place and authority-block entries in another.                                                                                                                                                             |

### Rejected by the independent check

- **CHAKM §6 `.dev` rule always yields `own`.** Rejected: the rule is the
  operator's decision (approved by ZK 2026-12-08). The superseded wording in
  §1, §3 step 4 and §6 row 2 is stale and should be corrected directly by the
  document's owner, not filed.
- **CAD D4 "decision record" has no decider, and decision 2 freezes the old
  surface lifetime.** Rejected: the lifetime wording is stale in a discovery
  document that LSL, ILR and the code already supersede, and
  Credential-Automation.md cites ILR/LSL rather than D4. The wording is a
  candidate for a direct correction.

### Already covered elsewhere (not re-filed)

- RSCI:57-58 says `ah browser` withholds `httpOnly` cookies; covered by
  `issues/2026-12-05-ah-browser-scripts-read-httponly-cookie-values-and-set-cookie-headers-of-the-profile.org`.
- LSL § API owner check; covered by
  `issues/2026-11-30-a-login-requests-owner-is-recorded-as-its-organization-so-any-member-can-drive-another-members-login-surface.org`.
- NAS/CCM Path V selection for a non-N3 vendor; claimed by ah-top-2 (pending
  issue).
- ASA / Claude-Code.md "generated catalog"; claimed by 3p-a.

## What could not be checked

- The `platform/` submodule (private): `Third-Party-Web-Integration.md`, the
  managed-executor sections of the commercial spec, and whatever may define
  Hub-Trust's "platform identity".
- Live vendor behaviour: GitHub token lifetimes and permissions, AWS role
  revocation, xAI billing, whether stock CLIs accept Biscuit-shaped tokens,
  and the §11 page functions against real provider pages.
- Whether the operator's real chat-history stores have already been opened
  by a newer `ah` or converted to SQLCipher, which decides how likely filed
  issue 3 is.
- Running anything: the migration rehearsal, login-surface runtime
  behaviour, and Chromium's policy in the M0 guest. Light mode allows no
  builds or tests.
- External sources cited by CAD (agent source clones kept outside the
  repository, provider documentation), and the out-of-repository
  `ai-restore-sessions` tool that uses the PSP entry today.
