---
title: Negotiated Access Standard
status: Approved
last_updated: 2026-12-01
---

# Negotiated Access Standard (NAS)

<!-- cspell:words recoverably idempotency idempotent unreachability elicit elicitation preflight sandboxed namespaced stdin canonicalization attenuable attenuation attenuate attenuated attenuates macaroons macaroon biscuit backchannel ciba httpapi downscoped downscoping downscope unattended datatypes ndss -->

> **Status:** ✓ Approved 2026-12-01. _Approved 2026-12-01 by ZK (drop-in package)._ A vendor-neutral open
> standard, written in this repository so that it can be reviewed here and then
> moved to a neutral home (decision NS1, approved). Agent Harbor's broker is one
> implementation of it ([Agent Harbor as a host](#agent-harbor-as-a-host)); the
> normative sections do not depend on Agent Harbor.
> Tracked in [2026-12-01-Negotiated-Access-Standard.milestones.org](../milestones/2026-12-01-Negotiated-Access-Standard.milestones.org).
> It follows from [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors),
> and the vendor facts are in the [Connector Credential Matrix](Connector-Credential-Matrix.md).
> It replaces the earlier draft titled "Gated Actions Protocol".

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in
[RFC 2119](https://www.rfc-editor.org/rfc/rfc2119) and
[RFC 8174](https://www.rfc-editor.org/rfc/rfc8174).

## Summary

An agent in a sandbox should be able to use the **stock** command-line tool, SDK
or HTTP API of a service, with no per-call gate, and still be unable to do more
than a person approved. The lightest standard that gets there has three parts,
in this order of importance:

1. **Granular scopes at the service.** A service offers credentials whose scopes
   are both **verb-based and resource-based**: not only "may write" but "may
   write to this repository, this property, this customer, up to this amount".
2. **Attenuation, negotiated like sudo.** A **broker** holds the full credential
   and **narrows** it: to what is pre-approved for a session at launch, and, when
   the agent asks for more during the session, to what an operator approves then,
   as Agent Harbor's [sudo broker](Sandboxing/Sudo-Broker.md) approves a privileged
   command. The agent then uses the stock tool with the narrowed credential.
3. **A hold for what a credential cannot say.** For a service that cannot yet mint
   a narrowed credential, and for actions a person must decide one at a time (a
   payment, a send), a request is **held** until a person approves it on demand and
   is then resumed exactly once: the `428` exchange (a proposal id, the identical
   re-send collecting the result, an idempotency key). This is the
   **transition path**, and it stays for the actions no scope can express.

Two paths reach the same result for the agent, chosen per service:

| Path                   | When                                                                                                | What the agent's stock tool presents                                                                                          | Who enforces                                                                                                              |
| ---------------------- | --------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| **V**, vendor-narrowed | The service conforms to [the vendor requirements](#the-vendor-side-granular-scopes-and-attenuation) | A narrowed **vendor** credential, minted by the vendor for the session's scope.                                               | The vendor.                                                                                                               |
| **B**, broker-issued   | The service does not conform                                                                        | A **broker-issued** granular credential (action and resource scopes), which the stock tool presents in place of the vendor's. | The broker, which checks each request against the credential and makes the call with the full vendor credential it holds. |

Either way the agent runs the stock tool. A tool that adopts the optional
[tool-side declarations](#tool-side-declarations-and-discovery) can say more
(operation classes, amounts) but is never required to.

## Goals

- A small contract a service can implement, a broker can implement for a service
  that does not, and a tool never needs to know.
- The agent uses stock tools; no custom executor, no new vocabulary for it to learn.
- An approval is an operator decision, shown in structured terms (who, what, which
  resource, how long), never in text the agent wrote.
- Safe when the agent is wrong or hostile: a credential in the sandbox can do only
  what was approved, for a short time, and is useless elsewhere.
- Reuses what exists: token exchange, authorization details, attenuable tokens,
  grant negotiation, and Agent Harbor's own sudo approval flow.

## Non-Goals

- A policy language. The broker's operator decides who approves what; the standard
  carries the facts a policy needs and the answer.
- An authentication protocol for people.
- Replacing OAuth or any protocol cited in [Prior art](#prior-art); NAS profiles them.
- Sandboxing the tool. The boundary is that the sandbox holds no credential with
  more authority than the approved scope.

## Terms

| Term                | Meaning                                                                                                                                                        |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **service**         | A SaaS or platform whose API the agent uses (a payments service, a source host).                                                                               |
| **broker**          | The process outside the sandbox that holds the full credential and issues narrower ones. May be the operator's, an organization's or Agent Harbor's.           |
| **full credential** | The credential the broker holds for a service: the authority from which every narrower one is derived. It is never given to the agent.                         |
| **scope entry**     | One permission: a set of **actions** (the service's own action names) on a set of **resources**, with optional **limits**, and a **mode** (`allow` or `hold`). |
| **session grant**   | The scope entries pre-approved for a session at launch.                                                                                                        |
| **access request**  | The agent's request, during the session, for more scope; approved or denied by the operator.                                                                   |
| **held**            | The request was not decided yet; the same request may be sent again later.                                                                                     |
| **operator**        | The person (or policy) who decides an access request or a held request. Not the agent and not the tool.                                                        |

## Prior art

NAS composes these. Versions are the ones read for this draft.

| Prior art                                                                                                                                                                                              | What NAS takes from it                                                                                                                                                                             | Why it is not enough alone                                                                                                                               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [OAuth 2.0 Token Exchange, RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html)                                                                                                                      | Downscoping: a request for a token with a narrower `scope` and `resource` and a short lifetime in exchange for one already held; "more narrowly scoped for the downstream service".                | It exchanges tokens at an authorization server the vendor must run; most vendors do not. NAS makes the broker the exchanger for those.                   |
| [OAuth 2.0 Rich Authorization Requests, RFC 9396](https://www.rfc-editor.org/rfc/rfc9396.html)                                                                                                         | The shape of a scope entry: `authorization_details` objects with `type`, `actions`, `locations`, `datatypes`, `identifier`, `privileges`: **verb and resource together**.                          | A token request format; it says nothing about how a session's grant is chosen or extended.                                                               |
| [Grant Negotiation and Authorization Protocol (GNAP), RFC 9635](https://www.rfc-editor.org/rfc/rfc9635.html)                                                                                           | Grant negotiation with a pending state, interaction and continuation: the model of an access request that waits for a person and is continued; token rotation and revocation.                      | A full authorization protocol with its own key proofs; NAS needs only its negotiation shape.                                                             |
| [Macaroons (NDSS 2014)](https://research.google/pubs/macaroons-cookies-with-contextual-caveats-for-decentralized-authorization-in-the-cloud/) and [Biscuit](https://doc.biscuitsec.org/)               | Attenuation without the issuer: a holder appends caveats (restrictions) to a bearer token and cannot remove them; Biscuit documents offline attenuation under public-key verification.             | A token format, not a negotiation; extending scope needs the issuer. NAS allows an attenuable token as a credential format ([decision NS2](#decisions)). |
| [GCP downscoped credentials (Credential Access Boundaries)](https://docs.cloud.google.com/iam/docs/downscoping-short-lived-credentials)                                                                | A vendor that already narrows a credential to chosen resources and an upper bound of permissions at run time.                                                                                      | Cloud Storage only, and the boundary is chosen by the caller of the exchange.                                                                            |
| [AWS STS session policies, `AssumeRole`](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRole.html)                                                                                      | Intersection semantics: the session's authority is the intersection of the role's and the session policy, which "cannot grant more"; a short, bounded lifetime.                                    | Revocation is per role; there is no negotiation and no consent.                                                                                          |
| [Bearer token usage, RFC 6750](https://www.rfc-editor.org/rfc/rfc6750.html) and [Step-up authentication, RFC 9470](https://www.rfc-editor.org/rfc/rfc9470.html)                                        | The refusal that says what is missing (`insufficient_scope`, a `WWW-Authenticate` challenge) so the client can ask for more and retry.                                                             | RFC 9470 is about the strength of a user's authentication; neither carries the approval.                                                                 |
| [CIBA Core 1.0](https://openid.net/specs/openid-client-initiated-backchannel-authentication-core-1_0.html) and [Device Authorization Grant, RFC 8628](https://www.rfc-editor.org/rfc/rfc8628.html)     | Decoupled approval by a person on another device: an opaque request id, `interval`, `binding_message`, and the poll states `authorization_pending`, `slow_down`, `expired_token`, `access_denied`. | They issue tokens; they know no resource or amount.                                                                                                      |
| [428 Precondition Required, RFC 6585](https://www.rfc-editor.org/rfc/rfc6585.html) and the [Idempotency-Key header draft](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/) | The held request and its safe resumption: a 4xx that clients do not retry, and an idempotency key for exactly-once effects (draft 09).                                                             | A status and a header, not a protocol for the decision.                                                                                                  |
| [MCP tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools) and [elicitation](https://modelcontextprotocol.io/specification/2025-06-18/client/elicitation)                      | `ToolAnnotations` for a tool's declared class; the accept, decline, cancel model of asking a person.                                                                                               | Annotations are advisory and untrusted; elicitation asks the session's user for input and has no hold, no idempotency and no credential.                 |
| [git credential helpers](https://git-scm.com/docs/gitcredentials) and the `SSH_AUTH_SOCK` agent convention                                                                                             | Precedent for a stock tool finding its credential through the environment from an agent that holds the secret.                                                                                     | They hand out credentials; they decide no consent.                                                                                                       |
| [Agent Harbor's Sudo Broker](Sandboxing/Sudo-Broker.md)                                                                                                                                                | The design NAS generalizes: a launch-time allowlist, a runtime request that blocks until a human decides, decision values with session and user persistence, an approval bus and an audit log.     | It gates privileged commands on one machine, not credentials to a service.                                                                               |

## The vendor side: granular scopes and attenuation

A service **conforms** at level N3 when it offers R1 to R3 below. The levels let a
[matrix](Connector-Credential-Matrix.md#distance-to-the-standard) measure how far each
service is. R4 to R6 are valued extras that a service may add; they do not change the
level, but the broker states to the operator which a service lacks.

| Level | Requirement                                                                                                                                                                                           |
| ----- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| N0    | Coarse scopes only (a scope that covers every object and every verb).                                                                                                                                 |
| N1    | **Verb-granular** scopes per resource **type** (`invoices:read` apart from `invoices:write`). Pinning a credential to one **tenant** (an organisation, a portal, an account) is not instance pinning. |
| N2    | N1, and a credential can be pinned to resource **instances below the tenant** (one repository, one property, one site, one file), at least by a person at consent or sharing time.                    |
| N3    | N2, and a **narrower credential can be minted at run time through an API** (R1 to R3 below), with no person.                                                                                          |

The requirements:

1. **R1, action and resource scopes.** A permission is an **action** (the service's own name for it, tagged with a [risk tag](#the-risk-tag)) on a
   **resource**, expressed as an [RFC 9396](https://www.rfc-editor.org/rfc/rfc9396.html)
   `authorization_details` object (`type`, `actions`, `locations`, `identifier`) or an
   equivalent scope string with a resource suffix. Resources are named by an
   **immutable identifier** where the service has one (a name that can be renamed,
   transferred or case-folded is an alias, and a scope on an alias is not a scope
   on the resource). A wildcard that crosses a trust boundary (every tenant) is
   not offered.
2. **R2, attenuation by API.** Given a credential, or a client credential with the
   full authority, the service mints a credential that is **a subset** (intersection
   semantics, as AWS session policies and Google's access boundaries): by
   [RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html) token exchange with
   `authorization_details`, or by a documented equivalent. A request for more than
   the holder's authority fails; it never widens.
3. **R3, short life.** A requested lifetime of at most an hour, down to minutes;
   single-use where it makes sense (a one-time payment authority).
4. **R4, limits** (extra). Optional caveats on the credential that the service
   enforces: a maximum amount per request, a rate, an expiry, an allowed network origin.
5. **R5, revocation by lineage** (extra). A credential, and every credential derived
   from it, is revocable by API, effective at once; revoking a parent revokes its
   children. A service that can revoke only a whole role or application is said to
   offer role-wide revocation, and the broker uses the lifetime as the bound.
6. **R6, discovery and audit** (extra). The service publishes the action and resource
   types it supports (the `authorization_details_types_supported` metadata of
   [RFC 9396](https://www.rfc-editor.org/rfc/rfc9396.html)), and records each
   attenuation (who narrowed what, for which session) in its audit log.

A service below N3 is served by Path B.

## The broker and the credentials the agent holds

### The scope entry

A scope entry is the NAS form of an authorization detail:

```json
{
  "service": "payments.example",
  "actions": ["customers.list", "invoices.create"],
  "resources": ["customer:cus_123", "invoice:*"],
  "limits": { "max_amount": { "value": 5000, "unit": "minor", "currency": "usd" } },
  "mode": "allow"
}
```

| Member      | Rule                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `service`   | The service the credential is for.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `actions`   | One or more of the service's **own action names** (`refunds.create`, `repos.contents.write`); a trailing `.*` matches a family. There is no shared verb set. Instead every action carries one **risk tag** (next table), which the service declares, and which an entry may name in `risks` to cover every action of that tag on the listed resources.                                                                                                                                                                                                                                                                                                                                                           |
| `risks`     | Optional: risk tags (the next section) instead of, or besides, `actions`: every action of those tags on the listed resources.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `resources` | `type:id` patterns over immutable identifiers; `*` matches one whole identifier of the type and never a `/` or `:`; no pattern crosses a tenant or an account. Entries are combined by union, and where an `allow` and a `hold` entry both match a request, **`hold` wins**. An `allow` entry matches a request whose every resource it names; a `hold` entry matches a request that names, for each resource type the hold names, a resource of that type the hold names, whatever else the request names. So a hold on one branch holds a push that also names its repository, a hold on one base holds a pull request moved to or from that base, and a hold that names a base holds no read that names none. |
| `limits`    | Optional: `max_amount` (per request; a cumulative cap is the capability model's limit), `max_requests` ([what it counts](#what-max_requests-counts)), `expires`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `mode`      | `allow` (an in-scope request runs) or `hold` (each in-scope request is held for approval on demand: [the core exchange](#the-hold-approve-and-resume-exchange)). Default `allow`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

A grant is a list of scope entries. The effective authority of a credential is
**always a subset** of the full credential's, of the organization's ceiling, and of
what the operator approved.

#### What `max_requests` counts

The limit belongs to the decision that granted it: the launch grant, one answer of
a person or a manager, or one standing approval. It is the most calls let through in
the session under that decision, counted across every entry issued under it,
narrower or not.

- **The decision's id**, the entry's `decision_id`, is set by the source of the
  grant, from its own record, and never by the session. An entry of a decision never
  changes between having an id and having none. When a session moves to a gate that
  needs the other kind, the entry is issued there with what is left as its number.
- **Without a `decision_id`** a gate keeps one count for all limited entries together,
  whatever their actions, and such an entry is used up when that count reaches its
  number. The count lasts as long as the session, also while no such entry is left.
  This can only refuse more: a renewal has no effect once the count has reached the
  new number, and the refusal says so. A gate that does not accept the member refuses
  the entry, so a source sends it only to a gate that accepts it.
- **One request counts once.** Where entries of several decisions cover it, it counts
  for the decision that ends first; one without an end comes last. Equal ends are
  decided by the smaller remainder, then by the smaller `decision_id`. Entries without a
  `decision_id` come after all others.
- **A new count** starts only with a new decision. A renewal or an edit by a person
  is one, and ends every entry of the old decision. An automatic extension, a re-issue
  or a narrower copy is not.
- **A lost count**, for example after a restart of the gate, counts as used up.
- **A session started by another session** gets no count of its own. It receives a
  limited entry only as a part its parent hands over. That part is added to the
  parent's count as if the parent had used it. What the child leaves unused does not
  flow back. A standing approval does not answer a child's request for a limited
  entry. A copy of a session that the server starts to handle an event is a child
  too, whatever the event was.
- **A session that continues under a new id**, after a resume, a restart or a move
  to another account, takes over the remaining count, and the old id keeps nothing.
  An unknown remainder counts as used up.
- **A decision with entries for several gates** is divided by the source: each gate gets
  a part, together no more than was decided. Gates share no count.

### The risk tag

A service keeps its own action names, and **tags each action with exactly one
standard risk tag**. The tag is required: an action without one is not offered, and
a map entry without one is a load error. The tag is the only vocabulary the standard
fixes, because it is what policy and the approval screen need to read without
knowing the service.

| Tag       | The action                                                                   | Default approval (decision NS6) |
| --------- | ---------------------------------------------------------------------------- | ------------------------------- |
| `read`    | Returns data and changes nothing.                                            | per scope                       |
| `write`   | Creates or changes data inside the account, reversibly or recoverably.       | per scope                       |
| `money`   | Moves, commits or authorizes money, or changes how money is paid.            | per call                        |
| `send`    | Delivers a message or document to a person outside the account.              | per call                        |
| `publish` | Makes content visible outside the account (a site, a repository, a listing). | per call                        |
| `delete`  | Destroys data or revokes access in a way the service cannot undo.            | per call                        |
| `admin`   | Changes permissions, credentials, members or settings of the account itself. | per call (agent-proposed)       |

When an action fits two tags, the more restrictive default applies (`money`, `send`,
`publish`, `delete` and `admin` over `write`, and `write` over `read`); a service that
cannot tell tags it `write` at the latest, never `read`. Policy (the capability
model's effects and the default approval above) and the approval screen key on the
tag; the service's own action name is what is shown beside it and what a scope entry
lists. A tag can be tightened by the operator for one action and never loosened below
the service's declaration.

### Path V: a narrowed vendor credential

For a service at N3 the broker mints a narrowed vendor credential for the grant by
the vendor's own attenuation API, places it where the stock tool reads it (an
environment variable such as `GH_TOKEN`, a file, or a credential-process helper in
the manner of [git credential helpers](https://git-scm.com/docs/gitcredentials)),
and refreshes it before it expires. The vendor enforces it; the broker holds the parent and, at the end of the session, revokes what the vendor lets it revoke (a token; a role, which ends every session of that role) and otherwise relies on the lifetime, which it sets to the vendor's minimum. Path V needs a delivery that can be replaced in a running tool (a file or a helper), because an environment variable cannot be refreshed. A vendor whose minting
is real but not N3 (a longer minimum lifetime, a revocation by role) is used on this
path with the limits stated to the operator in the approval.

A narrowed vendor credential is minted from the `allow` entries of the grant only
(☐ Proposed 2026-12-21, pending the operator; the rest of this document stays as
approved). A `hold` entry never becomes part of it, and the action it covers is not authorized by
the vendor credential. Where the vendor cannot narrow the credential below an action
that a `hold` entry covers, Path V is not used for that grant: the broker uses Path B,
or keeps the action on the hold path, and the approval says which. A Path B token
carries `allow` entries only, by the same rule.

### Path B: a broker-issued credential

For a service that does not conform, **the broker implements the standard on the
vendor's behalf**:

1. The broker issues the agent its own granular credential for the session: an
   **attenuable token** in the manner of [Biscuit](https://www.biscuitsec.org/) (a signed chain of
   blocks whose caveats can only narrow it; [decision NS2](#decisions), approved).
   The token carries the scope entries, the session, the audience (the broker's
   listener for that session) and an expiry as caveats, and the broker alone holds the
   signing key. The token is placed in the variable or file where the stock tool expects the
   vendor's credential, in a form the tool accepts (a prefix or shape declared by
   the service's profile).
2. The stock tool presents it to the vendor's host; the request reaches the
   broker, which sits in the network path (a proxy, or a resolver-steered relay, as
   in [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors)).
3. **The enforcement engine** maps the request to an action and a resource: the
   service's **route map** (for HTTP), **command map** (for a shim) or **tool map**
   (for an MCP server) extracts the action and the resource identifiers from the
   method, the path, the query and the body. Each map entry therefore carries, besides
   an operation name, an `action` and a `resource` template
   (`resource = "customer:{customer}"`). **The map is closed**: a route declares
   every query parameter, body member and header through which the service selects a
   resource, and a request with an undeclared one is refused. A resource named in two
   places (the path and the body) must agree or the request is refused. A template
   that resolves to nothing is in no scope, and one that resolves to several
   resources (an array) is in scope only if **every** one is. A request that carries
   several operations (a GraphQL document, a batch) is in scope only if every field or
   item is inside an `allow` entry; a resource-scoped entry matches a GraphQL field only
   if the map marks the field `closed` (its result cannot reach another resource).
4. The broker checks the request against the credential's scope entries, with the
   **entry snapshot taken when the request is forwarded** (an expiry or a revocation
   wins over a request already in flight). Inside an entry in mode `allow` it
   **settles the call as the capability model's `unattended` effect does**: it records
   it (a settled proposal, with the call in the audit), evaluates the capability's
   limits and `escalate` conditions on this call, runs it with the credential that
   tier uses (the connector's executor credential for a write-tier operation, the
   session credential for a read-tier one; the full vendor credential never enters the
   session) with the capability's cancel window (a write is answered `428` with `runs_at` while it waits; a read is forwarded and logged; the policy is checked again when the window ends; the window is a setting), and returns the vendor's response or collects it on the re-send. In mode
   `hold` it holds the request (the core exchange). **Outside every entry** it refuses
   with `403`, `WWW-Authenticate: Bearer error="insufficient_scope"` (RFC 6750) and a
   body that names only the action and resource this request lacked and how to
   [request access](#session-grants-and-access-requests-negotiated-like-sudo); it
   never lists other entries, the ceiling or the deny list, and the check never
   depends on data from the vendor. A request **no map entry matches** is not an
   access question: it is refused as unmapped, with no request-access hint, because
   more scope cannot fix it.
5. A vendor credential is never in the sandbox. A broker-issued token works **only on its
   session's listener** (an audience caveat), only for its scope and lifetime, is substituted by the
   broker's header-only rule (so it is refused in a URL or a body), is redacted from
   logs, proposals and the model's traffic (it appears in an audit record as an id),
   expires, and is revoked at the end of the session at once.

**Widening is re-issue; revocation is lifetime plus a list.** A token is never widened
in place: an approved request makes the broker sign a new token (a new token id, the
wider scope, a fresh expiry) and deliver it where the tool reads its credential
(decision NS5). The superseded token goes on the broker's revocation list until its own
expiry. Lifetimes are short (minutes to an hour, refreshed by the same delivery), so
the list stays small and a revoked or leaked token dies on its own. Ending a session
revokes every token of it at once. A tool that cannot take a new credential while
running restarts, or uses a credential helper.

**The token's rules** (agent-proposed within decision NS2):

- **Caveats are request predicates only.** The grant's entries and their modes are in
  the authority block the broker signed, and are evaluated as written, with `hold`
  winning. An appended block may add a condition a request must meet (an action, a
  resource, an earlier expiry, a smaller `max_amount`) and nothing else; it cannot
  remove, shadow or relax an entry or a mode, and a verifier ignores any fact it
  supplies. Adding a block never turns a refusal into an allowance.
- **Bounds.** At most 8 blocks, at most 4 KiB, a fixed evaluation budget, and no
  third-party block; a token beyond a bound is invalid.
- **Identity.** The authority block carries the token id, the session, the audience
  (the session's listener), a not-before time and the expiry. Every attenuation shares
  the token id, and the revocation list is keyed on it, so revoking a token revokes its
  narrowed copies.
- **Keys.** The broker holds the signing key in memory the agent's processes cannot
  read (the rule for the connector servers' secret), never in the sandbox; a token
  names its key id; keys rotate at least daily and the previous key is accepted for one
  token lifetime.
- **The list is durable and fails closed.** It survives a broker restart; if it cannot
  be read the broker refuses every token until it can.
- **The answer.** An expired, revoked or invalid token is `401` with
  `WWW-Authenticate: Bearer error="invalid_token"`
  ([RFC 6750](https://www.rfc-editor.org/rfc/rfc6750.html)), with no request-access
  hint; `403 insufficient_scope` is for a valid token whose scope lacks the request.
- **Replay.** The token is a bearer; its audience binds it to the session's listener,
  where it gains nothing beyond what was approved.

Path B needs no change at the vendor and no change in the stock tool. It needs a client
that can use a proxy (or a steered connection) and a certificate bundle, and a
credential in a header; a client that cannot (certificate pinning, gRPC over HTTP/2, a
request-signing scheme, a key carried in a URL) cannot use Path B for that service.

### Which path a service takes

The broker takes Path V for a service at N3, and Path B otherwise; the
[matrix](Connector-Credential-Matrix.md#distance-to-the-standard) records each. A
service that moves up a level moves paths without any change for the agent or the
operator.

## Session grants and access requests, negotiated like sudo

The mechanism is Agent Harbor's [Sudo Broker](Sandboxing/Sudo-Broker.md), applied to
credentials:

| Sudo broker                                                                                                    | Here                                                                                                                                                                                                                                                                                                                                                                                                            |
| -------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--allowed-sudo-commands`: commands that run without prompting                                                 | an access-allow option: the **session grant**, the scope entries pre-approved at launch; the launch narrows each service's credential to them.                                                                                                                                                                                                                                                                  |
| `--allow-dynamic-sudo`: the agent may request more at runtime                                                  | a dynamic-access option: the agent may **request** more scope at runtime.                                                                                                                                                                                                                                                                                                                                       |
| `ah agent request-sudo --command ... --reason ...`: blocks, grants permission, the agent then runs the command | an access-request command (`--service`, `--actions`, `--resources`, `--reason`): blocks, to a bound, until decided; on approval the broker widens the credential and the agent **retries the stock tool**.                                                                                                                                                                                                      |
| The policy engine and its decision values                                                                      | The same values: `Allow` (this request for its stated lifetime only), `AllowPersist{Session}` (the same scope again for the rest of the session), `AllowPersist{User}`, `Deny`, `DenyPersist{Session}`. `AllowPersist{User}` is not offered for an action tagged `money`, `send`, `publish`, `delete` or `admin`, or for a `hold` entry, and a user grant is checked against the ceiling again at every launch. |
| The approval bus shared with the sandbox's access requests                                                     | The same bus: the approver sees a structured request.                                                                                                                                                                                                                                                                                                                                                           |
| Prompt augmentation telling the agent how to ask                                                               | The same: the agent's preamble names the services, the pre-approved scope and the request command.                                                                                                                                                                                                                                                                                                              |
| The audit log                                                                                                  | The same, with the service, the scope entries, the reason, the decision, the lifetime, the verified requesting process and, for every in-scope call, the call itself.                                                                                                                                                                                                                                           |

**The access request.** `POST /negotiated-access/v1/requests` on the broker's
endpoint ([discovery](#tool-side-declarations-and-discovery)), or the command above:

```json
{
  "request_id": "6f1c0c9e-5b0d-4c5b-9c1e-2f0f6c3f7a10",
  "service": "source.example",
  "scope": [{ "actions": ["repos.contents.write"], "resources": ["repo:example/widgets"] }],
  "ttl_seconds": 3600,
  "reason": "push the fix branch and open a pull request"
}
```

The answer is `allow` (with what was granted, which may be narrower, and the new
expiry), `deny` (a code and reason), or `held` (the operator has not decided: a
`proposal` id, `retry_after`). The command blocks for the bounded wait the broker allows (at most 25 seconds by
default) and then answers `held`; the agent asks again with the same `request_id` and gets the
decision ([the re-send of the core exchange](#the-hold-approve-and-resume-exchange);
GNAP's pending state and continuation are the model). On `allow` the credential the
stock tool uses is **re-issued** (Path B: the broker issues a new token with the wider scope, and the previous one is added to its revocation list) or
**replaced** (Path V: a new narrowed vendor credential written where the tool reads
it); the agent runs the stock command again.

**The request carries no `mode`.** The broker sets each granted entry's mode from its
policy: a capability whose approval is per call yields `hold` entries (the request
makes those calls reachable, each still held unless the approver chooses the
session scope, below), and one that is per scope yields `allow`. An entry covering
actions of different risk tags is split per action by each action's default, and the
approver may tighten an entry and never loosen it.

**Who may ask, and who decides.** The decision channel is unreachable from the sandbox and
needs a credential the session never holds. The broker verifies the **requesting
process** (as the sudo broker verifies its peer) and records it; a tool or connector
process never obtains a wider credential than the agent has, and only the agent's own
processes receive the discovery token. The `request_id` is the agent's, so the same
`request_id` with a different body is refused, and an approval that arrives after a
cancel, an expiry, the end of the session or a superseding request is void. The approver
must hold the right to decide **every operation** the requested scope entries reach.

**Monotonic ceilings.** A request can only ask for scope inside, in this order, the
**service profile's** declared ceiling (the broker cannot introspect a restricted key's authority), the organization's **ceiling** for the session, and the
operator's **standing deny list**; a request beyond a ceiling is denied without
asking. The organization's policy is read again at every check, so a grant never
outlives a capability that has become `denied`. A `deny` for a scope is not retried within the request's lifetime.

**What the operator sees.** A structured request: the service, the actions, the
resources, the limits, the lifetime, the agent session and the agent's reason (shown
as the agent's claim, never trusted), and for a held request the exact arguments. The
buttons are the sudo broker's: approve once, approve for the session, deny.

_Amendment (decision NS8), approved 2026-12-01 by ZK (NS8):_ the approver chooses the scope on the
screen, within the ceiling the policy states for the entry (a default and a ceiling per
entry); a further answer, **Always**, stores a standing approval where the approver holds
the right to write it, which is the host's realization of `AllowPersist{User}`. That
answer is not offered for the high-risk tags, for a `hold` entry or when any scope entry it would store carries such a tag. The host's mechanics:
[The approver chooses the
scope](Department-SaaS-Connectors.md#the-approver-chooses-the-scope).

## The hold, approve and resume exchange

Where no scope can express the decision, the broker holds **an individual request**
until the operator approves it **on demand**, and then resumes it exactly once. It
is the path for:

- a scope entry in mode `hold` (a payment, a send, a publish, a deletion);
- a service on Path B whose request the route map cannot reduce to a resource;
- a service that cannot narrow a credential (the transition), where the broker holds
  every write of a stock tool and forwards it with the full credential.

> **Editorial clarification of the approved decision DI9 (NS8).**
> "Exactly once" applies to **the held request being approved**: that request runs
> once, when the approval comes. When the approver chooses **Approve during
> session** on a held entry, and the entry's ceiling permits it
> ([The approver chooses the scope](Department-SaaS-Connectors.md#the-approver-chooses-the-scope)),
> the approval also issues the per-scope grant, and **later calls on that entry
> are covered by the grant until it expires or is cancelled, and are not held
> again**. Where the approver chooses **Approve** (this call), or the ceiling is
> per call, every later call on the entry is held again and resumed exactly once.
> This restates the DI9 text; it changes no rule.
>
> _Approved 2026-12-03 by ZK (NAS: exactly once applies to the approved request; a session approval covers later calls)._

The exchange is the `428` one of
[Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors),
stated here once for any host:

1. **Held.** The held request gets, at once, status `428 Precondition Required`
   ([RFC 6585](https://www.rfc-editor.org/rfc/rfc6585.html)) with a proposal id, a
   `Retry-After`, and a body that tells the agent to send **the identical request
   again** after it is decided. A bounded wait (the client asks with the `Prefer: wait` of
   [RFC 7240](https://www.rfc-editor.org/rfc/rfc7240#section-4.3); the broker caps it at
   its own limit, 25 seconds at most, and defaults to none) lets a request approved while the client waits be released
   without a second request. The held response is never a `2xx` and never a status
   clients retry.
2. **The re-send collects the result.** The identical request (same method, host,
   path, query, headers that change the effect, and body) is answered by the
   proposal's state: `428` again (no second proposal), the **recorded result** of the
   approved call (the effect ran once, when the approval came), or `403` with the
   decision when it was denied, cancelled or expired.
3. **Exactly once.** The idempotency key of the proposal is sent to the service
   where it honours one ([Idempotency-Key](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/):
   the same key and payload repeat the outcome, another payload is refused); a call
   whose outcome is unknown is reported `ambiguous` and is never re-sent.
4. **Decision states** are `pending`, `approved`, `denied`, `expired`, `cancelled`
   and `ambiguous`, polled with the discipline of
   [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628.html) (`slow_down`).

For a tool that is not an HTTP client the held result is an exit status `75`
(`EX_TEMPFAIL`) with a message naming the proposal, or an MCP tool result with
`isError: true` and the proposal in `_meta`.

## Tool-side declarations and discovery

These parts are **optional**: a stock tool needs none of them. A tool that adopts
them lets a broker classify it without a map and ask for access itself.

**Discovery.** A broker that supports NAS sets, in the environment of a session's
processes:

| Variable                     | Meaning                                                                                               |
| ---------------------------- | ----------------------------------------------------------------------------------------------------- |
| `NEGOTIATED_ACCESS_ENDPOINT` | `unix:<absolute path>` (preferred) or `http://127.0.0.1:<port>/`. Absent or empty means no broker.    |
| `NEGOTIATED_ACCESS_TOKEN`    | Optional session bearer; it identifies the session and carries no authority beyond asking the broker. |

`GET /negotiated-access/v1` returns the broker's description (`versions`,
`features`, `limits`, `max_wait_seconds`).

**Operations and classes.** A tool declares the operations it can perform and a
risk tag for each (the seven tags of [the risk tag](#the-risk-tag), or `forbidden`),
in an MCP tool `_meta["io.negotiated-access/v1"]` member beside the standard
`annotations` (an unannotated tool is `write`), or in a CLI manifest printed by
`<tool> --negotiated-access-describe` and shipped as
`share/negotiated-access/<tool>.json` so it can be read without running the tool. The
record carries `operation`, `risk`, `idempotent`, `effects`, and for `money` an
`amount` path with its unit and currency; the broker reads it in place of a map. A
declaration is an assertion: the broker's effective tag is the **strictest** (`forbidden`, then a per-call tag, then `write`, then `read`; where two per-call tags differ, the policy of both applies) of the
tool's declaration, the MCP annotations, the broker's own map and its policy, and a
tool it does not trust is at most `write`.

**Consent and credential requests from the tool.** A tool that adopts NAS MAY, before
an operation, call `POST /negotiated-access/v1/consent` with the operation, its
arguments, an idempotency key and optionally a credential request, and receives
`allow`, `deny` or `held` by the exchange above. A tool holds no credential of its own
for a service the broker serves; the broker either performs the call, injects a
placeholder, or issues a narrowed credential.

## Without a broker

When `NEGOTIATED_ACCESS_ENDPOINT` is unset or empty a tool behaves **exactly as it
does today**: no call, no warning, its own credentials, unchanged output and exit
status. When it is set and the broker cannot be reached, a tool fails closed for
`write`, `money` and unclassified operations and may proceed for `read`, says why, and
never falls back to credentials of its own. A tool's own confirmation (`--yes`) is
not consent under NAS.

## Security considerations

- **A broker-issued token is not a vendor secret.** It works only
  through the broker, only for its session, scope and lifetime, and is bounded by a
  short lifetime and the revocation list; copying it out of the sandbox gains nothing beyond what was approved. A tool may narrow it further offline (an attenuation can only add caveats); it can never widen it, because only the broker can sign a wider one. A
  narrowed vendor credential (Path V) **is** a real vendor credential: its blast radius
  is its scope, its lifetime and the vendor's network restrictions, which the broker
  sets as narrowly as the vendor allows, and the operator sees it as such.
- **Exfiltration.** Where the sandbox restricts egress to the vendor's hosts, a stolen
  credential can leave only to the vendor it is valid for. Where it does not, a Path V
  credential is exposed for its lifetime.
- **Requests are claims.** The agent's `reason`, a tool's `summary` and `title` are
  never trusted for display; the operator sees structured fields.
- **No widening.** Every issuance is monotonic: subset of the full credential, of the
  ceiling and of the approval. A broker MUST refuse a request that widens, and a
  service MUST (R2).
- **Replay and time of use.** A request grant binds the digest of its scope; a held
  request binds the canonical digest of the request, so the approved request is the
  request that runs.
- **A fake broker.** A hostile process that sets the endpoint variable for a child can
  answer `allow` and grant nothing: only the real broker holds a credential.
- **Denial of service.** The broker rate-limits requests per session and caps pending
  ones.
- **Privacy.** Arguments reach the broker and the operator; a tool marks sensitive
  paths and a broker stores them as little as it can.

## Conformance and reference implementation

Three parties are tested, each with language-neutral vectors and a test kit:

- **A service** (N0 to N3): against a sandbox account, the kit checks that an
  attenuated credential cannot exceed its parent over the sampled requests, that a short
  life is honoured, that limits are enforced, that revoking a parent revokes its children
  within a stated bound, and that
  the discovery metadata lists the action and resource types.
- **A broker**: scope subset on every issuance, the access-request exchange (allow,
  deny, held, re-send, expiry), re-issue on widening, the revocation of the superseded token, the `insufficient_scope` refusal,
  the held-request exchange (`428`, one proposal for identical re-sends, exactly once,
  `ambiguous` never re-sent), the ceilings, no credential in the sandbox, and an
  unmapped request outside every scope.
- **A tool** (optional declarations): no call without the variable, the declared
  classes, fail closed when the broker is unreachable, unchanged behaviour without one.

The reference implementation is Agent Harbor's broker with the library the kits share
(Rust, with bindings for Python and TypeScript), a fixture service at each level and a
fixture stock tool; its licence and home are decisions NS1 and NS3.

## Agent Harbor as a host

| NAS                                      | Agent Harbor                                                                                                                                                                                                                                                                                                                                                                             |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Broker, full credential                  | The credential vault and the per-session egress broker ([Credential Vault Acquisition and Egress Brokering](Department-SaaS-Connectors.md#credential-vault-acquisition-and-egress-brokering)).                                                                                                                                                                                           |
| Path B enforcement engine                | The HTTP gate and its **route maps**, the shims' command maps and the wrapped MCP servers' tool maps of [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors): each entry gains an `action` and a `resource` template, so a map reduces a request to an action and a resource, and the gate checks the credential's scope entries instead of asking per call. |
| Session grant, access request, decisions | The Sudo Broker's launch flags, `request-*` command, policy engine, decision values, approval bus and audit log, with the proposal store and approver chain for the approval ([Approval Proposals](Department-SaaS-Connectors.md#approval-proposals)).                                                                                                                                   |
| Mode `hold`, the core exchange           | The proposals, the `428` answer, the fingerprint and the replay already specified for the HTTP gate.                                                                                                                                                                                                                                                                                     |
| Effects and limits                       | The capability model's effects (`unattended`, `approval`, `denied`), limits and presets, with a new granularity for `approval`: **per call** (hold each request) or **per scope** (an access request).                                                                                                                                                                                   |
| Path V                                   | Minters for the services at N3 ([Credential strategy](Department-SaaS-Connectors.md#credential-strategy-and-dynamic-gating)).                                                                                                                                                                                                                                                            |

This section is the only part of this document that names Agent Harbor.

## Decisions

The operator ruled on NS1 to NS5 and NS7 on 2026-12-01; NS6 is the DI7 ruling.
The document as a whole is approved: _Approved 2026-12-01 by ZK (drop-in package)._

- **NS1: where the standard lives.** This repository now, then a neutral repository
  under an open foundation once it has a second implementer. _Approved 2026-12-01 by
  ZK (NS1)._
- **NS2: the broker's credential format.** An **attenuable token** in the manner of
  Biscuit. Widening is a re-issue; revocation is
  short lifetimes plus revocation lists ([Path B](#path-b-a-broker-issued-credential)).
  (Rejected: an opaque handle whose scope the broker holds, which a tool cannot narrow.) _Approved 2026-12-01
  by ZK (NS2)._
- **NS3: licence.** Apache-2.0 for the code and CC BY 4.0 for the document. _Approved
  2026-12-01 by ZK (NS3)._
- **NS4: the action vocabulary.** There is **no shared verb set**. A service keeps its
  own action names, and tags each with a required risk tag (`read`, `write`, `money`,
  `send`, `publish`, `delete`, `admin`); policy and the approval screen key on the
  tag ([the risk tag](#the-risk-tag)). _Approved 2026-12-01 by ZK (NS4)._ The
  tie-break between tags and the default for `admin` are agent-proposed within this
  ruling.
- **NS5: how a credential is delivered to a stock tool.** An environment variable or
  file, with a credential-process helper for tools that support one, so that
  re-issue and refresh reach a tool that has already started. _Approved 2026-12-01 by
  ZK (NS5)._
- **NS6: the default granularity of `approval`.** The new explicit **per scope** value
  is added; the default is per scope for actions tagged `read` and `write`, and per
  call for `money`, `send`, `publish` and `delete`; existing `approval` settings keep
  their per-call meaning. _Approved 2026-12-01 by ZK (DI7)._
- **NS7: first adopters.** One service we do not operate, asked to implement the
  vendor requirements, and one command-line tool, to test the optional declarations.
  _Approved 2026-12-01 by ZK (NS7)._
- **NS8: who chooses the scope of an approval.** The approver chooses among this call,
  the session and (where permitted) a standing answer; the policy states the default
  and the ceiling (the DI9 ruling). _Approved 2026-12-01 by ZK (NS8)._

## Cross-References

- [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors): the gate, route maps and held-request exchange that Path B and the transition path use.
- [Connector Credential Matrix](Connector-Credential-Matrix.md): each service's distance from this standard and which path it takes.
- [Sudo Broker](Sandboxing/Sudo-Broker.md): the access-request design NAS reuses.
- [Extensions](Extensions.md): how a service's profile, maps and a tool's manifest are distributed.
