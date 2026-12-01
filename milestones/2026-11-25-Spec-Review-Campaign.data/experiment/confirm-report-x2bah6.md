<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: spec-review batch x2bah6 (agent-harbor)

Date: 2026-11-29. All ten `file_first` findings were checked. The 273 `deferred` findings were not touched.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (Stage A)

- Owners:
  - Every cited agent-harbor spec is in `agent-harbor/agent-harbor` (INTERNAL). That includes "Platform Sync", which is `specs/Platform-Login-and-Credential-Sync.md`.
  - `Platform-Architecture-Map.md` and `Enterprise-Control-Plane.md` are in `agent-harbor/platform` (INTERNAL).
  - Records go to `agent-harbor/issues/` on `agents` (org format), following `precedent/filing-report-ah-platform.md` and sibling batch ah-b4.
  - `agent-harbor-pm` (PRIVATE) was searched too.
  - Nothing was written to a public repository. `agent-harbor-public` was not touched.
- Push access: ADMIN on all three repositories.
- Clones: blobless with full history (`is-shallow-repository` = false), under `work/`.
- Archive search: every historical issue blob was searched with `git cat-file --batch`. That is 3082 blobs in agent-harbor, 72 in platform and 278 in agent-harbor-pm.
- Bound: the bound was full before the batch started.
  - agent-harbor `issues/` held 11 `provisional` records: 10 waiting for a test and 1 `awaiting decision`.
  - platform held 10.
  - So nothing could be filed `provisional`. Only findings that a comparison demonstrates were filed, straight to `open`.

## Findings (Stage B)

Each check was done by a fresh sub-agent, at most two at a time, each with its own git worktree. Each got only the finding's text and its citations (the `check.md` template filled in). Raw verdicts are in `checks-raw/`, and all verdicts are in `checks.json`. I settled F07 by a measurement and F10 by comparing it with an existing checked record.

| ID  | Cluster                          | Finding (short)                                                         | Verdict                              | Outcome                                                                                                                                                                                                        |
| --- | -------------------------------- | ----------------------------------------------------------------------- | ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F01 | credential-sync-and-minting      | Storage selects the vault by an org claim that human tokens never carry | **holds** (contradiction, medium)    | filed **open**                                                                                                                                                                                                 |
| F02 | credential-vault-core            | A proxy compromise becomes a whole-vault compromise                     | **already specified: reviewer miss** | not filed. Vault-Account-Registry § Q75 states this cost, and Open Question 4 records the operator accepting it (2026-10-26)                                                                                   |
| F03 | durability-ha                    | Hosted PostgreSQL lineage reset discards the live DB                    | **does not hold**                    | not filed. DBISO-AREQ17 never mentions PostgreSQL. Database-Promotion-Gates § Open questions item 3 records the operator decision of 2026-10-25 that hosted import is out of scope                             |
| F04 | llm-request-capture-active-proxy | A capture probe cannot establish the egress invariant                   | **already specified: reviewer miss** | not filed. Third-Party-Web-Integration host-execution confinement and Sandbox-Profiles `third_party_native_minimal_v1` already require default-deny, brokered-only egress. Native routing is fail-closed today |
| F05 | remote-llm-proxy                 | A shared proxy gives cross-tenant credential use                        | **does not hold**                    | not filed. Remote-LLM-Proxy Non-goals exclude untrusted tenants. Introspection already returns `unknown` for another org's token, and a test covers it                                                         |
| F06 | sensitive-data-protection        | Session content routes keep the tenant-zero path                        | **holds in part** (design, medium)   | filed **open** (with F08)                                                                                                                                                                                      |
| F07 | session-core                     | No session event validates against the schema                           | **already fixed**                    | duplicate of a record filed today. Fixed by `23d47e35ec`. Measured: jsonschema 4.26.0 rejects `hostExited`/`hostStarted` under the snapshot schema and accepts both at `agents`                                |
| F08 | session-import-search-archive    | Raw AHR via `/recording` bypasses the search controls                   | **holds in part** (design, medium)   | duplicate of F06 in this batch, merged into one record                                                                                                                                                         |
| F09 | usage-limits-and-telemetry       | Org/team DB layers can send host secrets as OTel headers                | **holds** (design, medium)           | **waiting** in `ledger-waiting.json`: it needs a run, and the tracker is at the bound                                                                                                                          |
| F10 | credential-sync-and-minting      | Org escrow is offered the personal identity root                        | **holds**                            | **duplicate**: dated evidence added to the existing `2026-11-29-organizational-escrow-wraps-the-whole-umk-…org` (open, awaiting decision)                                                                      |

What the checks changed:

- **F01:** the identity citation now points at its normative source, ECP § 1.2. The checker also found the code path that the specs do not describe. The device and PKCE login put the oldest active membership into `tenant_id`, and `ah-vault-sync` takes the realm from it.
- **F06/F08:**
  - The trigger is now another local user or a browser-reachable caller. Same-user malware can already read the unsealed `.ahr` files (SDS4 sealing is outstanding), and sandboxed agents are refused by the session listener.
  - The exclusion is written in the specs but has no owner decision and no plan.
  - F06's checker rated it high and F08's rated it medium. The record takes medium.

## Numbers

| Measure                | Count                                                                                       |
| ---------------------- | ------------------------------------------------------------------------------------------- |
| Checked                | 10                                                                                          |
| Held                   | 3 (F01, F09, F10)                                                                           |
| Held in part           | 2 (F06, F08)                                                                                |
| Rejected               | 4: F03 and F05 do not hold; F02 and F04 are `already specified: reviewer miss`              |
| Already fixed          | 1 (F07)                                                                                     |
| Duplicates             | 3: F07 and F10 match existing records; F08 matches F06                                      |
| Filed as provisional   | 0 (the bound was reached)                                                                   |
| Filed or moved to open | 2 records (F01; F06 with F08), filed `open` directly because a comparison demonstrates each |
| Specs changed          | 1 commit                                                                                    |
| Plans filed            | 0. The gap is planned in the open record (below)                                            |
| Waiting in the ledger  | 2: F09, and the platform code half of F01                                                   |

Precision (held, in full or in part, divided by checked) is **5/10 = 0.5**. It is 6/10 if F07, true at the snapshot and fixed since, counts as held. No finding was filed as a new defect without a demonstration.

## Commits (all on agent-harbor `agents`, pushed and verified with `git ls-remote`)

- **`029348ea69`** `docs(issues): record the vault-selection contradiction and the open session content routes`. It contains:
  - `issues/2026-11-29-hosted-vault-storage-selects-the-vault-by-an-organization-claim-that-the-normative-identity-contract-says-no-human-token-carries.org` (F01, open)
  - `issues/2026-11-29-a-sessions-events-conversation-and-recording-routes-serve-its-transcript-on-the-unauthenticated-tenant-zero-path-while-sds5-says-http-callers-are-closed-out.org` (F06+F08, open)
  - the dated addendum to `issues/2026-11-29-organizational-escrow-wraps-the-whole-umk-…org` (F10)
- **`21c5cad48d`** `docs(fleet-session-archive): leave the session route classifier to SDS`. This is the spec change (Stage E, duplication case). `Fleet-Session-Archive.md` § 4 no longer restates which session routes are not data endpoints. The SDS5 classifier owns that rule. Front matter stays `status: Draft`.
  - **Gap record:** the F06/F08 record above. Its `* Expected` plans the classifier change, and its `* Confirmation` holds the test.

Stage D demonstrations are in each record's `* Evidence`: the literal `git grep` command and its output, re-run before the push. `ah lint` (0.6.17-dev) passed on all three records.

## Proposed amendments (not made; not confident the design choice is mine)

1. **F01**, `Platform-Login-and-Credential-Sync.md` § "Hosted vault storage":
   - The request carries a vault selector: personal, or a named organization, for example a path segment under `/api/v1/vault/`.
   - The server resolves the selector against the live `org_members` row and that organization's `access_epoch`. No token claim selects the vault, and nothing falls back to the personal vault.
   - Where the selector travels is open: a path segment, a header, or the session's `acting_org_id`.
2. **F06/F08**, `Sensitive-Data-Sources.md` SDS5 _Data endpoints_:
   - Classify `/events`, `/conversation`, `/recording` (all formats) and `llm-traffic` as `session-history` data endpoints, each charged as one transcript.
   - Require a step-up for the unmaskable `?format=ahr` download.
   - Drop the "Current state" sentence.
   - `LLM-Traffic-Visualizer.md` "Decided: they are not data endpoints" then points at the classifier. That undated "Decided" conflicts with SDS-AREQ1 and SDS-AREQ5, and the CLI's and terminal view's credentials have to come first.

## What only a live run or an operator decision can settle

- **F01:** the platform test in the record's `* Confirmation`: a two-organization user pushes to the second organization's vault, and removal is refused, not redirected. The operator also decides where the vault selector travels.
- **F06/F08:** the attack-shaped loopback test in the record: the three routes without a credential return 401, and with a credential the reads are charged, masked and audited. The operator decides the order in which the routes' consumers (terminal view, `ah agent replay`, WebUI) get data credentials.
- **F09 (waiting):** the canary-header test in `ledger-waiting.json`. Also whether a hosted REST executor ever serves root sessions of more than one organization.
- **F10:** the existing record's `* Decision needed`: whether escrow recovers the whole UMK or only the organization's own keys.
- **Bound:** the trackers stay full until a confirmation pass runs over the 10 provisional records in agent-harbor and the 10 in platform.

## Landing and gates

- Both pushes were plain fast-forwards after a rebase onto the moving `agents`.
- `repro check --mode pre-push` printed "not a workspace; nothing to enforce … pre-push gate is a no-op". **No pre-push gate actually ran.** No hook was installed, and `--no-verify` was not used. Both commits are docs-only.
- `prettier`, `markdownlint` and `lychee` were not run (not installed).
- No commit carries a trailer.

## Housekeeping

- Clones stay in `work/` (`ah`, `platform`, `pm`, plus the archive dumps in `work/archive/`). The checker worktrees were removed.
- No online review was run. No checker was given the answers or another finding.
- Friction notes are in `friction-notes-x2bah6.md`.
