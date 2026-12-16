---
title: Subscription Model — Provider Subscriptions, Surfaces and Tiers
status: Draft
last_updated: 2026-10-28
---

<!-- cspell:ignore Serialisation ungranted eesel jetadmin devpack Novita -->

# Subscription Model — Provider Subscriptions, Surfaces and Tiers

Agent Harbor models each coding-agent provider as an `AgentSoftware` (Grok and Cursor are first-class
today) and each stored login as an `Account`. Nothing models the **subscription** that the login
draws on. One real subscription can entitle several provider surfaces (X Premium+ entitles the
Grok web app, and Cursor through X's universal surface), its billing system differs by vendor and by
era (Stripe, Apple, legacy), and its tier and SKU strings change without notice. This spec adds a
`Subscription` entity that owns the entitlements, the tier vocabulary and the parsing rules that keep
a provider API change from silently misreporting an account.

This is a **draft**. It fixes the shape of the model and the resilience rules. Mechanisms (the exact
probe endpoints, field names beyond those observed, the enumeration of valid families) are hypotheses
until the milestones below verify them. Related documents:
[Agent-Subscription-Auth.md](Agent-Subscription-Auth.md) (cross-agent catalog of headless
credentials; a view, not a source of truth),
[Credentials-Management.md](Credentials-Management.md) (account store, plan catalog fixture at its
`entitlements.toml` section), and [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)
(duplicate-account de-duplication, `duplicateOf`).

## Coordination with the running Credentials-Management campaign

[Credentials-Management.md](Credentials-Management.md) is being edited by another campaign and this
spec does **not** edit it. The overlap, and the proposed resolution for that campaign's owner to
accept or reject:

| Overlap                | Credentials-Management today                                                 | This spec proposes                                                                                                                      |
| ---------------------- | ---------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| Plan catalog key       | `(provider, credential_kind, plan_label)` in the `entitlements.toml` fixture | Key the catalog by `(provider_family, tier)` where `tier` is a `Classified<Tier>` from this model; `plan_label` becomes a display alias |
| Plan facts per account | `plan_tier` in `HealthTelemetry` (`crates/ah-credentials/src/types.rs`)      | Replaced by a reference to the account's `Subscription` once SM1 lands; the string survives as the raw tier                             |
| Duplicate accounts     | `duplicateOf` (Credential-Minting-and-Sync.md)                               | Same-provider-user-id observations collapse into one `Subscription`; `duplicateOf` remains the account-level pointer                    |

Until the owner of that campaign accepts a row, this spec's milestones do not change its text.

## Definitions

- **Provider family.** The vendor product line a subscription belongs to: `x`, `grok`, `cursor`,
  `muse`, `meta`, `google`, `kimi-code` (the Kimi Code membership), `moonshot` (the Kimi API
  Platform), `zai` (GLM), `minimax`. A family is not an `AgentSoftware`: one X subscription spans the `x`
  family and surfaces owned by two agents (`grok`, `cursor`).
- **Surface.** One place a subscription is honoured: a web app (`grok.com`), an agent CLI surface
  (`cursor`), or a display surface (`X Premium+` as a badge). X's own model calls these
  `surfaceNames` (`SURFACE_CURSOR`, `SURFACE_DISPLAY`, …). A surface is named by its provider
  verbatim; AH maps the names it knows and keeps the rest.
- **Tier.** The provider's name for the plan level (`SuperGrok Heavy`, `x.premium_plus`,
  `SUBSCRIPTION_TIER_X_PREMIUM_PLUS`). A tier is identified by whichever of display name, SKU or enum
  string the provider exposes; AH stores all of them that are present.
- **Billing system.** Who collects the money: `stripe`, `apple`, `legacy` (a pre-migration record
  whose billing is no longer visible through the surface), `enterprise`, or a string the model does
  not know.
- **Entitlement.** A surface granted by a subscription, with its own limit shape (a windowed query
  count, a dollar budget, or nothing published).

## Data model

```text
Subscription
  id                 AH-generated, stable across re-reads
  family             Classified<ProviderFamily>
  provider_user_id   Option<String>   the provider's own user/account id (xaiUserId, …); the de-dup key
  tier               Option<TierRef>  { raw display name, raw sku, raw enum, known: Option<KnownTier> }
  billing            Option<Classified<BillingSystem>>
  status             Option<Classified<SubscriptionStatus>>
  current_period_end Option<DateTime>
  surfaces           map<String, SurfaceGrant>   keyed by the provider's surface name, verbatim;
                                                 classify on read (Classified<Surface>)
  observations       list<Observation>  one per (account, browser/profile) that reported it
  reported_at        DateTime          when the provider last answered this subscription

SurfaceGrant
  granted            Option<bool>      None = the provider did not say
  display_name       Option<String>
  limit              Option<LimitShape> { window_seconds, remaining, total } or none published
  auth_state         Ok | ReauthNeeded | Unknown    a 401 on this surface sets ReauthNeeded
  limit.unit         Option<Classified<LimitUnit>>  tokens | prompts | requests | credits; token and
                                                    prompt quotas share the windowed LimitShape shape

Observation
  account_id         the AH account that produced the reading
  profile_hint       Option<String>   which browser profile, for diagnostics only
  seen_at            DateTime
```

`Classified<T>` is the single rule for vocabulary that the provider owns:

```text
enum Classified<T> { Known(T), Unknown(String) }
```

- Serialisation writes the raw string for `Unknown` and the variant name for `Known`. A value that
  AH does not recognise is **kept verbatim**; it is never dropped and never coerced to a default.
- `Known` variants are a closed enum AH controls. Adding one is a code change; unknown values are
  surfaced in the UI as the raw string with a "not recognised by this version of Agent Harbor" note.

Every provider-derived field is `Option`. Absence means "the provider did not say"; it never means
"no subscription" or "not granted". Only a parsed, explicit `false` grants nothing.

## Parsing and resilience rules

These rules apply to every provider adapter. They are invariants that the tests check directly.

1. **Partial success is success.** A response that parses for some surfaces and not others yields a
   `Subscription` with the readable surfaces filled and the rest `None`, plus one
   `ShapeDrift` note per unreadable part.
2. **Unknown vocabulary is preserved.** An unknown SKU, tier, billing system or surface name lands in
   `Unknown(raw)`. No code path maps an unknown value to a default tier.
3. **Missing surface is not a denial.** A surface absent from `surfaceNames` is `granted: None`, not
   `false`, unless the provider states the surface is ungranted.
4. **401 degrades, it does not fail the account.** A surface that answers 401 gets
   `auth_state = ReauthNeeded` and the account remains usable for its other surfaces and agents. The
   user is told to sign in again on that provider; no retry loop runs against the provider.
5. **Shape change gets a clear message, never a silent misreport.** When a response no longer parses
   against the known shape, the adapter (a) falls back to the next-best source (below), (b) records a
   `ShapeDrift` with the response's top-level keys and the failing path, (c) writes the raw payload to
   the diagnostics log with secrets redacted (see Security), and (d) shows the user:
   _"<provider> changed how it reports <what>. Update Agent Harbor, or sign in to <provider> again if
   it still fails."_ It never shows the last good tier as current after a drift without marking it
   stale.
6. **Fallback order for a family.** (a) the subscription endpoint (rich: tier, SKU, surfaces);
   (b) the rate-limit endpoint alone (limits only; tier becomes `None` with a `ShapeDrift`);
   (c) the display name from the account page (tier `Unknown(display)`); (d) nothing, status
   `Unknown`. Each step down is recorded so the UI can say which source answered.
7. **De-duplication by provider user id.** Two accounts whose readings carry the same
   `provider_user_id` (the same subscription in two browser profiles) share one `Subscription`; each
   account is an `Observation`. Readings with no id are never merged by guess.
8. **Billing variants are data, not branches.** `stripe`, `apple`, `legacy` and unknown billing
   systems share one code path; billing only changes which fields are present.

## Enumeration of currently valid families

The families below are the working set to verify. Each row is recorded with its identifiers (SKU or
tier string as the provider reports it), the surfaces it entitles, its limit shape, and the
provider-API signal that detects it. Rows marked UNVERIFIED are not yet confirmed against a live
account; live confirmation happens on an operator workstation only (see Verification).

| Family          | Tier / plan                                                                                                                               | Identifiers                                                                                    | Surfaces entitled                                                                                                | Limit shape                                                                                                                                                            | Detection signal                                                                                            | Status                                                                                                                                                                                                                                                                                                                                             |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| X / Grok        | SuperGrok Heavy                                                                                                                           | Stripe `sku_*`, display "SuperGrok Heavy"                                                      | grok (+ cursor when universal-X is active)                                                                       | windowed query count (140 / 2h observed)                                                                                                                               | `grok.com/rest/subscriptions` `dominantPlan.surfaceNames`                                                   | Observed (operator, 2026-10-28)                                                                                                                                                                                                                                                                                                                    |
| X               | X Premium+                                                                                                                                | `x.premium`, `SUBSCRIPTION_TIER_X_PREMIUM_PLUS`, `SURFACE_CURSOR: x.premium_plus`              | grok, cursor, display                                                                                            | windowed (40 / 2h observed)                                                                                                                                            | same endpoint; legacy billing                                                                               | Observed (operator, 2026-10-28)                                                                                                                                                                                                                                                                                                                    |
| X               | X Premium / legacy X Blue                                                                                                                 | to enumerate                                                                                   | to enumerate                                                                                                     | to enumerate                                                                                                                                                           | to enumerate                                                                                                | UNVERIFIED                                                                                                                                                                                                                                                                                                                                         |
| Grok            | grok-only tiers                                                                                                                           | to enumerate by `ah ask`                                                                       | grok                                                                                                             | windowed                                                                                                                                                               | `dominantPlan.surfaceNames` without cursor                                                                  | UNVERIFIED                                                                                                                                                                                                                                                                                                                                         |
| Cursor          | Hobby / Pro ($20) / Pro+ ($60) / Ultra ($200) individual; Business / Teams ($40 per user)                                                 | plan names; no SKU observed                                                                    | cursor                                                                                                           | usage-credit pool (Pro ≈ $20 pool; Ultra 20x Pro); on-demand overage                                                                                                   | cursor.com (WorkOS session; not reachable via X cookies)                                                    | Sourced, third-party only: [eesel](https://eesel.ai/blog/cursor-pricing), [jetadmin](https://www.jetadmin.io/blog/cursor-pricing-explained-plans-credit-system-and-real-costs-in-2026/). Business vs Teams naming conflicts across sources; Pro/Business seat mixing is one anecdote                                                               |
| Muse / Meta     | Everyday Usage ($5), High Usage ($15), Power Usage ($50), Maximum Usage ($200, one source, Oct 14 capture)                                | plan names; no SKU observed                                                                    | muse (Muse Code); pay-as-you-go API for Muse Spark 1.2 separately                                                | ~10–50 requests per 5 h on Everyday; High 3x, Power 10x, Maximum 80x Everyday per source                                                                               | `muse` TUI `/usage`; Meta plan page                                                                         | Sourced, third-party only: [SubscriptionInsider](https://www.subscriptioninsider.com/blog/meta-adds-monthly-plans-as-muse-code-exits-beta), [The New Stack](https://thenewstack.io/muse-code-sdk-pricing/). Tier count (3 vs 4) conflicts; check dev.meta.ai                                                                                       |
| Google          | AI Pro; AI Ultra (~$100 per reseller; 5x/20x Pro quota reported); Workspace add-ons                                                       | plan names; no SKU observed                                                                    | gemini CLI, Gemini Code Assist, Antigravity                                                                      | baseline quota per plan plus purchasable AI credits (Ultra: 25,000 credits/month per support page)                                                                     | Google One support pages; Antigravity quota panel                                                           | Sourced, third-party + Google support: [Google support](https://support.google.com/googleone/answer/16286513?hl=en), [TechCabal](https://techcabal.com/2026/06/05/google-ai-subscription-plans-explained/). Quota-exhaustion reports are anecdotal forum posts                                                                                     |
| Moonshot (Kimi) | Kimi Code, bundled with the consumer Kimi membership (Go, Plus, Pro, Max tiers; Kimi Code needs Plus per one report; not sold separately) | plan names; no SKU observed; `CredentialFamily::Moonshot`                                      | kimi-code (Kimi CLI, API keys share the quota)                                                                   | weekly token quota (7-day cycle from subscription date, no rollover) plus a rolling 5-hour rate window; Extra Usage balance; monthly membership total can freeze quota | Kimi Code docs (`kimi.com/code/docs`); key-first: `MOONSHOT_API_KEY` (StaticKey), web session fallback only | Sourced, third-party + Kimi docs: [Kimi docs](https://www.kimi.com/code/docs/en/kimi-code/membership.html), [KuCoin news](https://www.kucoin.com/news/flash/kimi-launches-new-subscription-tiers-after-two-month-pause-kimi-code-not-sold-separately). Price conflicts (¥468–6,708/yr vs ~$19/mo); the quota numbers are unofficial                |
| Z.ai (GLM)      | GLM Coding Plan Lite (~$18), Pro (~$72–80), Max (~$160–168); prices differ by source                                                      | plan names; no SKU observed; `CredentialFamily::Zai`                                           | Coding-plan tools (Claude Code via Z.ai's Anthropic-compatible endpoint, other supported tools); not general API | ~80 prompts / 5 h (Lite), ~400 (Pro), ~1,600 (Max), estimates per Z.ai FAQ; a weekly cap on top; GLM-5.3 described as credits by one source                            | Z.ai devpack FAQ (`docs.z.ai/devpack/faq`); API key, auth mode to confirm                                   | Sourced, third-party + Z.ai FAQ: [Z.ai FAQ](https://docs.z.ai/devpack/faq), [Novita](https://blogs.novita.ai/z-ai-coding-plan-pricing/). Prompt counts agree; price and whether the key works outside supported tools are unconfirmed                                                                                                              |
| MiniMax         | Token Plan Plus ($20/mo), Max ($50/mo), Ultra ($120/mo); the older Coding Plan was replaced                                               | plan names; no SKU observed; key-first: Token Plan API key **plus** `group_id` (both required) | MiniMax Token Plan models (text, image, speech, music share one pool)                                            | one shared pool; M2.7 resets every 5 h, other models daily; Kilo token estimates (~1.7B/5.1B/12.5B per month) are unofficial                                           | `token_plan/remains` endpoint with the Token Plan API key; console bar                                      | Sourced, official MiniMax docs + third-party: [MiniMax Token Plan intro](https://platform.minimax.io/docs/token-plan/intro), [FAQ](https://platform.minimax.io/docs/token-plan/faq.md), [Kilo](https://web.archive.org/web/20260809140610/https://kilo.ai/inference/subscriptions/minimax). Token estimates conflict; the console is authoritative |

## Coding-plan providers (key-first)

Moonshot (the Kimi Code membership and, separately, the Kimi API Platform), Z.ai (GLM Coding Plan)
and MiniMax (Token Plan) are modelled **key-first**. The operator created all three accounts by
Login with Google in one browser profile. That login is not a portable credential, and this spec
never automates it (see the AUP note in the brief).

**Moonshot is two products, not one.** The Kimi Code membership (`ProviderFamily::KimiCode`) is the
coding-plan subscription: keys from the Kimi Code console, used Anthropic-compatibly against
`api.kimi.ai/coding` (China: `api.kimi.com/coding`). The Kimi API Platform
(`ProviderFamily::Moonshot`, aliases `moonshot` and `moonshotai`) is pay-as-you-go against a prepaid
balance: keys from `platform.moonshot.ai`, base `api.moonshot.ai/anthropic`. Each product's
endpoints refuse the other's key with 401, so each has its own recipe, console and probe
(Account-Onboarding.md §"Moonshot's two Kimi products").

- **Durable credential: `StaticKey`.** A dashboard-minted API key, sealed to HMS. It is long-lived and
  portable, with no browser or device binding. Each plan's `recipe_for` entry in
  `crates/ah-subscriptions/src/coding_plan.rs` sets `primary = StaticKey`, enforced by a test.
- **Companion fields.** MiniMax needs its API key **and** a `group_id`. A key without the group is
  refused, and the refusal names the dashboard to re-mint from. Both Kimi products and Z.ai need
  only the key.
- **Web session: fallback only (`OAuthSession`, Rank 4).** Used only if the key path fails, and then
  only the operator's own first-party app cookies. The Google login is never replayed or automated.
- **Dashboard URLs** are recorded per plan for re-mint and upgrade guidance. They come from the brief
  and are not yet verified against a live account. The URLs are:

| Plan                     | Key                                                     | Companion             | Dashboard (re-mint / upgrade)                  | Usage probe                                |
| ------------------------ | ------------------------------------------------------- | --------------------- | ---------------------------------------------- | ------------------------------------------ |
| Kimi Code membership     | `ANTHROPIC_API_KEY` against `api.kimi.ai/coding`        | none                  | `www.kimi.com/code/console`                    | none declared: checked on its Messages API |
| Kimi API Platform (PAYG) | `ANTHROPIC_API_KEY` against `api.moonshot.ai/anthropic` | none                  | `platform.moonshot.ai`, `platform.moonshot.cn` | `v1/users/me/balance`                      |
| GLM Coding Plan (Z.ai)   | Anthropic-compatible key (`ANTHROPIC_BASE_URL` style)   | none                  | `z.ai`, `open.bigmodel.cn`                     | `api/monitor/usage/quota/limit`            |
| MiniMax Token Plan       | API key                                                 | `group_id` (required) | `platform.minimax.io`, `api.minimax.chat`      | `token_plan/remains`                       |

- **Unknown usage is not failure.** A plan with no declared usage endpoint reports its limit as
  unknown while its key remains valid. The account is not marked failed. Such a plan is still
  checked before its key is stored, against the Anthropic-compatible API the key is for
  (Account-Onboarding.md §"Probe-then-seal"): every recipe declares a usage endpoint or that base,
  which a test holds.
- **Unknown plan and tier strings are preserved verbatim** (`Classified`), as for the X and Grok
  families.
- **Upgrade guidance.** When a key is refused or a response stops parsing, the user sees the plan's
  dashboard and the message "Your plan itself is unchanged", rather than a silent misreport.

The enumeration is recorded here by milestone SM0. `ah ask` could not produce it on this host (see
the SM0 record below), so the rows come from `WebSearch` and the observed operator data. Rows that
are not observed stay UNVERIFIED in status until a live account confirms them on the operator
workstation. A row changes status only with a cited source.

### SM0 record

- `ah ask` (all services): browser-automated services need a built Agent Harbor Electron app and
  fail on this host. The local-agent path (`--only-agents`) reached Claude, which declined to
  answer from stale knowledge, and Copilot, which rejected a model name. Result: no usable
  enumeration from `ah ask` on this host. Recorded as a finding for the operator workstation.

## Security

- The model stores identifiers, tier strings, billing kinds and limit numbers. It stores **no**
  cookie, bearer token, session id or email address. Display names are kept, because the user needs
  them to tell subscriptions apart.
- Raw-payload logging (rule 5c) runs every payload through the redaction pass first: keys matching
  `token`, `cookie`, `authorization`, `session`, `secret`, `email`, `phone` are replaced by
  `"<redacted>"`, and string values that look like JWTs or `sk-`/`xai-` keys are masked. A payload that
  cannot be redacted safely is logged as its top-level key list only.
- The provider's user id is an identifier, not a secret, and is kept in the model only for de-dup.

## Milestones

| ID  | Deliverable                                                                                                                            | Verification (hermetic)                                                                                                                                                                                                                                                                                                                                                        |
| --- | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| SM0 | This spec, the enumeration record, the branch                                                                                          | Spec committed; `ah ask` enumeration recorded (or its failure recorded with cause)                                                                                                                                                                                                                                                                                             |
| SM1 | New crate `ah-subscriptions`: `Classified<T>`, `Subscription`, `SurfaceGrant`, `Observation`, serde round-trip                         | Unit tests: unknown SKU/tier/billing/surface survives a round trip verbatim; `Option` absence never becomes `false`                                                                                                                                                                                                                                                            |
| SM2 | Grok adapter: parse `/rest/subscriptions` + `/rest/rate-limits` into `Subscription`                                                    | Fixture tests from recorded (redacted) payloads; a loopback HTTP server in the test stands in for `grok.com`; missing-surface, unknown-SKU, partial-success cases                                                                                                                                                                                                              |
| SM3 | Resilience: 401 → `ReauthNeeded`, fallback chain, `ShapeDrift` + user guidance, redacted raw-payload log, de-dup by `provider_user_id` | Tests named for each rule in "Parsing and resilience rules"; same-account-two-profiles de-dup; a shape-changed payload yields guidance and no silent tier                                                                                                                                                                                                                      |
| SM4 | Wiring: `limit_provider_for`, `SERVICE_SIGNATURES`, login capabilities, `plan_tier` replacement                                        | Deferred until Credentials-Management owner accepts the coordination rows; not in this campaign's first pass. Done without that acceptance, because none of it replaces anything: the login capabilities (Account-Onboarding OB1), and an additive `subscription` view beside `plan_tier` on the limits page (Account-Limits-Dashboard AL31, `ah_subscriptions::account_plan`) |
| SM5 | Muse/Meta and Google families                                                                                                          | Deferred until the enumeration rows are VERIFIED                                                                                                                                                                                                                                                                                                                               |

## Verification

- Every milestone is verified **hermetically on the build host**: real parsers, real HTTP over
  loopback, redacted recorded fixtures. The only mock is the provider endpoint itself, justified
  because provider responses are not ours, rate-limited and change without notice.
- **Live-provider runs are reserved for the operator workstation.** Nothing in CI or on the build
  host contacts `grok.com`, `x.com`, `cursor.com`, or Google with a real account.
- Fixture payloads are recorded only from the operator's workstation, passed through the redaction
  pass, and committed with their redaction recorded in the file header.
