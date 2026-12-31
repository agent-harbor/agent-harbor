---
title: Connector Credential Matrix
status: Approved
last_updated: 2026-12-01
---

# Connector Credential Matrix

<!-- cspell:words idempotency idempotent impersonation impersonated downscoped downscoping oauth readonly webmasters analytics svcb ruleset rulesets unverified deauthorize ecommerce -->

> **Status:** ✓ Approved 2026-12-01. _Approved 2026-12-01 by ZK (drop-in package)._ Research input to
> the credential strategy of
> [Drop-In Gated Executors](Department-SaaS-Connectors.md#credential-strategy-and-dynamic-gating).
> **Provenance.** Researched on 2026-11-30 from each vendor's own
> documentation, through fetched page summaries, by a research agent that wrote
> "not verified" where it found nothing. Vendor documentation changes: a cell is
> a reason to look, not a fact to build on, and **re-verify a cell against the
> vendor's page before a milestone depends on it.** Where a source is a search
> snippet and not a page the researcher read, the cell says so.

## Why this exists

The operator asked what the actual problem is: agents need **credentials with
very detailed scopes**, and if our software can mint them and place them in the
agent's workspace, a gate may not be needed at all. This matrix asks, vendor by
vendor, how far that goes. The answer shapes the
[credential strategy](Department-SaaS-Connectors.md#credential-strategy-and-dynamic-gating):
a vendor's credential can limit **what kind of thing** an agent may touch
(read this property, write that repository) but almost never **whether this
particular action may happen now**, and that second question is what dynamic,
on-demand approval answers.

## Reading the matrix

| Column           | Meaning                                                                                                             |
| ---------------- | ------------------------------------------------------------------------------------------------------------------- |
| Read-only        | Whether the vendor offers a credential that cannot write at all.                                                    |
| Runtime minting  | Whether our software can create a **narrower** credential at run time through an API (not a person in a dashboard). |
| Shortest TTL     | The shortest lifetime a minted or refreshed access credential has, and whether a single-use credential exists.      |
| Pin to resource  | Whether the credential can be limited to one site, repository, property, file, company or account.                  |
| Vendor-side caps | Spending, amount or action limits enforced by the vendor on the credential (rate limits alone do not count).        |
| Revoke by API    | Whether our software can revoke a credential through an API, and how fast.                                          |

"Level" and "Path" are defined in the
[Negotiated Access Standard](Negotiated-Access-Standard.md): the level says how far a
service is from granular, narrowable credentials, and the path says whether the agent's
stock tool presents a narrowed vendor credential (**Path V**) or a credential issued by
our broker (**Path B**).

## The matrix

| Vendor                 | Read-only                                          | Runtime minting                                                           | Shortest TTL                                        | Pin to resource                                         | Vendor-side caps                                           | Revoke by API                                    |
| ---------------------- | -------------------------------------------------- | ------------------------------------------------------------------------- | --------------------------------------------------- | ------------------------------------------------------- | ---------------------------------------------------------- | ------------------------------------------------ |
| Stripe                 | yes: restricted key, per-resource none/read/write  | no (dashboard; a preview endpoint for apps, not verified)                 | none (a key lives until expired or rotated)         | no; key access policy by IP, ASN, country               | approval rules for agent-tagged keys (refund, payout, ...) | OAuth deauthorize only (Connect)                 |
| QuickBooks Online      | not found                                          | no (consent flow; reduced-scope refresh not verified)                     | 1 h access; 100 d rolling refresh                   | per company (realm) at consent                          | none found                                                 | yes (token revoke endpoint)                      |
| Xero                   | yes: granular `*.read` scopes (names not verified) | no (consent; reduced-scope refresh not verified)                          | 30 min access; 60 d refresh                         | per organisation at consent                             | none found                                                 | not verified                                     |
| Mercury                | yes: Read Only token type                          | no (dashboard; OAuth by approval of the vendor)                           | none (deleted after 45 d unused)                    | IP allowlist (required for write scopes)                | send-money request scopes route to the org's approval      | not verified                                     |
| Brex                   | yes: `*.readonly` scopes                           | refresh only (reduced scope not verified)                                 | 1 h access; 90 d rotated refresh                    | one account at consent                                  | none found                                                 | user token: dashboard; OAuth revoke not verified |
| HubSpot                | yes: `crm.objects.<object>.read`                   | no (OAuth code and refresh grants only)                                   | 30 min access (example)                             | per portal; per object by scope                         | none (rate limits only)                                    | yes (token revoke; refresh token)                |
| Salesforce             | via a dedicated read-only user and permission set  | client-credentials for a fixed run-as user; no narrowing                  | 1 to 5 min (named-user JWT; otherwise not verified) | per app IP policy; per run-as user permissions          | none (org-wide API cap)                                    | yes (revoke endpoint)                            |
| GA4 and Search Console | yes: `analytics.readonly`, `webmasters.readonly`   | service-account JWT with a scope subset                                   | 1 h                                                 | per property by access binding                          | none (quotas only)                                         | binding removal; token expiry                    |
| WordPress.com          | no documented read/write split                     | no                                                                        | 2 weeks (docs conflict)                             | one site (`blog` parameter)                             | not verified                                               | no endpoint found                                |
| Webflow                | yes: `cms:read`, `pages:read`, ...                 | no (dashboard site tokens; OAuth consent)                                 | not stated                                          | one site (site token)                                   | none (rate limits only)                                    | yes (OAuth revoke); site token in settings       |
| Google Workspace       | yes: `drive.readonly`, `drive.file`                | **yes**: `generateAccessToken` with scopes and lifetime; JWT scope subset | seconds to 1 h (service account)                    | per file by sharing (`drive.file`, permissions)         | none (quotas only)                                         | yes (revoke; delete a file permission)           |
| Notion                 | yes: read-only capability                          | no (page picker needs a person; no narrowing API found)                   | not stated                                          | the pages shared with the integration                   | none (rate limits only)                                    | yes (OAuth revoke; admin revoke for PATs)        |
| DocuSign               | no `signature` read-only scope                     | JWT grant, but `signature` is the only functional scope                   | 1 h                                                 | none documented (acts as the impersonated user)         | none documented                                            | consent revoke; live tokens last to expiry       |
| PandaDoc               | `read` OAuth scope unconfirmed                     | no                                                                        | about 1 year (OAuth `expires_in`)                   | none documented                                         | none (rate limits only)                                    | not verified                                     |
| GitHub                 | yes: `contents:read`, per-permission               | **yes**: installation token with a permission and repository subset       | 1 h (shorter not verified)                          | repositories by name or id                              | rulesets are a second layer; no spend cap                  | yes (`DELETE /installation/token`, holder only)  |
| AWS                    | yes: IAM read actions                              | **yes**: `AssumeRole` with an inline session policy (intersection)        | 15 min (`GetFederationToken`: 15 min to 36 h)       | ARNs, prefixes, conditions (`aws:SourceIp`)             | none on the credential (budgets are account-level)         | role-wide deny by token issue time (about 30 s)  |
| GCP                    | yes: read-only roles                               | **yes**: `generateAccessToken`; downscoping (Cloud Storage only)          | 1 h default, shorter by `lifetime`                  | Cloud Storage objects by access boundary and conditions | none (not verified)                                        | no token revoke found                            |

## Sources, by vendor

Pages as fetched on 2026-11-30; "(search)" means a search snippet, not a read
page. Each cell above rests on the pages listed for its vendor.

- **Stripe.** [restricted keys](https://docs.stripe.com/keys/restricted-api-keys); [keys, access policies, rotation](https://docs.stripe.com/keys.md); [rate limits](https://docs.stripe.com/rate-limits.md); [approvals for agent keys](https://docs.stripe.com/account/approvals.md); [Stripe Apps RAK authentication](https://docs.stripe.com/stripe-apps/api-authentication/rak.md); [Connect OAuth](https://docs.stripe.com/connect/oauth-standard-accounts.md).
- **QuickBooks Online.** [OAuth 2.0](https://developer.intuit.com/app/developer/qbo/docs/develop/authentication-and-authorization/oauth-2.0); [FAQ, token lifetimes](https://developer.intuit.com/app/developer/qbo/docs/develop/authentication-and-authorization/faq); [discovery document, revoke](https://developer.intuit.com/app/developer/qbo/docs/develop/authentication-and-authorization/oauth-openid-discovery-doc). The scopes page did not render; no read-only scope was found.
- **Xero.** [granular scopes FAQ](https://developer.xero.com/faq/granular-scopes); [token limits](https://developer.xero.com/documentation/guides/oauth2/limits); [changelog](https://developer.xero.com/changelog) (the `*.read` names are from a changelog summary).
- **Mercury.** [API token security policies](https://docs.mercury.com/docs/api-token-security-policies); [getting started](https://docs.mercury.com/docs/getting-started); [OAuth 2](https://docs.mercury.com/docs/integrations-with-oauth2); [send money](https://docs.mercury.com/docs/send-money.md).
- **Brex.** [roles, permissions, scopes](https://developer.brex.com/guides/roles_permissions_scopes); [partner authentication](https://developer.brex.com/guides/partner_authentication); [authentication](https://developer.brex.com/docs/authentication/); [FAQ](https://developer.brex.com/docs/faq).
- **HubSpot.** [scopes](https://developers.hubspot.com/docs/guides/apps/authentication/scopes); [OAuth tokens](https://developers.hubspot.com/docs/api/oauth/tokens); [private apps](https://developers.hubspot.com/docs/api/private-apps); [usage details](https://developers.hubspot.com/docs/api/usage-details).
- **Salesforce.** Thin: the help pages did not load. [OAuth scope values](https://developer.salesforce.com/docs/platform/mobile-sdk/guide/oauth-scope-parameter-values.html) (search); [external client app OAuth policies](https://developer.salesforce.com/docs/atlas.en-us.api_meta.meta/api_meta/meta_extlclntappoauthconfigurablepolicies.htm) (search); [revoking tokens](https://developer.salesforce.com/docs/platform/mobile-sdk/guide/oauth-revoking-tokens.html).
- **GA4 and Search Console.** [OAuth scopes](https://developers.google.com/identity/protocols/oauth2/scopes); [service-account flow](https://developers.google.com/identity/protocols/oauth2/service-account); [Admin API access bindings](https://developers.google.com/analytics/devguides/config/admin/v1/rest/v1alpha/accounts.accessBindings); [Data API quotas](https://developers.google.com/analytics/devguides/reporting/data/v1/quotas); [Search Console limits](https://developers.google.com/webmaster-tools/limits).
- **WordPress.com.** [OAuth 2](https://developer.wordpress.com/docs/oauth2/).
- **Webflow.** [scopes](https://developers.webflow.com/data/reference/scopes); [authentication](https://developers.webflow.com/data/reference/authentication); [OAuth app](https://developers.webflow.com/data/reference/oauth-app); [rate limits](https://developers.webflow.com/data/reference/rate-limits).
- **Google Workspace.** [Drive scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth); [sharing](https://developers.google.com/workspace/drive/api/guides/manage-sharing); [limits](https://developers.google.com/workspace/drive/api/guides/limits); [service accounts](https://developers.google.com/identity/protocols/oauth2/service-account); [`generateAccessToken`](https://docs.cloud.google.com/iam/docs/reference/credentials/rest/v1/projects.serviceAccounts/generateAccessToken).
- **Notion.** [capabilities](https://developers.notion.com/reference/capabilities); [authorization](https://developers.notion.com/guides/get-started/authorization); [request limits](https://developers.notion.com/reference/request-limits); [revoke](https://developers.notion.com/reference/revoke-token).
- **DocuSign.** [scopes](https://developers.docusign.com/platform/auth/reference/scopes/); [JWT token](https://developers.docusign.com/platform/auth/jwt/jwt-get-token/); [consent](https://developers.docusign.com/platform/auth/consent/); [rules and limits](https://developers.docusign.com/docs/esign-rest-api/esign101/rules-and-limits/).
- **PandaDoc.** [API key authentication](https://developers.pandadoc.com/reference/api-key-authentication-process); [access token](https://developers.pandadoc.com/reference/access-token); [limits](https://developers.pandadoc.com/reference/limits).
- **GitHub.** [App installation tokens](https://docs.github.com/en/rest/apps/apps); [installations](https://docs.github.com/en/rest/apps/installations); [rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api); [rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets); [personal access tokens](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens).
- **AWS.** [AssumeRole](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRole.html); [GetFederationToken](https://docs.aws.amazon.com/STS/latest/APIReference/API_GetFederationToken.html); [revoking role sessions](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_use_revoke-sessions.html); [condition keys](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_condition-keys.html).
- **GCP.** [service-account credentials](https://docs.cloud.google.com/iam/docs/service-account-creds); [downscoping](https://docs.cloud.google.com/iam/docs/downscoping-short-lived-credentials); [short-lived credentials](https://docs.cloud.google.com/iam/docs/create-short-lived-credentials-direct).

## Distance to the standard

The [Negotiated Access Standard](Negotiated-Access-Standard.md#the-vendor-side-granular-scopes-and-attenuation)
asks a service for action-and-resource scopes and for narrowing by API. Its levels:
**N0** coarse scopes only; **N1** verb scopes per resource type; **N2** N1 and
credentials pinned to instances (by a person); **N3** N2 and a narrower credential
minted by API at run time, with a short life (revocation by lineage, limits and metadata are valued extras). The level below is the
agent-written judgment from the matrix above, not a vendor statement, and it moves as
the "not verified" cells are checked. A service at N3 takes **Path V** (a narrowed
vendor credential); every other service takes **Path B** (a credential issued by our
broker, enforced by the route maps), so the agent uses the stock tool either way.

| Service                | Level            | Distance to N3 | Path | What is missing for N3                                                                                                                 |
| ---------------------- | ---------------- | -------------- | ---- | -------------------------------------------------------------------------------------------------------------------------------------- |
| QuickBooks Online      | N0               | 3              | B    | one scope for every entity; no read-only; no minting by API.                                                                           |
| WordPress.com          | N0               | 3              | B    | no read/write split on the main scope; no minting; no revoke endpoint found.                                                           |
| DocuSign               | N0               | 3              | B    | `signature` is the only functional scope; no per-envelope limit.                                                                       |
| PandaDoc               | N0               | 3              | B    | no documented scopes for the API key; no per-resource limit; a one-year token.                                                         |
| Stripe                 | N1               | 2              | B    | restricted keys per resource type, but no instance pin, no runtime minting, no TTL.                                                    |
| Xero                   | N1               | 2              | B    | granular scopes per organisation connection; no runtime narrowing.                                                                     |
| Mercury                | N1               | 2              | B    | token types and custom scopes; no runtime minting; no TTL.                                                                             |
| Brex                   | N1               | 2              | B    | `*.readonly` scopes and short OAuth tokens; no runtime narrowing.                                                                      |
| HubSpot                | N1               | 2              | B    | per-object scopes; no runtime narrowing; delete is part of write.                                                                      |
| Salesforce             | N2               | 1              | B    | per-user permissions give instance-level control, set by an admin; no runtime narrowing.                                               |
| GA4 and Search Console | N2               | 1              | B    | per-property binding by an admin; a service-account scope subset, but no resource narrowing at run time.                               |
| Webflow                | N2               | 1              | B    | per-site tokens and verb scopes; no minting by API; no stated TTL.                                                                     |
| Notion                 | N2               | 1              | B    | pages shared by a person; no narrowing API.                                                                                            |
| Google Workspace       | N3 (provisional) | 0              | V    | whether a service account can be a file's grantee (not verified); a minimum lifetime.                                                  |
| GitHub                 | N3               | 0              | V    | installation tokens narrow by permission and repository; a one-hour minimum is not verified shorter.                                   |
| AWS                    | N3               | 0              | V    | session policies narrow by action and resource; revocation is per role, not per session.                                               |
| GCP                    | N2               | 1              | B    | narrowing only for Cloud Storage (Path V for those operations); no token revocation found; other services inherit the account's roles. |

By level, of the 17 services: **4** at N0, **5** at N1, **5** at N2, **3** at N3 (Google Workspace provisionally). Of
the 14 services of the built-in connectors (the first 13 rows above plus Google
Workspace, without GitHub, AWS and GCP): **4** at N0, **5** at N1, **4** at N2 and
**1** at N3 (provisionally), so **13 of 14** take Path B and **1 of 14** takes Path V; if
the grantee cell fails, all 14 take Path B. The standard is
therefore far from the vendors we serve today, which is why the broker implements it for
them: a connector's path says only whether the credential the agent holds is the
vendor's or ours. The actions that no scope can express stay held per call (the next
section).

## What the credential cannot limit: the dynamic-gating residue

Even with the best credential each vendor offers, these capabilities cannot be
limited to "this one action, now" by the credential, and so need a person to
approve the individual request on demand. This is the part no scope design
removes, and it is what the drop-in gate and the
[Negotiated Access Standard](Negotiated-Access-Standard.md) (its hold, approve and resume exchange) exist for.

| Vendor                 | Capabilities that still need dynamic gating even with the best credential                                                                                           |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Stripe                 | every write (refund, credit note, subscription change, payout): a write scope covers any amount; a vendor approval rule exists for agent keys and is a second gate. |
| QuickBooks Online      | every call, reads included: the one scope covers every entity; invoice send, void and delete.                                                                       |
| Xero                   | invoice and bill writes; `accounting.payments` (paying an invoice moves money); sending an invoice.                                                                 |
| Mercury                | any send-money scope; the request-send-money scope is held by the bank's own approval, which is vendor-side dynamic gating.                                         |
| Brex                   | `transfers` (no per-transfer limit); card creation and changes; card number access.                                                                                 |
| HubSpot                | every write, because delete is part of `.write`; marketing email send; changing a deal amount.                                                                      |
| Salesforce             | record writes and deletes, amount changes, email send (governed by the run-as user, not the token).                                                                 |
| GA4 and Search Console | any edit (it includes deleting properties and streams); granting users access (an escalation path).                                                                 |
| WordPress.com          | every call (no read-only scope); publishing; user changes.                                                                                                          |
| Webflow                | site publish; item deletes; ecommerce writes.                                                                                                                       |
| Google Workspace       | sharing outside the organization; permission changes; deleting; editing a shared document beyond the pre-shared files.                                              |
| Notion                 | any content update (it can overwrite or delete any shared page); the page set itself is chosen by a person.                                                         |
| DocuSign               | everything: sending an envelope, voiding, correcting recipients; no scope narrower than `signature`.                                                                |
| PandaDoc               | create, send and delete documents; nothing limits recipients or sending.                                                                                            |
| GitHub                 | merge to a protected branch; releases; deleting repositories or data; a token with `contents:write` and `pull_requests:write` cannot express "this one merge".      |
| AWS                    | creating billable resources and deleting data, unless the session policy names the exact action and resource; no budget or approval is bound to a credential.       |
| GCP                    | outside Cloud Storage a token carries the service account's whole role set; billable and destructive actions need a purpose-built account or a gate.                |

## Not verified

Recorded so a reader does not mistake silence for a no. Stripe: runtime key
creation for approved apps (a preview endpoint was reported, not read). QuickBooks:
a read-only or per-entity scope, rate limits. Xero: the scope names and the
refresh-with-reduced-scope rule, the rate-limit numbers, revoke. Mercury: the
scope list, revocation, rate limits. Brex: reduced-scope exchange, OAuth revoke,
IP allowlist, vendor approval for transfers. HubSpot: minting a private-app
token through an API, the refresh-token lifetime. Salesforce: nearly everything
beyond the existence of a revoke endpoint. WordPress.com: refresh, revocation,
limits. Webflow: token lifetime, per-collection limits, minting by API. Google
Workspace: whether a service account can be a file's grantee. Notion: a token
lifetime, an API to narrow or unshare. DocuSign: a revocation API, the permission
profile as a boundary. PandaDoc: the `read` scope's meaning, revocation. GitHub:
fine-grained token minting by API, OIDC, revocation speed. AWS: permission
boundaries, service control policies, quotas. GCP: token revocation, the
downscoping exchange call, IAM Conditions on bindings.
