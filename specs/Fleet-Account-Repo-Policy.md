---
title: Fleet Account↔Repository-Class Policy — Account-Centric Sugar over RAR
status: Approved (operator, 2026-10-31)
last_updated: 2026-10-31
---

# Fleet Account↔Repository-Class Policy — Account-Centric Sugar over RAR

An operator fleet wants account↔repository assignments stated **once, fleet-wide**, by repository
_attribute_: "this account only in open-source repositories". The machinery for that exists: the
repository-scoped routing of RAR1–RAR6 ([Credentials-Management.md](Credentials-Management.md),
§"Repository-Scoped Provider and Account Routing & Restrictions"), the trusted configuration layers
(DB Org, DB Team, DB Workspace, DB Repo, User, System, enrolled workspace manifest), and the
`classification` / `organization` / `tags` attributes. What is missing is:

1. an **account-centric** way to state the restriction (today it is stated per repository or per
   routing rule);
2. a **dead-simple set/inspect CLI** for humans and agents;
3. **fleet-wide authoring** into the DB layers served from HMS;
4. **classification derivation** from public remote visibility, so repositories need no tags.

This document specifies those four things as **sugar**. It does not reinvent RAR, and it does not
widen any access RAR already denies. Mechanism proposals that change the RAR schema are marked
**PROPOSAL** and need the RAR owner's acceptance before implementation.

## Coordination status

- **Operator approval, 2026-10-31.** The operator approved this spec and cleared FP3, which adds
  the P1 stored form to the configuration schema and registers it with the policy floor. Those two
  pieces sit in the RAR owner's code. They are recorded below as a proposal for that owner to
  adopt or reshape ([Proposal to the RAR owner](#proposal-to-the-rar-owner-fp3)); RAR2's text
  is still theirs to write.
- Owner of [Credentials-Management.md](Credentials-Management.md) and RAR1–RAR6: the
  credential-acquisition campaign. **This spec does not edit that file.** The operator's brief asked
  for a new section there. This document is a separate spec so the owner's text stays as they wrote
  it; the owner can adopt a pointer or move the section in.
- A coordination message went to the credential-acquisition session on 2026-10-28 with two questions.
  Its reply (the owner's view, not operator approval) is recorded in §Owner view. Both answers are
  **accepted in principle as PROPOSALS**: they take effect only when the RAR owner writes them into
  RAR2 and the operator approves the spec.
- The entitlement and model-access design this composes with is the MAS spec (the account selection
  and entitlement design, `MAS-AREQ1`..`MAS-AREQ6` and the OD table). **It is proposed and pending
  operator approval**, and its invariant numbers are not stable. This spec cites them by name only.
- The subscription model ([Subscription-Model.md](Subscription-Model.md)) is the other input. An
  account's subscription carries its default repository-class policy, and its surfaces inherit it
  (a universal-X subscription's grok and cursor surfaces share the account's policy).

## Terms

- **Account label.** The stable name of an AH credential account (`work`, `personal`, `company-a`).
  It is a policy key: the sugar writes it, RAR matches on it, and it must not be renamed casually.
- **Repository class.** The effective `classification` of a repository, one of `open-source`,
  `personal`, `proprietary`, or _unclassified_ when no trusted source gives one.
- **Deny-elsewhere.** An account policy that admits the account only where its stated attributes
  match. Every other governed repository is excluded for that account, _including unclassified
  repositories_. "Allowed in open-source" is not the same statement; the sugar must not produce it.
- **Admission.** `Admitted(X, r)`: account `X` may see code from repository `r`.

## Semantics (the single source of truth for the compiler)

An account policy `P(X)` is a conjunction of optional dimensions. An omitted dimension is
unrestricted (⊤) at that layer:

- `allowed-classifications` = C: `Admitted` requires `class(r) ∈ C`. An unclassified `r` fails it.
- `allowed-organizations` = O: `Admitted` requires `organization(r) ∈ O`.
- `allowed-tags` = T: `Admitted` requires `tags(r) ∩ T ≠ ∅`.
- `allowed-repos` / `denied-repos`: explicit repository ids, allow or deny.

The dimensions AND together. Layers compose by intersection, as RAR already does, so no layer can
widen what another denies.

Worked case (operator's stated example): `account work allowed-classifications = [open-source]`
gives `Admitted(work, r) ⇔ class(r) = open-source`. A proprietary repository, a personal repository,
and an unclassified repository are all excluded for `work`. Other accounts are not touched.

## The compile target

The sugar must write **only the named account's** policy. It must not write other accounts'
allow-lists, which rules out the obvious compilation.

- RAR's `[[credentials.routing.rules]]` express **allow-lists per repository class**
  (`allowed-accounts`). To admit `work` only in open-source, you would list `work` on open-source
  repositories, which also removes every other account from them. That silently narrows other
  accounts, which the operator did not ask for.
- Enumerating the complement (every other account listed on every other class) goes stale when an
  account or class is added. It also **fails open** on unclassified repositories, because an
  unmatched repository has no rule (`default-unmatched-policy = "allow"` by default).

**PROPOSAL P1 (stored form): a per-account table in a trusted layer.** The operator's statement is
stored account-centric, and nothing else is stored:

```toml
# Written by `ah policy account work set --only open-source --scope org`
[credentials.account-policy.work]
allowed-classifications = ["open-source"]
# unset dimensions are unrestricted; an unclassified repository fails any set classification
```

**PROPOSAL P2 (the enforcement form): an explicit `denied-accounts` field, owner-accepted in
principle.** The resolver materializes each account's policy into a per-repository denied set at
resolve time: `X ∈ denied(r)` iff `X`'s policy excludes `r`. The denied set is then enforced like any
RAR field. The owner's conditions, adopted as requirements:

- **Set semantics.** The effective set is `allowed-accounts` minus `denied-accounts`. An omitted
  `denied-accounts` means the **empty** set, not unrestricted. This is the opposite of
  `allowed-accounts`, where omitted means ⊤ (see RAR2's layering text in
  [Credentials-Management.md](Credentials-Management.md)).
- **Monotonic.** Across layers the denied sets combine by **union**. In-tree
  `.agents/config.toml` may only add denies, never remove one from an outer layer. It uses the same
  `SecurityCriticalKey` treatment as `allowed-accounts`.
- **Deny wins.** A deny beats `allowed-accounts`, `preferred-accounts`, session affinity, and an
  explicit `--account`. An explicit `--account` naming a denied account is **refused with the
  reason**. Unlike MAS's operator-override design, nothing overrides a deny.
- **Both selection sites.** The deny is evaluated by the local launcher **and** by the proxy host
  (the remote LLM proxy). The proxy's request type rejects unknown fields today, so the deny needs
  the capability advertisement from the MAS proxy design. A capture-session request carries either
  the denied set or the already-filtered candidate list.
- **No repository names to the proxy.** Denied sets carry opaque class ids, as the `allowed-accounts`
  sets already do.
- **Why an explicit field, not a complement.** A resolve-time complement over the account registry
  would make a newly added account either silently allowed or silently denied depending on which
  form is picked. Under P1 a new account has **no policy until one is set**, so it behaves exactly as
  today (unrestricted). `ah policy show` lists accounts that have no policy so the gap is visible.

The sugar therefore never admits an account. It only adds denies, so INV-1 holds by construction.

## Storage and fleet-wide authoring

- The policy is authored into a **DB layer**: Org, Team, Workspace, or Repo, served from HMS. Every
  device or agent that composes that layer receives it. There are no per-device files.
- **`user` scope** writes the User layer on that device only. It is not fleet-wide and the CLI says
  so in its output.
- Writing to **Org or Team** requires the admin authorization of the `ah team` / org admin paths. A
  write from an account without it is refused. Each write is recorded with the actor, the scope, the
  previous value and the new value.
- Writes are **idempotent**. Setting an identical policy returns `unchanged` and writes nothing.

## CLI

**`--scope` is required, with no default.** Every mutating verb refuses to run without an explicit
`--scope org|team|workspace|repo|user`. The refusal names the valid scopes, and with `--json` it is a
structured error. The operator's own usage is `--scope org`.

```text
ah policy account <label> set   --scope <S> [--only <class[,…]>] [--org <slug[,…]>] [--tags <t[,…]>]
                                            [--allow-repo <id>] [--deny-repo <id>] [--json]
ah policy account <label> clear --scope <S> [--json]
ah policy show --scope <S> [--json]
ah credentials resolve --explain [--json]          # effective policy, per checkout, with provenance
```

- `set` echoes the resulting effective rule for that account after the write (`--json` returns it as
  a machine-readable object).
- `show --scope S` prints what layer S holds, not the effective policy. Effective policy is
  `resolve --explain`.
- Every verb accepts `--json` and emits a stable schema, so an agent can set a policy, then verify it
  with `resolve --explain --json`, without parsing prose.

## Classification derivation (R4)

- A repository whose `origin` host is a configured public host (GitHub, GitLab; the host list is
  trusted config) **and** whose host reports it as public is `classification = open-source`.
- The **public flag comes from the host API**, read by HMS through an authenticated trusted sync.
  It is stored in the DB Repo layer with its source and fetch time. It is **never** read from the
  checkout or from `.agents/config.toml`, which would be a spoof path.
- Derivation is an operator-accepted equation: public visibility is taken to mean open-source. The
  spec does not claim a public repository is licensed for open use.
- A higher trusted layer (DB Repo, DB Team, DB Org, User) overrides the derived value.
- `resolve --explain` reports the source of each value: `derived:host-visibility@<fetched_at>`,
  `db-repo`, `user`, and so on.
- **Staleness fails closed.** A derived value older than the configured TTL becomes unclassified. A
  repository that goes private therefore loses `open-source` at the next refresh, and deny-elsewhere
  excludes it from an open-source-only account immediately after that.
- **Cached with an as-of time.** The derived fact is cached with its fetch time, like the
  entitlement fact in the MAS design. Every consumer reads the as-of time, so a stale value is visible
  rather than trusted.
- **An unreadable remote counts as unclassified.** No network, no host credential, or an unknown host
  all produce `unclassified`, never a guess.

## Interaction with the admission pipeline

The deny and classification filters run **before** the entitlement and model-access stages of the MAS
design, and they only remove candidates. No MAS scoring, reserve, hold or bench weight may re-admit a
denied account. The pipeline order is:

1. classification derivation and trusted-layer resolution (this spec);
2. deny and classification filter, producing reasons for every removed account;
3. entitlement and model-access stages (MAS, pending approval);
4. scoring, reserve, hold and bench (MAS, pending approval).

A subscription's default policy (see §Coordination status) is one input to stage 2, applied to the
account label and inherited by its surfaces.

## Owner view (credential-acquisition session, 2026-10-28)

The RAR owner's reply is recorded here as their view. It is not operator approval.

- **Q1, `denied-accounts`.** Acceptable in principle, as a monotonic narrowing with the conditions
  adopted in §Compile target (P2).
- **Q2, unclassified under deny-elsewhere.** Yes, treat unclassified as excluded for any account that
  carries an allowed-classifications policy. Fail closed, with the reason shown, as in INV-4 and
  INV-4a.

## Invariants

- **INV-1 Never widens.** For every account and every repository, the admission computed with the
  sugar layers present is a subset of the admission computed without them. Tested as a property.
- **INV-2 Trusted attributes only.** `classification`, `organization` and `tags` are read only from
  trusted sources. An in-tree file cannot claim a class.
- **INV-3 In-tree narrows only.** Existing RAR2 rule, unchanged.
- **INV-4 Deny-elsewhere includes unclassified (owner-accepted, fail closed).** An account with a
  classification policy is never admitted to a repository whose class is unknown. The exclusion is
  **never silent**: it carries a reason (`repo_unclassified`) in `ah credentials status` and the
  dashboard, using the reason vocabulary of MAS-AREQ6 (pending approval).
- **INV-4a No stranded launch.** An interactive launch that would have no admissible account lists
  the excluded accounts with their reasons and offers to classify the repository. The classification
  override is written to the **operator's own** config layer (User or DB Org/Team as the operator
  chooses). It is never read from in-tree config, which can only narrow.
- **INV-5 Writes are authorized and audited.** A fleet-wide write without admin authorization is
  refused and logged.
- **INV-6 Labels are stable.** The sugar refuses to rename an account label, because the policy key
  would otherwise silently detach.

## Tests (hermetic)

- `--scope` is required: no scope is refused with the valid list; each scope writes exactly its
  layer, verified by reading the layer back.
- Deny-elsewhere: `work` with `only open-source` is admitted in an open-source repository and
  excluded in a proprietary, a personal and an unclassified repository; another account is unaffected.
- Compilation property test: for random policies and repositories, `Admitted` with the sugar is a
  subset of `Admitted` without it (INV-1).
- Classification derivation: a public host repository is open-source; the same repository, marked
  private on refresh, is unclassified; an in-tree `classification = "open-source"` does not admit
  anything the trusted layers exclude (INV-2, INV-3).
- DB Org and DB Team fleet-wide composition: a policy written at Org reaches a device that composes
  that Org layer, with no device-local file present.
- Deny semantics (P2): an omitted `denied-accounts` is the empty set; denied sets union across
  layers; an in-tree denial can add but never remove an outer denial; a denied account is refused
  under `preferred-accounts`, session affinity and an explicit `--account`, with the reason.
- Proxy site: a capture request for a denied account is refused at the proxy host too, and the
  denied set carries opaque class ids, never repository names.
- Stage order: a MAS scoring or hold weight cannot re-admit an account the deny filter removed.
- Authorization: a non-admin write to Org is refused and audited.
- Agent JSON round trip: `set --json`, then `resolve --explain --json` returns the same effective
  rule.
- Inspect output shows the effective policy and the provenance of every value.

## Milestones

| ID  | Deliverable                                                                            | Verification (hermetic)                                              |
| --- | -------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| FP0 | This spec; coordination message sent                                                   | Spec committed; open questions answered or recorded as open          |
| FP1 | Pure compiler: `P(X)` + trusted attributes → `Admitted(X, r)`; property test for INV-1 | Unit and property tests; no I/O                                      |
| FP2 | Classification derivation with TTL and fail-closed staleness                           | Tests with a loopback host-API fixture standing in for GitHub/GitLab |
| FP3 | `ah policy` CLI with required `--scope`, `--json`, idempotence                         | CLI tests on a real temp checkout and a real temp layer store        |
| FP4 | DB Org/Team storage served from HMS, admin authorization, audit                        | Integration test against a real HMS test server; non-admin refused   |
| FP5 | `resolve --explain` provenance                                                         | Tests on each provenance source                                      |

FP1 and FP2 do not need the RAR owner's answer for their pure parts. FP3 and later depend on P1.

**Status.** FP1 is implemented (2026-10-29). The stored form is `AccountRepoPolicy` and
`AccountPolicyTable` (`crates/ah-config-types/src/account_policy.rs`, the P1
`[credentials.account-policy.<token>]` table, unknown dimensions refused). The compiler is
`crates/ah-credentials/src/account_policy.rs`: `policy_admits`, the P2 materialization
`denied_accounts` (union across layers, with the excluding layer and a reason code such as
`repo_unclassified`), and the stage-2 filter `filter_candidates`. It reuses RAR's
`RepoMatchSubject` (trusted attributes only), its comparison rules (organization without regard
to case), and the `allowed-accounts` token grammar (`ConfiguredAccount::matches_token`). Property
tests cover INV-1 (filtering never admits a non-candidate; an added layer never widens) and the
classification equation.

FP3 is implemented (2026-10-31) for this device's layers.

- **Schema.** `CredentialsConfig.account_policy` (`[credentials.account-policy]`).
- **Floor keys.** Five templated security-critical keys,
  `credentials.account-policy.*.{allowed-classifications, allowed-organizations, allowed-tags,
allowed-repos, denied-repos}`, matched by `account_policy_key` from `classify_key`.
- **Resolution.** `AccountPolicyResolution::from_layers` folds every layer through `narrow_layer`
  as narrow-only, with provenance.
- **Store.** `config_core::account_policy_store`: idempotent compare-and-swap writes, refusing an
  empty policy and a label that is not a policy token.
- **CLI.** `ah policy account <label> set|clear --scope <S>` and `ah policy show --scope <S>`.
  `--scope` is required with no default, and `--json` is accepted.
- **Scopes.** Only `user` is writable. `org`, `team`, `workspace` and `repo` are refused with
  their reason, because they are HMS database layers (FP4).

**Acceptance case (hermetic).** `acceptance_grok_and_chinese_coding_plans_are_open_source_only`
authors the operator's first policy as a `db-org` layer document. Every Grok account and the
MiniMax, Kimi and Z.ai accounts are then selectable only in an open-source repository. They are
excluded from personal, proprietary and unclassified ones with `classification_not_allowed` or
`repo_unclassified`, and the excluding layer is named. Other accounts are untouched, and the
metacraft universal-X subscription's Cursor surface is restricted with its Grok surface.
`acceptance_policy_cannot_be_lifted_by_a_higher_layer` shows that a permissive user layer and an
in-tree layer cannot lift the org restriction. A mutation admitting unclassified repositories
fails both acceptance tests' guards.

Still to come:

- authoring that layer fleet-wide from the CLI (FP4);
- deriving `open-source` from public remote visibility (FP2);
- wiring the denied set into the launch and proxy selection sites (P2, after the RAR owner's
  RAR2 text);
- `resolve --explain` provenance (FP5);
- `ah accounts add --only` (Account-Onboarding OB4), which writes through the same store.

### Proposal to the RAR owner (FP3)

The credential-acquisition campaign owns the policy floor and RAR. FP3 added the following to
their code, as a proposal to adopt or reshape:

1. **`CredentialsConfig.account_policy`** in `crates/ah-config-types/src/credential_storage.rs`:
   the P1 table, typed as `AccountPolicyTable`, with unknown dimensions refused.
2. **Five floor keys** in `crates/ah-config-types/src/policy_floor.rs`:
   - the four `allowed-*` dimensions as `Monotonicity::Intersection { agent_qualified_tokens:
false }`;
   - `denied-repos` as `Monotonicity::GrowIsTightening`;
   - all five with `AbsentFloor::LowerScopeStands` and `GrantFloor::LatticeOnly`;
   - the closed-key-set test updated from 61 to 66 keys.
3. **The narrow-only fold.** `AccountPolicyResolution::from_layers` passes `may_widen = false` for
   every layer, trusted ones included. The usual `GrowIsTightening` rule would let a may-widen
   layer replace a lower layer's `denied-repos`, so a user file could drop an org's denials.
   Account policy only ever narrows (P2, INV-1), so no layer may lift another's restriction. If
   the owner prefers a dedicated `Monotonicity::Union` lattice, the fold would use it instead.

## Open questions

1. **(RAR owner, answered in principle)** P1 stores the policy per account; P2 enforces it as
   `denied-accounts`. The owner accepts P2 with the conditions above. Still open: the exact RAR2 text.
2. **(RAR owner, answered in principle)** Unclassified repositories are excluded for accounts with a
   classification policy (INV-4). Still open: the exact reason vocabulary, pending MAS-AREQ6.
3. **(Operator)** The public-visibility equation: is "public host repository = open-source" the
   operator's intent, or should derivation require an explicit license signal?
4. **(Operator)** The staleness TTL for derived visibility. The default is not set here.
5. **(Subscription owner)** Whether a subscription's default policy is a fleet-wide DB layer of its
   own, or an attribute of the account. This spec assumes the account.
