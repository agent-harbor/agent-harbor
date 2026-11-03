# Vault Accounts and Their Credentials: Migration and Verification

> **Status:** ☐ Approved 2026-10-27 (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2); implemented (phase 1:
> step 4's publication of the custodian's held entries; phase 3, 2026-10-27:
> every step, verified end to end as Verification 7 describes, with each
> step interrupted and run again and the whole sequence run twice; step 7
> as `pull` and then `sync` on each workstation, see
> [Vault-Account-Credentials.md § Implementation notes (phase 3)](Vault-Account-Credentials.md#implementation-notes-phase-3)).
> Verification 2 is covered in part: the proxy's use of the limit view (a
> limit another device met, load across devices, a stale view, expired
> reports) and the custodian's sync that writes it; not a workstation's own
> `load` reports, which are not implemented
> ([Operations § Implementation (phase 3)](Vault-Account-Credentials-Operations.md#implementation-phase-3)).
> Part of [Vault-Account-Credentials.md](Vault-Account-Credentials.md). It
> replaces
> [Vault-Account-Registry.md § Migration of the current deployment](Vault-Account-Registry.md#migration-of-the-current-deployment)
> (Q91) and extends its
> [§ Verification](Vault-Account-Registry.md#verification).

## Migration of the current deployment (Q91)

Serves: VAR-AREQ1, VAR-AREQ2.

The deployment is the approved design's: a proxy host whose `serve-remote`
serves a separate store (the custodian, its own vault device); three Codex
ChatGPT logins in that store, held through holder records written by hand
or by adoption (Q80); a Codex login on the Free plan that nothing holds; the proxy
host's agy (Google) login; workstations enrolled in the same vault.

Every step signs in nowhere, deletes no secret before step 10, moves no key
file, and can be run again; an interrupted step is resumed by running it
again. The custodian goes first, so that its accounts and credentials exist
before any workstation of this release looks for a login to claim.

1. **Upgrade** `ah` and `llm-api-proxy` on the proxy host. Workstations of
   the older release keep working: they read account entries as holder
   tombstones (Q83).
2. **Keep the custodian store** where it is (Q74).
3. **Set up the unattended sync** on the custodian (Q75; Open Question 4,
   resolved: Option A, the passphrase as the systemd encrypted credential
   `agent-harbor.vault-passphrase`). Until it runs, the sync is run by hand
   as the proxy's user.
4. **First sync on the custodian.** For each login in its store, it reads
   the identity from the login's own claims (the `id_token` of a Codex
   login, Q82) and:
   - **records each login as an account with one credential**, under its
     current name. Logins of different identities stay separate accounts.
     Logins found to share an identity also stay separate accounts, each
     listed with `identity_shared_with` naming the others, until the
     operator merges them (step 7; Q82 rule 5): nothing is merged
     automatically. A login without a readable identity is an account of
     its own with `identity.source = "unknown"`; its identity is set at its
     first refresh that returns one, and a shared identity found then is
     reported the same way;
   - records, for each of the three held Codex logins, a credential entry
     held by the custodian with `serves = "llm-proxy"`, `minted_by =
"migration"`, `minted_at` and `holder.since` from its holder record,
     `family_sha256` from its current refresh token and
     `handed_over_refresh_token_sha256` kept, and its first status object;
     the account entry replaces the holder tombstone, or the sealed copy
     from before Q59 under a hand-written holder record (Q76, Q78);
   - records the **Free login** as an account with one credential held by
     the custodian with `serves = "device"`: listed, not served (Open
     Question 2, resolved: Option A). When the vault holds a sealed copy
     of it from before Q59, it stays `unclaimed` until step 6;
   - records the **agy login** as an account whose one credential is
     reusable (`google-oauth`) and primary, so the account entry stays its
     sealed credential envelope; it syncs to every device as other Google
     logins do (Open Question 3, resolved: Option A). If it was never
     pushed, this sync seals it;
   - reports each account and credential with its outcome, and every
     shared identity it finds.

   The key files stay where they are; the local registry records each
   credential's `key_path`.

5. **Adopt the Codex logins not yet held**: `ah credentials push
--include-rotating --account codex:<name>` on the custodian (Q80),
   which records each as a credential (Q92). One already recorded is
   reported `already held here`.
6. **The Free login**, if `unclaimed`: `ah credentials push --account
codex:<name>` on the custodian claims it with `serves = "device"`.
7. **Upgrade every workstation**, then `ah credentials pull` or the
   daemon's background sync. On each workstation:
   - a rotating login it signed in itself, under the name of an account
     the vault lists and with that account's identity, is recorded as a
     **second credential** of that account held by the workstation
     (`serves = "device"`, `minted_by = "migration"`), with no new
     sign-in: the workstation and the proxy then use the account at once
     with separate token families. Under the same name with another
     identity it is `account_name_taken`, as approved; under another name
     with the identity of a listed account it is recorded as an account
     of its own and reported `identity_shared_with` (Q82 rule 5);
   - a rotating login it **materialized from a sealed copy before Q59**
     (its sync ledger records the object it came from) or whose refresh
     token hash is recorded in the account is a copy: it is retired as
     today, never recorded as a credential;
   - a rotating login whose origin the ledger does not record (a lost
     ledger) is listed `unclaimed` and recorded only when the operator
     claims it there (`push --account`, with the claim prompt of Q69);
   - while a custodian exists, the workstation never claims a sealed copy
     from before Q59 (Open Question 6, resolved: Option A).
8. **Merge what the operator confirms.** For each pair the earlier steps
   reported with `identity_shared_with`, the operator decides whether they
   are one account and, if so, runs `ah credentials merge <ACCOUNT> --into
<ACCOUNT>` on any device (Q82 rule 5). A merge rewrites vault entries and
   local registries only, never a key file; the proxy keeps serving each
   login under its old name through the alias. Expected for the current
   deployment: no pair, since its three Codex logins and the Free login
   are four accounts with one credential each.
9. **Verify** on a workstation: `ah credentials list --json` shows each
   Codex account with its credentials (the custodian's `held`, `serves =
"llm-proxy"`, and the workstation's own, if any), the Free account with
   its unserved credential, the agy account with one reusable credential,
   no account `in_vault: false`, and no account with a non-empty
   `identity_shared_with` the operator has not decided on; `ah servers
proxy status` shows the same held logins; a remote-mode
   `ah codex --account <name>` launch is served.
10. **Clean up** when step 9 passes: `ah credentials remove` of the
    retired copies the pulls reported (Q19; Open Question 5, resolved:
    Option A).

Open Question 7 (cancelling a handover the target never takes) stays
undefined, as resolved; no step of this migration starts a handover.

## Verification

Each test runs the real `ah` and `llm-api-proxy` binaries against a real
`ah-rest-server` relay on loopback, with the simulated token, device-code
and userinfo endpoints of
[Remote-LLM-Proxy-Held-Logins.md § Verification](Remote-LLM-Proxy-Held-Logins.md#verification).
The simulated token endpoint implements refresh-token rotation with reuse
detection per token family, and records every refresh token it receives.
Stores play a custodian (with `serve-remote`), workstation A and
workstation B. The approved tests of
[Vault-Account-Registry.md § Verification](Vault-Account-Registry.md#verification)
run per credential; these are added.

1. **VAR-AREQ2: one account on several devices at once.** One simulated
   ChatGPT account. The custodian holds a credential (device-code mint), A
   one (`add`), B one (`mint`). Sessions run concurrently on A, on B and
   through the proxy from a fourth store, each refreshing several times.
   The token endpoint records no refresh token presented by two token
   families and no reuse detection; `list --json` on every store shows one
   account with three credentials, each with its own holder. _Falsifying
   mutation:_ attaching a new credential by copying the custodian's key
   file into A makes the endpoint detect reuse and fails the test.
2. **Limit shared across credentials.** The simulated provider limits the
   account after N requests counted over all its tokens. A request through
   A's credential receives the `429`; within one account-limits sync round
   the proxy no longer selects the account for a new session and B's local
   selection skips it; the proxy's switch chooses another account, never
   another credential of the same one. Live load: two sessions on A and
   one through the proxy count 3 against `max-concurrent-per-account`, on
   the proxy and on A, and a remote-mode session from B is counted once;
   a device that stops reporting counts zero after 30 minutes; a limit
   view older than 15 minutes contributes no load but its limited window
   with a future reset still excludes the account.
3. **Identity.** Minting into an account with a token of another identity
   is refused (`account_identity_mismatch`) and stores nothing; adding a
   login of an existing identity under a new name is refused
   (`account_exists_under_other_name`); a setup token is attached only
   with the assertion; two accounts recorded with unknown identities are
   reported `identity_shared_with` when the identity appears and stay two
   accounts, with separate limits, until `merge`; `merge`, run twice and
   interrupted after each write, ends with one account whose selection,
   policy and limits rows follow the alias; `merge` of two accounts with
   different claimed identities is refused; two ChatGPT workspace members
   (same account id, different user ids) stay two accounts and are never
   reported as shared. _Falsifying mutation:_ merging on detection makes
   the "stay two accounts until `merge`" assertion fail.
4. **No copies.** A token whose hash is any recorded `family_sha256`,
   handed-over hash or `recent_refresh_token_sha256` of the account is
   refused (`refresh_token_shared`), by `add`, `mint` and `import` alike;
   `import` of a rotating login into an account that has a credential is
   refused without a terminal (`import_into_existing_account`) and
   recorded with the confirmation on a terminal, after which the simulated
   provider sees two token families and no reuse.
5. **Retire and remove at both levels.** `retire codex:work-a/laptop` on B:
   A deletes its key file at its next sync, the custodian keeps serving the
   account; `retire codex:work-a` on B: every holder deletes its secret and
   the proxy refuses the account; `remove` of a credential and of an
   account, likewise; confirmation without a terminal refuses without
   `--force`.
6. **Status per credential.** A refresh failure of A's credential shows on
   B as that credential's state while the account stays usable through the
   custodian's; status objects of a former holder are ignored after a
   handover.
7. **Migration.** A fixture of the deployment of § Migration, with two of
   the three Codex logins of one identity and a workstation that signed in
   to that identity itself under the name of one of them, and another that
   pulled a sealed copy before Q59: the steps, run twice and interrupted at
   each step, end in the state of step 9. Before step 8 the three logins
   are three accounts, the two of one identity reported
   `identity_shared_with` each other and nothing merged; after the
   operator's `merge` in step 8 they are two accounts (one with two
   credentials on the custodian). The first workstation's login is
   recorded as a further credential of its account, the copy is retired,
   no request reaches a login endpoint and each adopted login is refreshed
   once.
8. **Older releases.** The previous release's `pull` of an account entry
   with credentials elsewhere materializes nothing and retires its local
   copy of the account's login unless it is the compatibility holder, as
   it does with today's holder tombstone; of an account whose primary
   credential is reusable, materializes it; of an active account without
   credentials, seals nothing over it.
9. **CLI.** Rendering of account and credential lines; the JSON against a
   schema; every selector form, including a label shared by two accounts
   under `<name>/<credential>`.
