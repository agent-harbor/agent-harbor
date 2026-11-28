<!-- cspell:disable -->

# Filing report: batch ah-b1 (agent-harbor), 2026-11-28

Progress: STAGE A DONE, STAGE B DONE, STAGE C DONE, STAGE D DONE (nothing moved), STAGE E DONE (nothing edited), STAGE F DONE.

## Preflight (A)

- All ten `file_first` findings cite documents under `specs/` of **agent-harbor** (`platform/specs/Public` is a symlink to them). Owner and tracker: `agent-harbor/agent-harbor`, `issues/` on branch `agents`, as in `precedent/filing-report-ah-platform.md`. Visibility checked with `gh repo view`: INTERNAL (not public), viewer permission ADMIN. No private platform specification is quoted or cited.
- Clone: `git clone --filter=blob:none` (full history, sparse checkout of `specs/ issues/ milestones/ ah-lib/ docs/`) at `~/spec-review-filing/ah-b1/work/ah`. Read at tip `061ffb0a03` (the review snapshot was `d99fdcbdc6`).
- Bound: the tracker already held **4** `provisional` records, so 6 places were free under the limit of 10.
- Duplicate search for each finding: `grep -ril -E` over live `issues/`, and `git log origin/agents --diff-filter=D --name-only -- issues` for resolved records. No duplicates. Related records are named in each filed record.

## Counts

| Measure                    | Count                                             |
| -------------------------- | ------------------------------------------------- |
| Findings checked           | 10                                                |
| Holds                      | 4 (6, 7, 8, 9)                                    |
| Holds in part              | 2 (2, 3)                                          |
| Does not hold              | 1 (4)                                             |
| Already fixed or specified | 3 (1, 5, 10)                                      |
| Duplicates                 | 0                                                 |
| Filed as provisional       | 6 (one of them `provisional (awaiting decision)`) |
| Moved to open              | 0                                                 |
| Specs changed              | 0                                                 |
| Plans filed                | 0                                                 |
| Waiting in the ledger      | 0 (6 held findings, 6 free places)                |

**Precision** (held, including held in part, divided by checked): 6/10 = **0.6**. Counting full holds only, it is 4/10 = 0.4. Every held finding was downgraded from the finder's CRITICAL to **medium** by its checker, and two needed their mechanism or reach corrected.

## Verdicts (all in `checks.json`)

| #   | Finding                                                            | Verdict           | Why                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| --- | ------------------------------------------------------------------ | ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | No multi-tenant chat-history storage/encryption contract           | already specified | The operator-approved section `### ☐ Tenant-scoped history (FSA12)` of `Encrypted-Chat-History-Database.md` (added after the snapshot) puts `org_id` and `owner_user_id` at the front of every key, including the sync-state tables, adds an RLS floor and takes the tenant from the credential. It also gives PostgreSQL at-rest encryption and custody, and cross-tenant tests. Left over: stale wording in `Chat-History-Sync-State.md` §§4.2, 6.1 and in `Encrypted-Chat-History-Database.md` §7.1, which is a document correction. |
| 2   | Unauthenticated `/prepare-session` accepts another session's queue | holds in part     | It holds for the `proxy_note` spec, whose compare-and-set claim moves the named session's `proxy-inject` cursor and delivers that session's events to the caller. It does not hold for the bootstrap: the spec's read-only argument is sound there. The attacker is a local process on the loopback-bound managed proxy, not any caller.                                                                                                                                                                                                |
| 3   | Hosted login-mail ingestion is outside the zero-knowledge boundary | holds in part     | It holds as a contradiction: the server seals login mail under `AH_INBOUND_LOGIN_MAIL_KEY`, a key it holds, and opens it for `take`, while the threat model says a compromised server decrypts nothing. It does not hold as written in two places: the bridge does not consume the factor (the client driver does), and the hosted ingress is still planned (Inbound Email M6/M7).                                                                                                                                                      |
| 4   | Hosted flatten replaces the ledger with an empty database          | does not hold     | This is a recorded operator decision: `Database-Promotion-Gates.md` § "Open questions" item 3, "**Resolved 2026-10-25 (operator, accepted recommendation): no PostgreSQL fixtures or import.**" The old rows survive in the renamed database, the reset is only planned, and today's path already drops the database. Reopening it is a question for the operator (below).                                                                                                                                                              |
| 5   | Context-file registered paths are not confined to the task         | already fixed     | `REST-Service/API.md` § "Task Context Files" requires a registered path "below `<workspace>/.ah/`", and `validate_registered_context_file_path` (with tests) enforces it in every mode. Only `Long-Horizon-Task-Execution.md` "Path-traversal safety" leaves the rule out.                                                                                                                                                                                                                                                              |
| 6   | Shared webhook secret routes payloads to the wrong tenant          | holds             | The spec itself says "a webhook may land on the wrong single tenant), never a leak", and `route_to_tenant` returns the first tenant whose secret verifies.                                                                                                                                                                                                                                                                                                                                                                              |
| 7   | Team invitation does not authenticate the invitee's key            | holds             | "An existing member's client fetches the new member's public key and wraps the Team Key to it." The fingerprint defence is specified for devices only.                                                                                                                                                                                                                                                                                                                                                                                  |
| 8   | PITR rewinds the fencing authority                                 | holds             | The §3 runbook reconciles cloud resources only. Shard epochs and tombstones are restored while executors keep their own copies of them.                                                                                                                                                                                                                                                                                                                                                                                                 |
| 9   | Agent-authored feedback HTML can manufacture a human response      | holds             | A validated `ah.feedback.submit` goes straight to `/respond`, and `respondedBy` names the viewing user. The WebUI code has no confirmation step.                                                                                                                                                                                                                                                                                                                                                                                        |
| 10  | Missing auth config silently becomes an anonymous service          | already fixed     | `ah server start` refuses a non-loopback REST bind without auth (`runtime.rs` line 2017, "refusing to bind unauthenticated daemon REST to non-loopback host"), and hosted mode requires `AH_JWT_SECRET`. The audit's "No startup WARN is logged" is stale.                                                                                                                                                                                                                                                                              |

Each checker was a fresh sub-agent with only its finding's text and citations, two at a time, in two dedicated worktrees (removed afterwards). I re-read every quote I relayed with `grep -n` at `061ffb0a03`.

## Records (C), all on `agents` of agent-harbor and pushed (fast-forward `061ffb0a0..70aaa87ea`)

| #   | Commit      | File (`issues/`)                                                                                                              | Status                          |
| --- | ----------- | ----------------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| 6   | `30efb02e8` | `2026-11-28-a-webhook-secret-shared-by-two-tenants-delivers-one-tenants-forge-payload-to-the-other.org`                       | provisional                     |
| 2   | `18b383515` | `2026-11-28-an-unauthenticated-prepare-session-call-can-take-another-sessions-notifications-through-its-proxy-note.org`       | provisional                     |
| 8   | `3747c6368` | `2026-11-28-a-database-restore-rewinds-shard-epochs-and-retirement-tombstones-that-executors-fence-against.org`               | provisional                     |
| 7   | `a7a900cce` | `2026-11-28-adding-a-team-member-wraps-the-team-key-to-a-server-supplied-public-key-that-nothing-authenticates.org`           | provisional                     |
| 3   | `1be523ecb` | `2026-11-28-the-login-mailbox-gives-the-server-a-fresh-sign-in-factor-that-the-zero-knowledge-threat-model-does-not-name.org` | provisional (awaiting decision) |
| 9   | `70aaa87ea` | `2026-11-28-agent-authored-feedback-html-can-submit-a-response-recorded-as-the-viewing-users-answer.org`                      | provisional                     |

- **`ah lint`** (0.6.17-dev) reports exactly one error per record, `Invalid :status: 'provisional'`. The linter does not have that status yet; this is the known planned change in `Issue-Files.md` § "☐ The `provisional` state", and the 4 existing provisional records fail the same way. With the status changed to `open` in a scratch copy, all 6 pass with no findings.
- **Pre-push gate:** `repro check --mode pre-push` could not run in the standalone clone (exit 2: "push target is not the manifest-agreed remote", and the sibling checkout `reprobuild-llm-agent-packages` is missing). The commits change only `issues/`, no hook is installed in the clone, and no `--no-verify` was used. The push was a plain fast-forward, as in the precedent.
- Commits are path-limited (`git commit --only`), Conventional Commits with bodies, GPG-signed by the clone's configured identity, and carry no attribution trailer.
- Total provisional records in the tracker are now 10, so the bound is reached.

## Confirmation (D) and spec changes (E)

None of the held findings can be settled by a search or comparison over the documents. Five need an attack-shaped test against running software (webhook routing, proxy registration, restore fencing, team-key wrapping, feedback submission). Each record's `* Confirmation` gives the test, its assertions, a control, and where it belongs. Because each test would demonstrate a security weakness, the records say it stays private until the fix ships. Finding 3 is a semantic contradiction that no program can detect. It is filed `provisional (awaiting decision)` with a `* Decision needed`. Nothing moved to `open`, so stage E edited no spec and filed no plan.

**Proposed amendments** (not made: the findings are not `open`, or are below the bar):

- `Long-Horizon-Task-Execution.md` "Path-traversal safety" and the `ContextFile.path` row should state that a registered path must resolve inside the task workspace's `.ah/` and is rejected at creation otherwise. The non-hosted part of `REST-Service/API.md` § "Task Context Files" should say the same (finding 5).
- `Chat-History-Sync-State.md` §4.2 (tables without `org_id`/`owner_user_id`) and §6.1 ("SQLite only") should be aligned with FSA12. `Encrypted-Chat-History-Database.md` §7.1 still describes the blanket `501` refusal (finding 1).
- `Credentials-Integration-Audit.md` §2.1 and §8 should drop the "No startup WARN is logged" gap and state the fail-closed non-loopback refusal and the hosted JWT requirement (finding 10).
- `Forge-CI-Provider-Contracts.md` should drop "never a leak" whichever fix is chosen (finding 6).

## What only a live run or an operator decision can settle

- Live runs: the five attack-shaped tests named in the records. They need `ah-rest-server` and `llm-api-proxy` integration tests, the `ah-m8-faults-check` scenarios, the vault team-sharing tests and a WebUI test, none of which were built here. For finding 7, a run would also show whether team sharing is implemented at all; if it is not, the record becomes `provisional (awaiting decision)`.
- Code the checkers did not read, which could defeat a record: `resolve_plugin_webhook_secrets` (shared secrets might be refused at configuration time, finding 6), `NoteInjector::new` (it might check ownership, finding 2), and whether `operation_id` comes from a database sequence a restore could reissue (finding 8).
- Operator decisions:
  - Finding 3: disclose hosted login-mail custody as an exception to the zero-knowledge claim, or keep the claim by opening login mail only on a holder the user controls.
  - Finding 4: whether a flatten against a populated hosted database should be fenced or refused before hosted deployments hold live control-plane state. It is not filed, because the 2026-10-25 decision covers it.
- The bound is reached (10 provisional records). The next batch for agent-harbor waits until records are confirmed or closed.

## Files

`checks.json` (all ten verdicts with quotes and filing commits), `ledger-waiting.json` (empty), `friction-notes-ah-b1.md` (6 entries), and the clone at `work/ah` (kept, sparse; delete when no longer needed).
